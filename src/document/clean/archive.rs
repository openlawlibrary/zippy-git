//! Reading the zip: its entries, their records and their plain bytes.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use crate::compression::{othermethods, zlib};
use crate::document::pointer::{self, Entry, Policy};
use crate::document::ziplayout::{self, METHOD_DEFLATE, METHOD_STORE, SIG_CFH, SIG_DD, SIG_EOCD, SIG_LFH};
use crate::num::{to_u64, to_usize};
use crate::util::{self, Error, Result, decode_zip_name, read_u16, read_u32, read_u64};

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
    /// its name as text
    pub name: String,
    /// its records in the zip, as the pointer will describe them
    pub entry: Entry,
    /// the compression method of its local header
    pub method: u16,
    /// a folder: a name that ends in "/"
    pub is_dir: bool,
    /// its data as it stands in the zip
    pub comp: &'doc [u8],
    /// its unpacked size: the header's claim until it is unpacked, then the real one
    pub usize_: u64,
    /// where `comp` is in the document: offset and length
    pub region: (usize, usize),
    /// the flags of its local header
    pub flags: u16,
    /// why it cannot be unpacked, if it cannot
    pub opaque: Option<String>,
    /// its unpacked bytes
    pub data: Option<Cow<'doc, [u8]>>,
    /// its number, when it is stored under that and not under its name
    pub part: Option<usize>,
    /// where its unpacked bytes go in the parts tree
    pub path: Option<String>,
}

impl Item<'_> {
    /// Whether it is a file whose deflate stream has been unpacked.
    pub fn deflated(&self) -> bool {
        self.method == METHOD_DEFLATE && !self.is_dir && self.opaque.is_none()
    }
    /// Its unpacked bytes; empty for what has none.
    pub fn raw(&self) -> &[u8] {
        self.data.as_deref().unwrap_or(&[])
    }
}

/// The bytes from `from` to `to`, or as many of them as there are.
#[expect(clippy::indexing_slicing, reason = "Both ends are limited to the length of `buf`")]
fn sl(buf: &[u8], from: usize, to: usize) -> &[u8] {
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

/// (central directory offset, size, archive comment, base). The base is the
/// number of bytes before the zip itself, when its offsets do not count them.
#[expect(clippy::indexing_slicing, reason = "The comment's end is checked in the same condition as the signature")]
pub fn locate(buf: &[u8]) -> Result<(u64, u64, &[u8], u64)> {
    let n = buf.len();
    if n >= 22 {
        let start = n - n.min(65557);
        let mut i = n - 22;
        loop {
            if read_u32(buf, i) == Some(SIG_EOCD) && i + 22 + to_usize(u16_at(buf, i + 20)) <= n {
                let mut cd_off = u64::from(u32_at(buf, i + 16));
                let mut cd_size = u64::from(u32_at(buf, i + 12));
                let comment = &buf[i + 22..i + 22 + to_usize(u16_at(buf, i + 20))];
                if (cd_off == U32_MAX || cd_size == U32_MAX || read_u16(buf, i + 10) == Some(U16_MAX))
                    && i >= 20
                    && read_u32(buf, i - 20) == Some(SIG_EOCD64_LOC)
                {
                    let e64 = u64_at(buf, i - 12);
                    if e64.checked_add(56).is_some_and(|end| end <= to_u64(n))
                        && read_u32(buf, to_usize(e64)) == Some(SIG_EOCD64)
                    {
                        cd_size = u64_at(buf, to_usize(e64) + 40);
                        cd_off = u64_at(buf, to_usize(e64) + 48);
                        return Ok((cd_off, cd_size, comment, 0));
                    }
                }
                let base = to_u64(i).saturating_sub(cd_size + cd_off);
                if base > 0
                    && (cd_off + 4 > to_u64(n) || read_u32(buf, to_usize(cd_off)) != Some(SIG_CFH))
                    && read_u32(buf, to_usize(cd_off + base)) == Some(SIG_CFH)
                {
                    return Ok((cd_off + base, cd_size, comment, base));
                }
                return Ok((cd_off, cd_size, comment, 0));
            }
            if i == start {
                break;
            }
            i -= 1;
        }
    }
    Err(Error("EOCD not found".into()))
}

/// An entry's unpacked size, packed size and offset: those that did not fit
/// in the record's 32 bits are taken from its zip64 extra field.
fn zip64_values(extra: &[u8], usize_: u64, csize: u64, off: u64) -> (u64, u64, u64) {
    let mut pos = 0_usize;
    while pos + 4 <= extra.len() {
        let hid = u16_at(extra, pos);
        let hlen = to_usize(u16_at(extra, pos + 2));
        let body = sl(extra, pos + 4, pos + 4 + hlen);
        if hid == 1 {
            let mut field = 0_usize;
            let mut vals = [usize_, csize, off];
            for value in &mut vals {
                if *value == U32_MAX
                    && let Some(real) = read_u64(body, field)
                {
                    *value = real;
                    field += 8;
                }
            }
            return (vals[0], vals[1], vals[2]);
        }
        pos += 4 + hlen;
    }
    (usize_, csize, off)
}

/// An entry as its line in the central directory describes it.
struct DirectoryLine<'doc> {
    /// the fields the pointer keeps
    cd: pointer::Cd,
    /// the name as bytes
    name_raw: &'doc [u8],
    /// the unpacked size
    usize_: u64,
    /// the packed size
    csize: u64,
    /// where the local header is, not counting bytes before the zip
    lfh_off: u64,
    /// where the next line starts
    next: usize,
}

/// The central directory's line at `at`.
fn directory_line(buf: &[u8], at: usize) -> Result<DirectoryLine<'_>> {
    if at + 46 > buf.len() {
        return Err(Error("its directory is cut short".into()));
    }
    if u32_at(buf, at) != SIG_CFH {
        return Err(Error(format!("Invalid CFH signature at 0x{at:X}")));
    }
    let name_at = at + 46;
    let extra_at = name_at + to_usize(u16_at(buf, at + 28));
    let comment_at = extra_at + to_usize(u16_at(buf, at + 30));
    let next = comment_at + to_usize(u16_at(buf, at + 32));
    let extra = sl(buf, extra_at, comment_at);
    let (usize_, csize, lfh_off) = zip64_values(
        extra,
        u64::from(u32_at(buf, at + 24)),
        u64::from(u32_at(buf, at + 20)),
        u64::from(u32_at(buf, at + 42)),
    );
    let cd = pointer::Cd {
        version_made_by: u16_at(buf, at + 4),
        version_needed: u16_at(buf, at + 6),
        dos_time: u16_at(buf, at + 12),
        dos_date: u16_at(buf, at + 14),
        internal_attr: u16_at(buf, at + 36),
        external_attr: u32_at(buf, at + 38),
        extra: extra.to_vec(),
        comment: sl(buf, comment_at, next).to_vec(),
    };
    Ok(DirectoryLine { cd, name_raw: sl(buf, name_at, extra_at), usize_, csize, lfh_off, next })
}

/// The local header at `at`, where its data starts, and the packed size it gives.
fn local_header(buf: &[u8], at: u64) -> Result<(pointer::Lfh, u64, u64)> {
    if at.saturating_add(30) > to_u64(buf.len()) {
        return Err(Error(format!("an entry starts at {at}, past the end of the file")));
    }
    let lo = to_usize(at);
    if u32_at(buf, lo) != SIG_LFH {
        return Err(Error(format!("Invalid LFH signature at 0x{lo:X}")));
    }
    let extra_at = lo + 30 + to_usize(u16_at(buf, lo + 26));
    let data_at = extra_at + to_usize(u16_at(buf, lo + 28));
    let lfh = pointer::Lfh {
        version_needed: u16_at(buf, lo + 4),
        flags: u16_at(buf, lo + 6),
        method: u16_at(buf, lo + 8),
        dos_time: u16_at(buf, lo + 10),
        dos_date: u16_at(buf, lo + 12),
        extra: sl(buf, extra_at, data_at).to_vec(),
    };
    Ok((lfh, to_u64(data_at), u64::from(u32_at(buf, lo + 18))))
}

/// One item per zip entry, in central directory order.
#[expect(clippy::indexing_slicing, reason = "The end of the entry's data is checked just before")]
pub fn read_entries(buf: &[u8], cd_off: u64, cd_size: u64, base: u64) -> Result<Vec<Item<'_>>> {
    let mut items = Vec::new();
    // Each entry's own bytes, local header to end of data: start -> end.
    // Entries that share bytes would be copied and unpacked once per entry.
    let mut spans: BTreeMap<u64, u64> = BTreeMap::new();
    let mut pos = to_usize(cd_off);
    let directory_end = cd_off.saturating_add(cd_size);
    while to_u64(pos) < directory_end {
        let line = directory_line(buf, pos)?;
        if items.len() >= util::MAX_ENTRIES {
            return Err(Error(format!("it has more than {} entries", util::MAX_ENTRIES)));
        }
        pos = line.next;
        let lfh_off = line.lfh_off.saturating_add(base);
        let (lfh, data_off, lcsize) = local_header(buf, lfh_off)?;
        let comp_len = if lcsize == 0 || lcsize == U32_MAX { line.csize } else { lcsize };
        let name = decode_zip_name(line.name_raw, lfh.flags);
        let is_dir = line.name_raw.ends_with(b"/");
        let data_end = data_off.saturating_add(comp_len);
        if data_end > to_u64(buf.len()) {
            return Err(Error(format!("entry {} runs past the end of the file", pointer::py_repr(&name))));
        }
        let before = spans.range(..=lfh_off).next_back().is_some_and(|(_, &end)| end > lfh_off);
        let after = spans.range(lfh_off..).next().is_some_and(|(&start, _)| start < data_end);
        if before || after {
            return Err(Error(format!("entry {} shares bytes with another entry", pointer::py_repr(&name))));
        }
        spans.insert(lfh_off, data_end);
        let use_dd = lfh.flags & GPF_DATA_DESCRIPTOR != 0;
        let dd_has_sig = use_dd && read_u32(buf, to_usize(data_end)) == Some(SIG_DD);
        let (method, flags) = (lfh.method, lfh.flags);
        let entry = Entry {
            name: name.clone(),
            name_raw: line.name_raw.to_vec(),
            is_dir,
            lfh,
            cd: line.cd,
            policy: Policy { use_data_descriptor: use_dd, dd_has_signature: dd_has_sig, ..Default::default() },
        };
        let start = to_usize(data_off);
        items.push(Item {
            name,
            entry,
            method,
            is_dir,
            comp: &buf[start..to_usize(data_end)],
            usize_: line.usize_,
            region: (start, to_usize(comp_len)),
            flags,
            opaque: None,
            data: None,
            part: None,
            path: None,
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
    let mut left = util::max_unpacked();
    for it in items.iter_mut() {
        let unpacked = unpack_one(it, left);
        it.opaque = None;
        it.data = None;
        match unpacked {
            None => {}
            Some(Ok(mut plain)) => {
                if let Cow::Owned(bytes) = &mut plain {
                    // the buffer was reserved by the header's claim
                    bytes.shrink_to_fit();
                    left = left.saturating_sub(to_u64(bytes.len()));
                }
                // from here on the size is the real one, not the header's
                it.usize_ = to_u64(plain.len());
                it.data = Some(plain);
            }
            Some(Err(err)) => it.opaque = Some(if err.0.is_empty() { "Error".into() } else { err.0 }),
        }
    }
}

/// An entry's plain bytes; None for a folder.
fn unpack_one<'doc>(it: &Item<'doc>, left: u64) -> Option<Result<Cow<'doc, [u8]>>> {
    if it.is_dir {
        return None;
    }
    if it.flags & GPF_ENCRYPTED != 0 {
        return Some(Err(Error("it is encrypted".into())));
    }
    let over = || {
        Error(format!(
            "it would unpack past the limit of {} MiB per document ({})",
            util::max_unpacked() >> 20,
            util::MAX_UNPACKED_ENV
        ))
    };
    if it.method != METHOD_STORE && !it.comp.is_empty() && it.usize_ > left {
        return Some(Err(over()));
    }
    let limit = to_usize(it.usize_).saturating_add(zlib::UNPACK_SLACK).min(to_usize(left));
    if othermethods::is_other(it.method) && it.usize_ > util::MAX_CODEC_SEARCH_BYTES {
        return Some(Err(Error("it is too large to search for its bzip2 or LZMA settings".into())));
    }
    Some(match it.method {
        METHOD_STORE => Ok(Cow::Borrowed(it.comp)),
        METHOD_DEFLATE if it.comp.is_empty() => Ok(Cow::Owned(Vec::new())),
        METHOD_DEFLATE => match zlib::inflate_raw(it.comp, to_usize(it.usize_), limit) {
            Ok((data, true)) => Ok(Cow::Owned(data)),
            Ok((_, false)) => Err(Error("its deflate stream is cut short".into())),
            Err(err) => Err(err),
        },
        method if othermethods::is_other(method) => othermethods::decompress(method, it.comp, limit).map(Cow::Owned),
        method => Err(Error(format!("it uses compression method {method}"))),
    })
}

/// Where each entry's plain bytes go in the parts tree.
pub fn assign_paths(items: &mut [Item<'_>]) -> Vec<(String, usize)> {
    let mut folders: BTreeSet<String> = BTreeSet::new();
    for it in items.iter() {
        // a name too deep for the tree is not stored under its name at all
        if !ziplayout::safe_name(&it.name) {
            continue;
        }
        let mut bits: Vec<&str> = util::rstrip(&it.name, "/").split('/').collect();
        if !it.is_dir {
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
    for (n, it) in items.iter_mut().enumerate() {
        it.part = None;
        it.path = None;
        if it.is_dir || it.opaque.is_some() {
            continue;
        }
        let name = &it.name;
        let path = if !ziplayout::safe_name(name) || taken.contains(name) || folders.contains(name) {
            it.part = Some(n);
            ziplayout::part_path(n, name)
        } else {
            taken.insert(name.clone());
            name.clone()
        };
        it.path = Some(path.clone());
        parts.push((path, n));
    }
    parts
}
