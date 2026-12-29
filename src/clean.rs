//! A document becomes a parts tree plus a text pointer.
//! The tiers, in order: profile, deduced model, preflate corrections,
//! closest model + residual; a zip nothing can describe is stored whole.

use crate::num::{to_u64, to_usize};
use std::borrow::{Cow, ToOwned};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::env;
use std::mem;
use std::path::Path;
use std::ptr;
use std::result;
use std::str;
use std::sync::Mutex;

use git2::{ObjectType, Oid, Repository};

use crate::deduce::{self, Model, Params};
use crate::pointer::{self, BREAK_BLOCK, BREAK_FULL, BREAK_NONE, Entry, Policy};
use crate::profiles::{self, Flush, Profile, Shape};
use crate::util::{self, Error, Result, decode_zip_name, read_u16, read_u32, read_u64, sha256_hex};
use crate::ziplayout::{self, METHOD_DEFLATE, METHOD_STORE, SIG_CFH, SIG_DD, SIG_EOCD, SIG_LFH};
use crate::zlib::{self, Engine, crc32_of};
use crate::{breaks, cache, container, debug, info, lfs, othermethods, patch, preflate, setup, smudge, warning};

/// The flag of an encrypted entry in its header.
const GPF_ENCRYPTED: u16 = 0x0001;
/// The flag of an entry whose sizes follow its data.
const GPF_DATA_DESCRIPTOR: u16 = 0x0008;
/// How a zip64 end record starts.
const SIG_EOCD64: u32 = 0x0606_4B50;
/// How the record that says where the zip64 end record is starts.
const SIG_EOCD64_LOC: u32 = 0x0706_4B50;
/// In a 32-bit size or offset: the real number is in a zip64 field.
const U32_MAX: u64 = 0xFFFF_FFFF;
/// In the 16-bit number of entries: the real number is in the zip64 end record.
const U16_MAX: u16 = 0xFFFF;
/// Profiles whose block breaks are searched for one entry; each search costs many compressions.
const FIT_ATTEMPTS: usize = 3;
/// Set to anything: clean every document in full, even one the index already has.
pub const FULL_CLEAN_ENV: &str = "ZIPPY_FULL_CLEAN";
/// "0" turns off the search for a compressor model.
pub const DEDUCE_ENV: &str = "ZIPPY_DEDUCE";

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
    fn deflated(&self) -> bool {
        self.method == METHOD_DEFLATE && !self.is_dir && self.opaque.is_none()
    }
    /// Its unpacked bytes; empty for what has none.
    fn raw(&self) -> &[u8] {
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

/// The shape of a stream, from whether it has empty blocks and where those before its end are.
fn stream_shape(comp: &[u8], empty: bool, flushes: &[u64]) -> Shape {
    if !empty {
        return Shape::Plain;
    }
    if flushes.is_empty() && comp.ends_with(profiles::SYNC_TAIL) {
        return Shape::Tail;
    }
    Shape::Flushes
}

/// A deflated entry while a profile is searched for it.
struct Stream<'items, 'doc> {
    /// the entry's number
    index: usize,
    /// the entry itself
    item: &'items Item<'doc>,
    /// offsets of the empty blocks before its end
    flushes: Vec<u64>,
    /// which profiles can have written it at all
    shape: Shape,
}

/// The entries that have deflate data, largest first.
fn deflated_streams<'items, 'doc>(items: &'items [Item<'doc>]) -> Vec<Stream<'items, 'doc>> {
    let mut deflated: Vec<(usize, &Item)> =
        items.iter().enumerate().filter(|(_, it)| it.deflated() && !it.comp.is_empty()).collect();
    deflated.sort_by_key(|(_, it)| Reverse(it.comp.len()));
    deflated
        .into_iter()
        .map(|(index, item)| {
            let (empty, flushes) = match breaks::empty_blocks(item.comp, item.usize_) {
                Ok(blocks) => blocks,
                Err(err) => {
                    warning!("block scan failed for {}: {}", item.name, err);
                    (false, Vec::new())
                }
            };
            Stream { index, item, shape: stream_shape(item.comp, empty, &flushes), flushes }
        })
        .collect()
}

/// The kind of the breaks a profile needs to reproduce an entry, and their offsets.
type Fit = (u8, Vec<u64>);

/// What `profile` needs to reproduce the entry, or None when it cannot.
/// `allow_fit`: also search for block breaks, which costs many compressions.
fn fit_entry(stream: &Stream, profile: &Profile, allow_fit: bool) -> Result<Option<Fit>> {
    let (raw, comp, flushes) = (stream.item.raw(), stream.item.comp, &stream.flushes);
    if profile.flush == Flush::Full {
        let kind = if flushes.is_empty() { BREAK_NONE } else { BREAK_FULL };
        if profiles::entry_matches(raw, comp, profile, kind, flushes)? {
            return Ok(Some((kind, flushes.clone())));
        }
        return Ok(None);
    }
    if profiles::entry_matches(raw, comp, profile, BREAK_NONE, &[])? {
        return Ok(Some((BREAK_NONE, Vec::new())));
    }
    if !(allow_fit && profiles::fittable(profile)) {
        return Ok(None);
    }
    Ok(breaks::fit_breaks(raw, comp, stream.item.usize_, profile.level, profile.memlevel, profile.strategy)?
        .map(|offsets| (BREAK_BLOCK, offsets)))
}

/// Per entry number: the profile that reproduces it, as pointer text, with the kind and offsets of its breaks.
pub type Assign = BTreeMap<usize, (&'static str, u8, Vec<u64>)>;

/// The profiles by how much of the entry each reproduces, most first; ties keep their order.
fn ranked(profs: Vec<&'static Profile>, stream: &Stream) -> Result<Vec<&'static Profile>> {
    let mut scored = Vec::with_capacity(profs.len());
    for profile in profs {
        scored.push((Reverse(profiles::matching_prefix(stream.item.raw(), stream.item.comp, profile)?), profile));
    }
    scored.sort_by_key(|(prefix, _)| *prefix);
    Ok(scored.into_iter().map(|(_, profile)| profile).collect())
}

/// Whether `list` has this very entry of the profile table.
fn lists(list: &[&'static Profile], profile: &'static Profile) -> bool {
    list.iter().any(|other| ptr::eq(*other, profile))
}

/// The profile for every deflated entry, and the one most of them use (None: no entry has one).
fn choose_profile(items: &[Item]) -> Result<(Option<&'static str>, Assign)> {
    let streams = deflated_streams(items);
    let Some(largest) = streams.first() else {
        return Ok((profiles::table().first().map(|profile| profile.listed_spec), Assign::new()));
    };
    if let Some((profile, assign)) = one_profile_for_all(&streams, largest)? {
        return Ok((Some(profile), assign));
    }
    profile_per_entry(&streams)
}

/// The first profile that reproduces every entry, if there is one.
fn one_profile_for_all(streams: &[Stream], largest: &Stream) -> Result<Option<(&'static str, Assign)>> {
    let all = |shape: Shape| streams.iter().all(|stream| stream.shape == shape);
    let accepting = |shape: Shape| -> Vec<&'static Profile> {
        profiles::table()
            .iter()
            .filter(|profile| profile.flush != Flush::Full && profiles::accepts(profile, shape))
            .collect()
    };
    let mut candidates: Vec<&'static Profile> = Vec::new();
    if streams.iter().all(|stream| stream.shape != Shape::Plain) {
        candidates.extend(profiles::table().iter().filter(|profile| profile.flush == Flush::Full));
    }
    for shape in [Shape::Tail, Shape::Plain] {
        if all(shape) {
            candidates.extend(ranked(accepting(shape), largest)?);
        }
    }
    'candidates: for profile in candidates {
        let mut assign = Assign::new();
        for stream in streams {
            if let Some((kind, offsets)) = fit_entry(stream, profile, true)? {
                assign.insert(stream.index, (profile.listed_spec, kind, offsets));
            } else {
                debug!("Profile {} rejected", profile.name);
                continue 'candidates;
            }
        }
        info!("Profile {} reproduces every deflated entry", profile.name);
        return Ok(Some((profile.listed_spec, assign)));
    }
    Ok(None)
}

/// A profile for each entry that has one, and the one most of them use.
fn profile_per_entry(streams: &[Stream]) -> Result<(Option<&'static str>, Assign)> {
    let mut used: Vec<&'static Profile> = Vec::new();
    let mut assign = Assign::new();
    for stream in streams {
        let Some((profile, (kind, offsets))) = find_profile(stream, &used)? else {
            info!("No profile reproduces {}", stream.item.name);
            continue;
        };
        if !lists(&used, profile) {
            used.push(profile);
        }
        assign.insert(stream.index, (profile.listed_spec, kind, offsets));
    }
    let counts: Vec<(&'static str, usize)> = used
        .iter()
        .map(|profile| {
            let count = assign.values().filter(|(name, _, _)| *name == profile.listed_spec).count();
            (profile.listed_spec, count)
        })
        .collect();
    // of several with the same count the one found first; `max_by_key` takes the last
    let Some((default, _)) = counts.iter().rev().max_by_key(|(_, count)| *count) else {
        warning!("No profile reproduces any entry; the pointer records PROFILE fallback");
        return Ok((None, assign));
    };
    info!(
        "Profiles per entry: {}; {} for the fallback",
        counts.iter().map(|(n, count)| format!("{n} x{count}")).collect::<Vec<_>>().join(", "),
        streams.len() - assign.len()
    );
    Ok((Some(*default), assign))
}

/// The profile for one entry: those `used` by earlier entries first, then the
/// rest of the table, and only then the closest ones with block breaks.
fn find_profile(stream: &Stream, used: &[&'static Profile]) -> Result<Option<(&'static Profile, Fit)>> {
    let allowed: Vec<&'static Profile> =
        profiles::table().iter().filter(|profile| profiles::accepts(profile, stream.shape)).collect();
    let mut order: Vec<&'static Profile> = used.iter().copied().filter(|profile| lists(&allowed, profile)).collect();
    order.extend(allowed.iter().copied().filter(|profile| !lists(used, profile)));
    for profile in order {
        if let Some(fit) = fit_entry(stream, profile, false)? {
            return Ok(Some((profile, fit)));
        }
    }
    let mut fits: Vec<&'static Profile> =
        used.iter().copied().filter(|profile| lists(&allowed, profile) && profiles::fittable(profile)).collect();
    let fittable: Vec<_> = allowed.iter().copied().filter(|profile| profiles::fittable(profile)).collect();
    for profile in ranked(fittable, stream)? {
        if !lists(&fits, profile) {
            fits.push(profile);
        }
    }
    for profile in fits.into_iter().take(FIT_ATTEMPTS) {
        if let Some(fit) = fit_entry(stream, profile, true)? {
            return Ok(Some((profile, fit)));
        }
    }
    Ok(None)
}

/// The entries with these numbers, in archive order.
fn chosen<'items, 'doc>(items: &'items [Item<'doc>], wanted: &BTreeSet<usize>) -> Vec<(usize, &'items Item<'doc>)> {
    items.iter().enumerate().filter(|(i, _)| wanted.contains(i)).collect()
}

/// Corrections per entry, entries it failed on and why.
type Corrections = (BTreeMap<usize, Vec<u8>>, Vec<(usize, String)>);

/// The preflate tier for these deflated entries.
fn preflate_corrections(items: &[Item], deflated: &BTreeSet<usize>) -> Corrections {
    let entries = chosen(items, deflated);
    let streams: Vec<&[u8]> = entries.iter().map(|(_, it)| it.comp).collect();
    let results = preflate::split(&streams);
    let mut corrections = BTreeMap::new();
    let mut failed = Vec::new();
    for ((i, it), result) in entries.into_iter().zip(results) {
        match result {
            Ok(bytes) => {
                corrections.insert(i, bytes);
            }
            Err(why) => {
                warning!("preflate cannot model {}: {}", it.name, why);
                failed.push((i, format!("preflate cannot model it: {why}")));
            }
        }
    }
    info!(
        "Fallback {}: {} of {} deflated entries, {} bytes of corrections",
        preflate::version(),
        corrections.len(),
        deflated.len(),
        corrections.values().map(Vec::len).sum::<usize>()
    );
    (corrections, failed)
}

/// The exact model per entry, and the closest ones for the entries without.
type Deductions = (BTreeMap<usize, Model>, HashMap<usize, Vec<Model>>);

/// deduce for the entries no profile reproduces, largest first, hints first.
fn deduce_models(items: &[Item], todo: &BTreeSet<usize>) -> Result<Deductions> {
    let mut found = BTreeMap::new();
    let mut closest = HashMap::new();
    let mut hints: Vec<Model> = Vec::new();
    if env::var(DEDUCE_ENV).is_ok_and(|value| value == "0") {
        return Ok((found, closest));
    }
    let mut order = chosen(items, todo);
    order.sort_by_key(|(_, it)| Reverse(it.comp.len()));
    let mut left = util::max_search();
    for (i, it) in order {
        let size = to_u64(it.raw().len());
        if size > left {
            info!(
                "{} is not searched for its compressor: the document's parts are past {} MiB ({})",
                it.name,
                util::max_search() >> 20,
                util::MAX_SEARCH_ENV
            );
            continue;
        }
        left -= size;
        let key = cache::key(it.comp, &hints);
        let cached = key.as_deref().and_then(|text| cache::get(text, it.raw(), it.comp));
        let deduced = if let Some(deduced) = cached {
            debug!("deduce cache hit for {}", it.name);
            deduced
        } else {
            let searched = deduce::deduce(it.raw(), it.comp, &hints)?;
            if let Some(text) = &key {
                cache::put(text, &searched);
            }
            searched
        };
        if let Some(model) = deduced.model {
            let bare = Model::bare(model.params);
            if hints.len() < util::MAX_HINTS && !hints.contains(&bare) {
                hints.push(bare);
            }
            info!(
                "Deduced {}: deflate={} events={} ({} tried)",
                it.name,
                model.params_text(),
                if model.events.is_empty() { "-".to_owned() } else { model.events_text() },
                deduced.tried
            );
            found.insert(i, model);
        } else {
            info!("No compressor model reproduces {} ({} tried)", it.name, deduced.tried);
            closest.insert(i, deduced.nearest);
        }
    }
    Ok((found, closest))
}

/// What a residual is the difference to: the output of the closest compressor.
#[derive(Clone)]
enum ResModel {
    /// A deflate compressor with its settings and flushes.
    Deflate(Model),
    /// A bzip2 or LZMA compressor, as pointer text.
    Codec(String),
}

/// Closest model, the patch from its output, and why the entry needs one.
type Residual = (ResModel, Vec<u8>, String);

/// The last tier: for each entry in `todo` the closest compressor and a patch
/// from what it writes to the entry's real data, tried out before it is used.
#[expect(clippy::indexing_slicing, reason = "The numbers in `todo` were counted from `items`")]
#[expect(clippy::expect_used, reason = "`best_residual` always tries the model that only stores")]
fn residuals(
    items: &[Item],
    todo: &[(usize, String)],
    models: &HashMap<usize, Vec<Model>>,
    codecs: &BTreeMap<usize, Vec<String>>,
) -> Result<BTreeMap<usize, Residual>> {
    let mut out = BTreeMap::new();
    for (number, why) in todo {
        let i = *number;
        let it = &items[i];
        let (data, comp) = (it.raw(), it.comp);
        let (model, patch, have) = if othermethods::is_other(it.method) {
            let mut best: Option<(String, Vec<u8>)> = None;
            for codec in &codecs[&i] {
                let patch = patch::make_patch(&othermethods::compress(codec, data)?, comp);
                if best.as_ref().is_none_or(|current| patch.len() < current.1.len()) {
                    best = Some((codec.clone(), patch));
                }
            }
            let (codec, patch) = best.ok_or_else(|| Error(format!("no codec model for {}", it.name)))?;
            let have = othermethods::compress(&codec, data)?;
            (ResModel::Codec(codec), patch, have)
        } else {
            let default = [Model::bare(Params { engine: Engine::Zlib, level: 6, memlevel: 8, wbits: 15, strategy: 0 })];
            let near = models.get(&i).filter(|list| !list.is_empty()).map_or(&default[..], Vec::as_slice);
            let (model, patch) = deduce::best_residual(data, comp, near)?.expect("at least one model is tried");
            let have = deduce::compress(data, &model)?;
            (ResModel::Deflate(model), patch, have)
        };
        if patch::apply_patch(&have, &patch)? != comp {
            return Err(Error(format!("residual for {} does not rebuild it", it.name)));
        }
        out.insert(i, (model, patch, why.clone()));
    }
    Ok(out)
}

/// The exact codec per entry, and the closest ones for the entries without.
type CodecModels = (BTreeMap<usize, String>, BTreeMap<usize, Vec<String>>);

/// bzip2 and LZMA entries.
fn codec_models(items: &[Item]) -> Result<CodecModels> {
    let mut found = BTreeMap::new();
    let mut closest = BTreeMap::new();
    let mut left = util::MAX_CODEC_SEARCH_DOC;
    for (i, it) in items.iter().enumerate() {
        if it.is_dir || it.opaque.is_some() || !othermethods::is_other(it.method) {
            continue;
        }
        if to_u64(it.raw().len()) > left {
            // the document's search budget is spent: no search, a residual
            // against the first candidate
            closest.insert(i, othermethods::candidates(it.method, it.comp)?.into_iter().take(1).collect());
            continue;
        }
        left = left.saturating_sub(to_u64(it.raw().len()));
        let (exact, near) = othermethods::deduce(it.method, it.raw(), it.comp)?;
        match exact {
            Some(codec) => {
                found.insert(i, codec);
            }
            None => {
                closest.insert(i, near);
            }
        }
    }
    Ok((found, closest))
}

/// What the writer is handed for entry n.
pub fn writer_part<'doc>(entry: &Entry, comp: &'doc [u8], data: Option<&[u8]>) -> ziplayout::Part<'doc> {
    if entry.is_dir {
        return (Cow::Borrowed(ziplayout::dir_data(entry.lfh.method)), 0, 0);
    }
    match data {
        None => (Cow::Borrowed(comp), 0, 0),
        Some(bytes) => (Cow::Borrowed(comp), crc32_of(bytes), to_u64(bytes.len())),
    }
}

/// The patch that turns the archive as we write it into the original, or
/// None when they are the same.
#[expect(clippy::indexing_slicing, reason = "The writer asks for the entries it was given, one per item")]
fn layout(buf: &[u8], items: &[Item], comment: &[u8]) -> Result<Option<Vec<u8>>> {
    let entries: Vec<Entry> = items.iter().map(|it| it.entry.clone()).collect();
    let mut regions = Vec::new();
    let rebuilt = ziplayout::write_archive(
        &entries,
        &mut |n, entry| Ok(writer_part(entry, items[n].comp, items[n].data.as_deref())),
        comment,
        Some(&mut regions),
    )?;
    if rebuilt == buf {
        return Ok(None);
    }
    let orig: Vec<(usize, usize)> = items.iter().map(|it| it.region).collect();
    let patch = ziplayout::make_layout(buf, &orig, &rebuilt, &regions)?;
    if ziplayout::apply_layout(&rebuilt, &regions, &patch)? != buf {
        return Err(Error("the layout patch does not rebuild it".into()));
    }
    Ok(Some(patch))
}

/// How a document will be stored.
pub enum Plan<'doc> {
    /// Whole, because it cannot be described as a zip.
    Original {
        /// why, for the user
        reason: String,
        /// files to store next to it, by path
        parts: Vec<(String, Cow<'doc, [u8]>)>,
        /// folders to store next to it
        dirs: Vec<String>,
    },
    /// Unpacked, with all that is needed to rebuild it.
    Pointer(Box<PointerPlan<'doc>>),
}

/// What is stored for an unpacked document. The maps go by entry number.
pub struct PointerPlan<'doc> {
    /// the zip's entries
    items: Vec<Item<'doc>>,
    /// the pointer's PROFILE line
    profile: String,
    /// the profile and breaks of the entries that a profile reproduces
    assign: Assign,
    /// the pointer's FALLBACK line, when an entry has corrections
    fallback: Option<String>,
    /// preflate's corrections
    corrections: BTreeMap<usize, Vec<u8>>,
    /// the deduced compressors
    models: BTreeMap<usize, Model>,
    /// what is stored for the entries nothing reproduces exactly
    residual: BTreeMap<usize, Residual>,
    /// the settings of the bzip2 and LZMA entries
    codecs: BTreeMap<usize, String>,
    /// the patch for the bytes around the entries, when they are not the usual ones
    layout: Option<Vec<u8>>,
    /// the archive's comment
    comment: Vec<u8>,
    /// path in the parts tree and entry number of each unpacked part
    parts: Vec<(String, usize)>,
    /// the zip's own folder entries
    dirs: Vec<String>,
}

/// Goes through the tiers and decides how each entry of the document is described.
pub fn plan_document(buf: &[u8]) -> Result<Plan<'_>> {
    util::debug_fail("plan")?;
    let read = locate(buf).and_then(|(cd_off, cd_size, comment, base)| {
        let mut items = read_entries(buf, cd_off, cd_size, base)?;
        unpack(&mut items);
        Ok((items, comment))
    });
    let (mut items, comment) = match read {
        Ok(result) => result,
        Err(err) => {
            return Ok(Plan::Original {
                reason: format!("it is not a zip this extension can read ({err})"),
                parts: Vec::new(),
                dirs: Vec::new(),
            });
        }
    };
    if items.is_empty() {
        return Ok(Plan::Original { reason: "it has no zip entries".into(), parts: Vec::new(), dirs: Vec::new() });
    }
    let parts = assign_paths(&mut items);
    let dirs: Vec<String> = items
        .iter()
        .filter(|it| it.is_dir && ziplayout::safe_name(&it.name))
        .map(|it| util::rstrip(&it.name, "/").to_owned())
        .collect();
    let lay = layout(buf, &items, comment)?;

    let (profile_name, assign) = choose_profile(&items)?;
    let mut unexplained: Vec<(usize, String)> = Vec::new();
    let mut rest: BTreeSet<usize> = BTreeSet::new();
    for (i, it) in items.iter().enumerate().filter(|(_, it)| it.deflated()) {
        if it.comp.is_empty() {
            unexplained.push((i, "it has no deflate data".to_owned()));
            continue;
        }
        if !assign.contains_key(&i) {
            rest.insert(i);
        }
    }
    let mut corrections = BTreeMap::new();
    let mut models = BTreeMap::new();
    let mut closest = HashMap::new();
    if !rest.is_empty() {
        let (found, near) = deduce_models(&items, &rest)?;
        for i in found.keys() {
            rest.remove(i);
        }
        models = found;
        closest = near;
    }
    if !rest.is_empty() {
        let (made, failed) = preflate_corrections(&items, &rest);
        corrections = made;
        unexplained.extend(failed);
    }
    let (codecs, codec_closest) = codec_models(&items)?;
    unexplained.extend(codec_closest.keys().map(|&i| (i, "no bzip2/LZMA model reproduces it".into())));
    let residual = residuals(&items, &unexplained, &closest, &codec_closest)?;
    let profile = match profile_name {
        Some(path) => {
            info!("Recording compression profile: {path}");
            path.to_owned()
        }
        None => pointer::FALLBACK_PROFILE.to_owned(),
    };
    let fallback = (!corrections.is_empty()).then(preflate::version);
    Ok(Plan::Pointer(Box::new(PointerPlan {
        items,
        profile,
        assign,
        fallback,
        corrections,
        models,
        residual,
        codecs,
        layout: lay,
        comment: comment.to_vec(),
        parts,
        dirs,
    })))
}

// --- trees -------------------------------------------------------------------

/// A git tree while it is put together in memory.
enum Node<'doc> {
    /// A folder and what is in it, by name.
    Dir(BTreeMap<String, Node<'doc>>),
    /// The content of a file.
    File(Cow<'doc, [u8]>),
}

/// The content of `folder` inside `root`, made when it is not there yet;
/// `full` is the path to name in an error.
fn folder_node<'tree, 'doc>(
    root: &'tree mut BTreeMap<String, Node<'doc>>,
    folder: Option<&str>,
    full: &str,
) -> Result<&'tree mut BTreeMap<String, Node<'doc>>> {
    let mut node = root;
    for component in folder.into_iter().flat_map(|path| path.split('/')) {
        let next = node.entry(component.to_owned()).or_insert_with(|| Node::Dir(BTreeMap::new()));
        node = match next {
            Node::Dir(children) => children,
            Node::File(_) => return Err(Error(format!("{full}: a part and a folder share a name"))),
        };
    }
    Ok(node)
}

/// Writes a folder and all below it to the repository.
fn write_node(repo: &Repository, folder: &BTreeMap<String, Node>) -> Result<Oid> {
    let mut builder = repo.treebuilder(None)?;
    for (name, node) in folder {
        match node {
            Node::Dir(children) => {
                let oid = write_node(repo, children)?;
                builder.insert(name, oid, 0o040_000)?;
            }
            Node::File(bytes) => {
                let oid = repo.blob(bytes)?;
                builder.insert(name, oid, 0o100_644)?;
            }
        }
    }
    Ok(builder.write()?)
}

/// A git tree from {path: bytes} (+ directories that must exist), parts in
/// `lfs_exts` to the local LFS store.
pub fn write_tree(
    repo: &Repository,
    files: Vec<(String, Cow<[u8]>)>,
    dirs: &[String],
    lfs_exts: &BTreeSet<String>,
) -> Result<Oid> {
    let mut root: BTreeMap<String, Node> = BTreeMap::new();
    for folder in dirs {
        folder_node(&mut root, Some(folder), folder)?;
    }
    for (path, data) in files {
        let (folder, leaf) = path.rsplit_once('/').map_or((None, path.as_str()), |(folder, leaf)| (Some(folder), leaf));
        let node = folder_node(&mut root, folder, &path)?;
        if matches!(node.get(leaf), Some(Node::Dir(_))) {
            return Err(Error(format!("{path}: a part and a folder share a name")));
        }
        let blob = if path == ziplayout::ORIGINAL && !lfs_exts.is_empty() && !data.is_empty() {
            Cow::Owned(lfs::store(repo, &data)?)
        } else {
            match lfs::blob_for_part(repo, leaf, &data, lfs_exts)? {
                Some(bytes) => Cow::Owned(bytes),
                None => data,
            }
        };
        node.insert(leaf.to_owned(), Node::File(blob));
    }
    write_node(repo, &root)
}

/// The document's parts as a git tree and its pointer. On an error the caller
/// stores the document whole.
pub fn store_document(
    repo: &Repository,
    buf: &[u8],
    doc_hash: &str,
    lfs_exts: &BTreeSet<String>,
    display: &str,
) -> Result<(Oid, String)> {
    match plan_document(buf)? {
        Plan::Original { reason, mut parts, dirs } => {
            warning!("{display}: stored whole: {reason}");
            eprintln!(
                "[zippy] {}: stored whole, not unpacked for rebuilding, because {}",
                util::quote(display),
                util::quote(&reason)
            );
            parts.push((ziplayout::ORIGINAL.to_owned(), Cow::Borrowed(buf)));
            let tree = write_tree(repo, parts, &dirs, lfs_exts)?;
            let text = pointer::write(&tree.to_string(), doc_hash, pointer::ORIGINAL_PROFILE, &[], None, b"", false)?;
            Ok((tree, text))
        }
        Plan::Pointer(plan) => store_unpacked(repo, &plan, doc_hash, lfs_exts, display),
    }
}

/// The parts tree and the pointer of a document that can be rebuilt from its parts.
#[expect(clippy::indexing_slicing, reason = "The plan's entry numbers were counted from its items")]
fn store_unpacked(
    repo: &Repository,
    plan: &PointerPlan,
    doc_hash: &str,
    lfs_exts: &BTreeSet<String>,
    display: &str,
) -> Result<(Oid, String)> {
    let items = &plan.items;
    let mut files: Vec<(String, Cow<[u8]>)> =
        plan.parts.iter().map(|(path, n)| (path.clone(), Cow::Borrowed(items[*n].raw()))).collect();
    for (&i, (_, patch, _)) in &plan.residual {
        files.push((ziplayout::residual_path(i, &items[i].name, items[i].part), Cow::Borrowed(&**patch)));
    }
    let mut opaque = 0;
    let mut reasons: BTreeSet<String> = BTreeSet::new();
    for (i, it) in items.iter().enumerate() {
        if let Some(why) = &it.opaque {
            files.push((ziplayout::opaque_path(i), Cow::Borrowed(it.comp)));
            reasons.insert(format!("{}: {why}", it.name));
            opaque += 1;
        }
    }
    if opaque > 0 {
        warning!(
            "{display}: {} part(s) kept as stored, they cannot be unpacked: {}",
            opaque,
            reasons.into_iter().collect::<Vec<_>>().join("; ")
        );
    }
    if let Some(bytes) = &plan.layout {
        files.push((ziplayout::LAYOUT.to_owned(), Cow::Borrowed(&**bytes)));
    }
    if !plan.residual.is_empty() {
        let size: usize = plan.residual.values().map(|residual| residual.1.len()).sum();
        let comp: usize = plan.residual.keys().map(|&i| items[i].comp.len()).sum();
        let causes: BTreeSet<&str> = plan.residual.values().map(|residual| residual.2.as_str()).collect();
        warning!(
            "{display}: {} part(s) with a residual ({} of {} compressed bytes): {}",
            plan.residual.len(),
            thousands(size),
            thousands(comp),
            causes.into_iter().collect::<Vec<_>>().join("; ")
        );
    }
    let tree = write_tree(repo, files, &plan.dirs, lfs_exts)?;
    let entries = pointer_entries(plan);
    info!(
        "{} entries, profile {}, {} deduced, {} with preflate data, {} with a residual",
        entries.len(),
        plan.profile,
        plan.models.len(),
        plan.corrections.len(),
        plan.residual.len()
    );
    let text = pointer::write(
        &tree.to_string(),
        doc_hash,
        &plan.profile,
        &entries,
        plan.fallback.as_deref(),
        &plan.comment,
        plan.layout.is_some(),
    )?;
    Ok((tree, text))
}

/// A number with commas between the thousands, for messages.
fn thousands(n: usize) -> String {
    let text = n.to_string();
    let mut out = String::new();
    for (i, ch) in text.chars().enumerate() {
        if i > 0 && (text.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// The entries as the pointer describes them: each with the tier that rebuilds it.
fn pointer_entries(plan: &PointerPlan) -> Vec<Entry> {
    let mut out = Vec::with_capacity(plan.items.len());
    for (i, it) in plan.items.iter().enumerate() {
        let (name, kind, offs) = match plan.assign.get(&i) {
            Some((n, byte, offsets)) => (Some(*n), *byte, offsets.clone()),
            None => (None, BREAK_NONE, Vec::new()),
        };
        let mut entry = it.entry.clone();
        let (mut model, mut codec) = (plan.models.get(&i).cloned(), plan.codecs.get(&i).cloned());
        match plan.residual.get(&i).map(|residual| residual.0.clone()) {
            Some(ResModel::Deflate(found)) => model = Some(found),
            Some(ResModel::Codec(found)) => codec = Some(found),
            None => {}
        }
        entry.policy = Policy {
            use_data_descriptor: entry.policy.use_data_descriptor,
            dd_has_signature: entry.policy.dd_has_signature,
            break_kind: if offs.is_empty() { BREAK_NONE } else { kind },
            flush_offsets: offs.clone(),
            preflate: plan.corrections.get(&i).cloned(),
            profile: name.filter(|n| *n != plan.profile).map(ToOwned::to_owned),
            deflate: model.as_ref().map(Model::params_text),
            events: model.as_ref().map(Model::events_text).unwrap_or_default(),
            residual: plan.residual.contains_key(&i),
            codec,
            part: it.part,
            opaque: it.opaque.is_some(),
        };
        debug!(
            "entry {}: method={} dir={} comp={} uncomp={} profile={} breaks={}:{}",
            pointer::py_repr(&it.name),
            it.method,
            if it.is_dir { "True" } else { "False" },
            it.comp.len(),
            it.usize_,
            name.unwrap_or("-"),
            match kind {
                BREAK_NONE => "none",
                BREAK_FULL => "full",
                _ => "block",
            },
            if offs.is_empty() { "-".to_owned() } else { format!("{offs:?}") }
        );
        out.push(entry);
    }
    out
}

// --- fast path -----------------------------------------------------------------

/// Whether the parts tree has in LFS exactly the parts that `exts` sends
/// there today: after `git zippy track --lfs` it may not.
fn split_matches(repo: &Repository, tree: &git2::Tree, exts: &BTreeSet<String>, prefix: &str) -> Result<bool> {
    // The tree is named by a pointer in the index, so by whoever wrote the
    // commit: no parts tree clean writes is deeper or larger than this, and a
    // tree that is is not one to keep a pointer for.
    let mut left = util::MAX_PARTS;
    let mut passed = HashSet::new();
    split_matches_at(repo, tree, exts, prefix, 0, &mut left, &mut passed)
}

/// `passed`: subtrees already found to match. A subtree's answer depends on
/// the names inside it, and on where it is only for .zippy/original.
fn split_matches_at(
    repo: &Repository,
    tree: &git2::Tree,
    exts: &BTreeSet<String>,
    prefix: &str,
    depth: usize,
    left: &mut usize,
    passed: &mut HashSet<git2::Oid>,
) -> Result<bool> {
    let odb = repo.odb()?;
    for entry in tree {
        if *left == 0 {
            return Ok(false);
        }
        *left -= 1;
        let name = entry.name().ok_or_else(|| Error("tree entry name is not UTF-8".into()))?;
        let path = format!("{prefix}{name}");
        if entry.filemode() == 0o040_000 {
            if depth >= util::MAX_NAME_DEPTH + 4 {
                return Ok(false);
            }
            let anywhere = path != ziplayout::RESERVED;
            if anywhere && passed.contains(&entry.id()) {
                continue;
            }
            let sub = repo.find_tree(entry.id())?;
            if !split_matches_at(repo, &sub, exts, &format!("{path}/"), depth + 1, left, passed)? {
                return Ok(false);
            }
            if anywhere {
                passed.insert(entry.id());
            }
            continue;
        }
        let (size, _) = odb.read_header(entry.id())?;
        if size == 0 {
            continue;
        }
        let want = if path == ziplayout::ORIGINAL { !exts.is_empty() } else { exts.contains(&lfs::ext_of(name)) };
        let is_lfs =
            size <= lfs::MAX_POINTER_SIZE && lfs::parse_pointer(repo.find_blob(entry.id())?.content()).is_some();
        if want != is_lfs {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The index's pointer for `path` when it describes exactly these bytes.
pub fn kept_pointer(repo: &Repository, path: &str, doc_hash: &str, exts: &BTreeSet<String>) -> Option<Vec<u8>> {
    if env::var_os(FULL_CLEAN_ENV).is_some_and(|value| !value.is_empty()) {
        return None;
    }
    let result: Result<Option<Vec<u8>>> = (|| {
        let index = repo.index()?;
        let Some(entry) = index.get_path(Path::new(path), 0) else { return Ok(None) };
        let odb = repo.odb()?;
        let (size, kind) = odb.read_header(entry.id)?;
        if kind != ObjectType::Blob || size > crate::MAX_POINTER_BYTES {
            return Ok(None);
        }
        let blob = repo.find_blob(entry.id)?;
        let data = blob.content();
        if !pointer::is_pointer(data) {
            return Ok(None);
        }
        let text = str::from_utf8(data)?;
        let ptr = pointer::parse(text)?;
        if ptr.hash != doc_hash {
            return Ok(None);
        }
        let Ok(oid) = Oid::from_str(&ptr.tree) else { return Ok(None) };
        let Ok(tree) = repo.find_tree(oid) else { return Ok(None) };
        if !split_matches(repo, &tree, exts, "")? {
            return Ok(None);
        }
        // The HASH line is the pointer's own claim, and the pointer may have
        // come with a commit: it is kept only once it has rebuilt this
        // document here. Otherwise a pointer that names the document's hash
        // and someone else's parts would make this add a silent no-op.
        if !cache::is_verified(repo, entry.id) {
            // guarded: a pointer whose rebuild panics is one that does not rebuild
            let rebuilt = util::guard(|| {
                util::debug_fail("panic-kept")?;
                smudge::recreate_docx(repo, &ptr, path)
            });
            if rebuilt.is_err() {
                warning!(
                    "{path}: the pointer in the index names this document's hash but does not rebuild it; cleaning it again"
                );
                return Ok(None);
            }
            cache::mark_verified(repo, entry.id);
        }
        Ok(Some(data.to_vec()))
    })();
    result.ok().flatten()
}

/// Whether `data` is the very pointer the index has for this path.
fn is_index_pointer(repo: &Repository, rel_path: &str, data: &[u8]) -> bool {
    let Ok(index) = repo.index() else { return false };
    let Some(entry) = index.get_path(Path::new(rel_path), 0) else { return false };
    Oid::hash_object(ObjectType::Blob, data).is_ok_and(|oid| oid == entry.id)
}

/// Set to anything: also unpack documents that git holds as themselves.
pub const CONVERT_ENV: &str = "ZIPPY_CONVERT_PLAIN";

/// A document that git already holds as itself, not as a pointer: it was
/// committed where zippy was not installed (another machine, a web upload,
/// history from before zippy). While its bytes are the ones in the index it
/// stays as it is, so no clone shows it modified and old history needs no
/// rewrite; the first real change sends it through the whole process.
/// `git zippy convert` (`ZIPPY_CONVERT_PLAIN=1`) and `ZIPPY_FULL_CLEAN` turn
/// this off.
fn is_plain_in_index(repo: &Repository, rel_path: &str, data: &[u8]) -> bool {
    let off = |name: &str| env::var_os(name).is_some_and(|value| !value.is_empty());
    if off(CONVERT_ENV) || off(FULL_CLEAN_ENV) {
        return false;
    }
    let Ok(index) = repo.index() else { return false };
    let Some(entry) = index.get_path(Path::new(rel_path), 0) else { return false };
    // the size first: hashing a large document only to find it was edited would be waste
    let same_size = repo
        .odb()
        .and_then(|odb| odb.read_header(entry.id))
        .is_ok_and(|(size, kind)| kind == ObjectType::Blob && size == data.len());
    same_size && Oid::hash_object(ObjectType::Blob, data).is_ok_and(|oid| oid == entry.id)
}

/// "0" turns off the rebuild of each new pointer.
pub const VERIFY_ENV: &str = "ZIPPY_VERIFY_CLEAN";

/// The pointer clean is about to hand to git, proven: the document is rebuilt
/// from the stored parts tree and the pointer text exactly as a checkout
/// would do it, and must come out with the same sha256. A pointer that fails
/// is replaced by one that stores the document whole, so no pointer that
/// cannot be checked out leaves this function. `ZIPPY_VERIFY_CLEAN=0` skips
/// the rebuild (each tier has compared its own bytes already).
fn checked(
    repo: &Repository,
    docx: &[u8],
    doc_hash: &str,
    lfs_exts: &BTreeSet<String>,
    display: &str,
    tree: Oid,
    text: String,
) -> Result<(Oid, String)> {
    let verify = env::var(VERIFY_ENV).map_or(true, |value| value != "0");
    let result = pointer::parse(&text).and_then(|ptr| {
        if verify {
            util::debug_fail("rebuild")?;
            smudge::recreate_docx(repo, &ptr, display)?;
            cache::mark_verified_text(repo, text.as_bytes());
        }
        Ok(())
    });
    let Err(err) = result else { return Ok((tree, text)) };
    store_whole(repo, docx, doc_hash, lfs_exts, display, &format!("its rebuild check failed ({err})"))
}

/// The document as one blob (PROFILE original), read back before it is
/// trusted. The last resort: costs what plain git would, loses nothing.
fn store_whole(
    repo: &Repository,
    docx: &[u8],
    doc_hash: &str,
    lfs_exts: &BTreeSet<String>,
    display: &str,
    why: &str,
) -> Result<(Oid, String)> {
    let tree = write_tree(repo, vec![(ziplayout::ORIGINAL.to_owned(), Cow::Borrowed(docx))], &[], lfs_exts).map_err(
        |err| Error(format!("{display} could not be stored ({err}); it was to be stored whole, because {why}")),
    )?;
    crate::error!("{display}: stored whole: {why}");
    eprintln!(
        "[zippy] {}: stored whole, because {}. Please report this document's producer.",
        util::quote(display),
        util::quote(why)
    );
    let text = pointer::write(&tree.to_string(), doc_hash, pointer::ORIGINAL_PROFILE, &[], None, b"", false)?;
    let ptr = pointer::parse(&text)?;
    smudge::recreate_docx(repo, &ptr, display)
        .map_err(|err| Error(format!("the stored copy of {display} does not read back: {err}")))?;
    cache::mark_verified_text(repo, text.as_bytes());
    Ok((tree, text))
}

/// Why clean gives git no content for a path.
pub enum CleanError {
    /// The file must not be stored as it is; the text says what to do.
    Refused(String),
    /// Something went wrong.
    Failed(Error),
}

impl From<Error> for CleanError {
    fn from(err: Error) -> Self {
        CleanError::Failed(err)
    }
}

/// (pointer blob oid, parts tree oid) written by this process, not recorded yet.
pub static NEW_TREES: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// The pointer for `docx`, the content of `path` that git handed the filter.
pub fn clean_bytes(repo: &Repository, path: &str, docx: &[u8]) -> result::Result<Vec<u8>, CleanError> {
    // Windows callers may pass backslashes; elsewhere a backslash is an
    // ordinary character of the name and must stay one for the index lookup.
    let rel_path = if cfg!(windows) { path.replace('\\', "/") } else { path.to_owned() };
    info!("Cleaning {rel_path}: {} bytes", docx.len());
    cache::set_repo(repo.path());
    if pointer::is_pointer(docx) {
        if is_index_pointer(repo, &rel_path, docx) {
            info!("{rel_path}: holds the index's pointer text, kept as it is");
            return Ok(docx.to_vec());
        }
        crate::error!("{path}: worktree file is a pointer, not a document");
        return Err(CleanError::Refused(format!(
            "{path} contains pointer text, not a document, and it is not the pointer stored for this path.\n\
             Restore the files that still hold their own pointers with:\n      git zippy checkout\n\
             or this one alone: rm -f -- {quoted} && git checkout -- {quoted}",
            path = util::quote(path),
            quoted = util::sh_quote(path)
        )));
    }
    if is_plain_in_index(repo, &rel_path, docx) {
        info!("{rel_path}: committed as the document itself and unchanged; left as it is (git zippy convert)");
        return Ok(docx.to_vec());
    }
    let lfs_exts = lfs::extensions_for(repo, &rel_path);
    if !lfs_exts.is_empty() {
        info!("Parts with extensions {:?} go to LFS", lfs_exts.iter().collect::<Vec<_>>());
    }
    let hash = sha256_hex(docx);
    if let Some(kept) = kept_pointer(repo, &rel_path, &hash, &lfs_exts) {
        info!("{rel_path}: unchanged (HASH {hash}), kept the pointer in the index");
        return Ok(kept);
    }
    // Whatever goes wrong while describing the document (a zip nobody
    // foresaw, a bug), it is still stored: whole, and said so.
    let described = util::guard(|| {
        util::debug_fail("panic-clean")?;
        let (tree, text) = store_document(repo, docx, &hash, &lfs_exts, path)?;
        // A pointer this large is not read back as one (the hooks would skip
        // it and its parts would never be published): entries with huge
        // extra fields or comments. The document is stored whole instead.
        if text.len() > crate::MAX_POINTER_BYTES {
            return store_whole(
                repo,
                docx,
                &hash,
                &lfs_exts,
                path,
                &format!("its pointer would be larger than {} bytes", crate::MAX_POINTER_BYTES),
            );
        }
        checked(repo, docx, &hash, &lfs_exts, path, tree, text)
    });
    let (tree, text) = match described {
        Ok(value) => value,
        Err(err) => store_whole(
            repo,
            docx,
            &hash,
            &lfs_exts,
            path,
            &format!("it could not be unpacked for rebuilding ({err})"),
        )?,
    };
    info!("Wrote pointer for {rel_path}: tree={tree} hash={hash}");
    let data = text.into_bytes();
    let blob = Oid::hash_object(ObjectType::Blob, &data).map_err(Error::from)?;
    util::lock(&NEW_TREES).push((blob.to_string(), tree.to_string()));
    Ok(data)
}

/// Add `NEW_TREES` to refs/zippy/staged; a failure costs only the protection.
pub fn record_new_trees(repo: &Repository) {
    let trees: Vec<(String, String)> = mem::take(&mut *util::lock(&NEW_TREES));
    if trees.is_empty() {
        return;
    }
    if let Err(err) = container::record_staged(repo, &trees) {
        warning!("could not record {} parts tree(s) in refs/zippy/staged: {}", trees.len(), err);
        eprintln!(
            "[zippy] warning: could not protect {} new document version(s) from 'git gc' ({err}); commit and push them soon",
            trees.len()
        );
    }
    if let Some(wd) = repo.workdir() {
        setup::warn_if_hooks_inactive(wd);
    }
}

#[cfg(test)]
mod tests;
