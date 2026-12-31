//! Reading the zip: its entries, their records and their plain bytes.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use crate::compression::zlib;
use crate::document::part_paths;
use crate::document::zip_writer::{METHOD_DEFLATE, METHOD_STORE, SIG_CFH, SIG_DD, SIG_EOCD, SIG_LFH};
use crate::limits;
use crate::num::{to_u64, to_usize};
use crate::pointer::{self, DataDescriptor, Entry, Recipe};
use crate::text;
use crate::util::{Error, Result, read_u16, read_u32, read_u64};

/// The flag of an encrypted entry in its header.
const GPF_ENCRYPTED: u16 = 0x0001;

/// The flag of an entry whose sizes follow its data.
const GPF_DATA_DESCRIPTOR: u16 = 0x0008;

/// How a zip64 end record starts.
pub const SIG_EOCD64: u32 = 0x0606_4B50;

/// How the record that says where the zip64 end record is starts.
pub const SIG_EOCD64_LOC: u32 = 0x0706_4B50;

/// In a 32-bit size or offset: the real number is in a zip64 field.
pub const U32_MAX: u64 = 0xFFFF_FFFF;

/// In the 16-bit number of entries: the real number is in the zip64 end record.
pub const U16_MAX: u16 = 0xFFFF;

/// One zip entry being cleaned.
pub struct Item<'doc> {
    /// its records in the zip, as the pointer will describe them
    pub entry: Entry,
    /// its data as it stands in the zip
    pub comp: &'doc [u8],
    /// where that is in the document
    pub region: Range<usize>,
    /// its unpacked size: the header's claim until it is unpacked, then the real one
    pub unpacked: u64,
    /// its unpacked bytes
    pub data: Option<Cow<'doc, [u8]>>,
    /// why it cannot be unpacked, if it cannot
    pub opaque: Option<String>,
}

impl Item<'_> {
    /// Whether it is a file whose deflate stream has been unpacked.
    pub fn deflated(&self) -> bool {
        self.entry.lfh.method == METHOD_DEFLATE && !self.entry.is_dir && self.opaque.is_none()
    }
    /// Its unpacked bytes; empty for what has none.
    pub fn raw(&self) -> &[u8] {
        self.data.as_deref().unwrap_or(&[])
    }
}

/// The bytes from `from` to `to`, or as many of them as there are.
#[expect(clippy::indexing_slicing, reason = "Both ends are limited to the length of `buf`")]
fn slice(buf: &[u8], from: usize, to: usize) -> &[u8] {
    let start = from.min(buf.len());
    &buf[start..to.clamp(start, buf.len())]
}

/// A 16-bit number of a zip record the caller knows to be whole.
#[expect(clippy::indexing_slicing, reason = "The caller has checked that the record is whole")]
fn u16_at(bytes: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([bytes[off], bytes[off + 1]])
}

/// A 32-bit number of such a record.
#[expect(clippy::indexing_slicing, reason = "The caller has checked that the record is whole")]
fn u32_at(bytes: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

/// A 64-bit number of such a record.
fn u64_at(bytes: &[u8], off: usize) -> u64 {
    u64::from(u32_at(bytes, off)) | (u64::from(u32_at(bytes, off + 4)) << 32)
}

/// What the end of a zip says about it.
pub struct EndRecord<'doc> {
    /// where the central directory starts
    pub directory_at: u64,
    /// how long it is
    pub directory_size: u64,
    /// the comment of the archive
    pub comment: &'doc [u8],
    /// the number of bytes before the zip itself, when its offsets do not count them
    pub base: u64,
}

/// Finds the record that ends the zip.
#[expect(clippy::indexing_slicing, reason = "The comment's end is checked in the same condition as the signature")]
pub fn locate(buf: &[u8]) -> Result<EndRecord<'_>> {
    let n = buf.len();
    if n >= 22 {
        let start = n - n.min(65557);
        let mut i = n - 22;
        loop {
            if read_u32(buf, i) == Some(SIG_EOCD) && i + 22 + to_usize(u16_at(buf, i + 20)) <= n {
                let comment = &buf[i + 22..i + 22 + to_usize(u16_at(buf, i + 20))];
                return Ok(end_record(buf, i, comment));
            }
            if i == start {
                break;
            }
            i -= 1;
        }
    }
    Err(Error::new("EOCD not found".into()))
}

/// What the end record at `at` says, or the zip64 record it points to.
fn end_record<'doc>(buf: &[u8], at: usize, comment: &'doc [u8]) -> EndRecord<'doc> {
    let directory_at = u64::from(u32_at(buf, at + 16));
    let directory_size = u64::from(u32_at(buf, at + 12));
    if (directory_at == U32_MAX || directory_size == U32_MAX || read_u16(buf, at + 10) == Some(U16_MAX))
        && at >= 20
        && read_u32(buf, at - 20) == Some(SIG_EOCD64_LOC)
    {
        let record = u64_at(buf, at - 12);
        if record.checked_add(56).is_some_and(|end| end <= to_u64(buf.len()))
            && read_u32(buf, to_usize(record)) == Some(SIG_EOCD64)
        {
            return EndRecord {
                directory_at: u64_at(buf, to_usize(record) + 48),
                directory_size: u64_at(buf, to_usize(record) + 40),
                comment,
                base: 0,
            };
        }
    }
    let base = to_u64(at).saturating_sub(directory_size + directory_at);
    if base > 0
        && (directory_at + 4 > to_u64(buf.len()) || read_u32(buf, to_usize(directory_at)) != Some(SIG_CFH))
        && read_u32(buf, to_usize(directory_at + base)) == Some(SIG_CFH)
    {
        return EndRecord { directory_at: directory_at + base, directory_size, comment, base };
    }
    EndRecord { directory_at, directory_size, comment, base: 0 }
}

/// The numbers of an entry that may not fit in 32 bits.
#[derive(Clone, Copy)]
struct Sizes {
    /// the unpacked size
    unpacked: u64,
    /// the packed size
    packed: u64,
    /// where the local header is, not counting bytes before the zip
    header_at: u64,
}

impl Sizes {
    /// These, with those that did not fit taken from the zip64 extra field.
    fn with_zip64(mut self, extra: &[u8]) -> Sizes {
        let mut pos = 0_usize;
        while pos + 4 <= extra.len() {
            let id = u16_at(extra, pos);
            let len = to_usize(u16_at(extra, pos + 2));
            let body = slice(extra, pos + 4, pos + 4 + len);
            if id == 1 {
                let mut field = 0_usize;
                for value in [&mut self.unpacked, &mut self.packed, &mut self.header_at] {
                    if *value == U32_MAX
                        && let Some(real) = read_u64(body, field)
                    {
                        *value = real;
                        field += 8;
                    }
                }
                return self;
            }
            pos += 4 + len;
        }
        self
    }
}

/// An entry as its line in the central directory describes it.
struct DirectoryLine<'doc> {
    /// the fields the pointer keeps
    cd: pointer::Cd,
    /// the name as bytes
    name_raw: &'doc [u8],
    /// its sizes and its place
    sizes: Sizes,
    /// where the next line starts
    next: usize,
}

/// The central directory's line at `at`.
fn directory_line(buf: &[u8], at: usize) -> Result<DirectoryLine<'_>> {
    if at + 46 > buf.len() {
        return Err(Error::new("its directory is cut short".into()));
    }
    if u32_at(buf, at) != SIG_CFH {
        return Err(Error::new(format!("Invalid CFH signature at 0x{at:X}")));
    }
    let name_at = at + 46;
    let extra_at = name_at + to_usize(u16_at(buf, at + 28));
    let comment_at = extra_at + to_usize(u16_at(buf, at + 30));
    let next = comment_at + to_usize(u16_at(buf, at + 32));
    let extra = slice(buf, extra_at, comment_at);
    let sizes = Sizes {
        unpacked: u64::from(u32_at(buf, at + 24)),
        packed: u64::from(u32_at(buf, at + 20)),
        header_at: u64::from(u32_at(buf, at + 42)),
    };
    let cd = pointer::Cd {
        version_made_by: u16_at(buf, at + 4),
        version_needed: u16_at(buf, at + 6),
        dos_time: u16_at(buf, at + 12),
        dos_date: u16_at(buf, at + 14),
        internal_attr: u16_at(buf, at + 36),
        external_attr: u32_at(buf, at + 38),
        extra: extra.to_vec(),
        comment: slice(buf, comment_at, next).to_vec(),
    };
    Ok(DirectoryLine { cd, name_raw: slice(buf, name_at, extra_at), sizes: sizes.with_zip64(extra), next })
}

/// An entry's header in front of its data.
struct LocalHeader {
    /// the fields the pointer keeps
    lfh: pointer::Lfh,
    /// where the data starts
    data_at: u64,
    /// the packed size; 0 when it stands after the data
    packed: u64,
}

/// The local header at `at`.
fn local_header(buf: &[u8], at: u64) -> Result<LocalHeader> {
    if at.saturating_add(30) > to_u64(buf.len()) {
        return Err(Error::new(format!("an entry starts at {at}, past the end of the file")));
    }
    let lo = to_usize(at);
    if u32_at(buf, lo) != SIG_LFH {
        return Err(Error::new(format!("Invalid LFH signature at 0x{lo:X}")));
    }
    let extra_at = lo + 30 + to_usize(u16_at(buf, lo + 26));
    let data_at = extra_at + to_usize(u16_at(buf, lo + 28));
    let lfh = pointer::Lfh {
        version_needed: u16_at(buf, lo + 4),
        flags: u16_at(buf, lo + 6),
        method: u16_at(buf, lo + 8),
        dos_time: u16_at(buf, lo + 10),
        dos_date: u16_at(buf, lo + 12),
        extra: slice(buf, extra_at, data_at).to_vec(),
    };
    Ok(LocalHeader { lfh, data_at: to_u64(data_at), packed: u64::from(u32_at(buf, lo + 18)) })
}

/// One item per zip entry, in central directory order.
#[expect(clippy::indexing_slicing, reason = "The end of the entry's data is checked just before")]
pub fn read_entries<'doc>(buf: &'doc [u8], end: &EndRecord) -> Result<Vec<Item<'doc>>> {
    let mut items = Vec::new();
    // Each entry's own bytes, local header to end of data: start -> end.
    // Entries that share bytes would be copied and unpacked once per entry.
    let mut spans: BTreeMap<u64, u64> = BTreeMap::new();
    let mut pos = to_usize(end.directory_at);
    let directory_end = end.directory_at.saturating_add(end.directory_size);
    while to_u64(pos) < directory_end {
        let line = directory_line(buf, pos)?;
        if items.len() >= limits::MAX_ENTRIES {
            return Err(Error::new(format!("it has more than {} entries", limits::MAX_ENTRIES)));
        }
        pos = line.next;
        let header_at = line.sizes.header_at.saturating_add(end.base);
        let LocalHeader { lfh, data_at, packed } = local_header(buf, header_at)?;
        let len = if packed == 0 || packed == U32_MAX { line.sizes.packed } else { packed };
        let name = text::decode_zip_name(line.name_raw, lfh.flags);
        let data_end = data_at.saturating_add(len);
        if data_end > to_u64(buf.len()) {
            return Err(Error::new(format!("entry {} runs past the end of the file", text::quoted(&name))));
        }
        let before = spans.range(..=header_at).next_back().is_some_and(|(_, &span_end)| span_end > header_at);
        let after = spans.range(header_at..).next().is_some_and(|(&start, _)| start < data_end);
        if before || after {
            return Err(Error::new(format!("entry {} shares bytes with another entry", text::quoted(&name))));
        }
        spans.insert(header_at, data_end);
        let descriptor = if lfh.flags & GPF_DATA_DESCRIPTOR == 0 {
            DataDescriptor::None
        } else if read_u32(buf, to_usize(data_end)) == Some(SIG_DD) {
            DataDescriptor::Signed
        } else {
            DataDescriptor::Bare
        };
        let region = to_usize(data_at)..to_usize(data_end);
        items.push(Item {
            entry: Entry {
                name,
                name_raw: line.name_raw.to_vec(),
                is_dir: line.name_raw.ends_with(b"/"),
                lfh,
                cd: line.cd,
                descriptor,
                recipe: Recipe::default(),
                part: None,
            },
            comp: &buf[region.clone()],
            region,
            unpacked: line.sizes.unpacked,
            data: None,
            opaque: None,
        });
    }
    Ok(items)
}

/// The plain bytes of every file entry; what cannot be unpacked is opaque.
/// Serial: entries in threads (unpack, block scans, profile fits) gave the
/// same total on the 2,019-document sample and a slower median.
pub fn unpack(items: &mut [Item]) {
    // What is left of the document's budget of unpacked bytes: the sizes in
    // a zip's headers are the author's claim, and a few KB can unpack to GBs.
    let mut left = limits::max_unpacked();
    for item in items.iter_mut() {
        let unpacked = unpack_one(item, left);
        match unpacked {
            None => {}
            Some(Ok(mut plain)) => {
                if let Cow::Owned(bytes) = &mut plain {
                    // the buffer was reserved by the header's claim
                    bytes.shrink_to_fit();
                    left = left.saturating_sub(to_u64(bytes.len()));
                }
                // from here on the size is the real one, not the header's
                item.unpacked = to_u64(plain.len());
                item.data = Some(plain);
            }
            Some(Err(err)) => item.opaque = Some(if err.message.is_empty() { "Error".into() } else { err.message }),
        }
    }
}

/// An entry's plain bytes; None for a folder.
fn unpack_one<'doc>(item: &Item<'doc>, left: u64) -> Option<Result<Cow<'doc, [u8]>>> {
    if item.entry.is_dir {
        return None;
    }
    let method = item.entry.lfh.method;
    if item.entry.lfh.flags & GPF_ENCRYPTED != 0 {
        return Some(Err(Error::new("it is encrypted".into())));
    }
    let over =
        || Error::new(format!("it would unpack past the limit of {} MiB per document", limits::max_unpacked() >> 20));
    if method != METHOD_STORE && !item.comp.is_empty() && item.unpacked > left {
        return Some(Err(over()));
    }
    let limit = to_usize(item.unpacked).saturating_add(zlib::UNPACK_SLACK).min(to_usize(left));
    Some(match method {
        METHOD_STORE => Ok(Cow::Borrowed(item.comp)),
        METHOD_DEFLATE if item.comp.is_empty() => Ok(Cow::Owned(Vec::new())),
        METHOD_DEFLATE => match zlib::inflate_raw(item.comp, to_usize(item.unpacked), limit) {
            Ok((data, true)) => Ok(Cow::Owned(data)),
            Ok((_, false)) => Err(Error::new("its deflate stream is cut short".into())),
            Err(err) => Err(err),
        },
        _ => Err(Error::new(format!("it uses compression method {method}"))),
    })
}

/// Where each entry's plain bytes go in the parts tree, with the entry's number.
/// Entries that cannot go under their own name get their number as `part`.
pub fn assign_paths(items: &mut [Item<'_>]) -> Vec<(String, usize)> {
    let mut folders: BTreeSet<String> = BTreeSet::new();
    for item in items.iter() {
        // a name too deep for the tree is not stored under its name at all
        if !part_paths::safe_name(&item.entry.name) {
            continue;
        }
        let mut bits: Vec<&str> = text::rstrip(&item.entry.name, "/").split('/').collect();
        if !item.entry.is_dir {
            bits.pop();
        }
        let mut folder = String::new();
        for bit in bits {
            if !folder.is_empty() {
                folder.push('/');
            }
            folder.push_str(bit);
            folders.insert(folder.clone());
        }
    }
    let mut parts = Vec::new();
    let mut taken: BTreeSet<String> = BTreeSet::new();
    for (n, item) in items.iter_mut().enumerate() {
        if item.entry.is_dir || item.opaque.is_some() {
            continue;
        }
        let name = &item.entry.name;
        let path = if !part_paths::safe_name(name) || taken.contains(name) || folders.contains(name) {
            item.entry.part = Some(n);
            part_paths::part_path(n, name)
        } else {
            taken.insert(name.clone());
            name.clone()
        };
        parts.push((path, n));
    }
    parts
}
