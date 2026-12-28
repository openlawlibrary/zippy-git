//! A document becomes a parts tree plus a text pointer.
//! The tiers, in order: profile, deduced model, preflate corrections,
//! closest model + residual; a zip nothing can describe is stored whole.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Mutex;

use git2::{ObjectType, Oid, Repository};

use crate::deduce::{self, Model, Params};
use crate::pointer::{self, BREAK_BLOCK, BREAK_FULL, BREAK_NONE, Entry, Policy};
use crate::profiles::{self, Flush, Profile, Shape};
use crate::util::{Error, Result, decode_zip_name, read_u16, read_u32, read_u64, sha256_hex};
use crate::ziplayout::{self, METHOD_DEFLATE, METHOD_STORE, SIG_CFH, SIG_DD, SIG_EOCD, SIG_LFH};
use crate::zlib::crc32_of;
use crate::{breaks, debug, info, lfs, othermethods, preflate, warning};

const GPF_ENCRYPTED: u16 = 0x0001;
const GPF_DATA_DESCRIPTOR: u16 = 0x0008;
const SIG_EOCD64: u32 = 0x06064B50;
const SIG_EOCD64_LOC: u32 = 0x07064B50;
const U32_MAX: u64 = 0xFFFF_FFFF;
const U16_MAX: u16 = 0xFFFF;
const FIT_ATTEMPTS: usize = 3;
pub const FULL_CLEAN_ENV: &str = "ZIPPY_FULL_CLEAN";
pub const DEDUCE_ENV: &str = "ZIPPY_DEDUCE";

/// One zip entry being cleaned.
pub struct Item<'a> {
    pub name: String,
    pub entry: Entry,
    pub method: u16,
    pub is_dir: bool,
    pub comp: &'a [u8],
    pub usize_: u64,
    pub region: (usize, usize),
    pub flags: u16,
    pub opaque: Option<String>,
    pub data: Option<Cow<'a, [u8]>>,
    pub part: Option<usize>,
    pub path: Option<String>,
}

impl Item<'_> {
    fn deflated(&self) -> bool {
        self.method == METHOD_DEFLATE && !self.is_dir && self.opaque.is_none()
    }
    fn raw(&self) -> &[u8] {
        self.data.as_deref().unwrap_or(&[])
    }
}

/// Python slice semantics: clamped, never an error.
fn sl(buf: &[u8], a: usize, b: usize) -> &[u8] {
    let a = a.min(buf.len());
    &buf[a..b.clamp(a, buf.len())]
}

fn need_u16(b: &[u8], off: usize) -> Result<u16> {
    read_u16(b, off).ok_or_else(|| Error("unpack_from requires a buffer of at least 2 bytes".into()))
}

fn need_u32(b: &[u8], off: usize) -> Result<u32> {
    read_u32(b, off).ok_or_else(|| Error("unpack_from requires a buffer of at least 4 bytes".into()))
}

/// (central directory offset, size, archive comment, base).
pub fn locate(buf: &[u8]) -> Result<(u64, u64, &[u8], u64)> {
    let n = buf.len();
    if n >= 22 {
        let start = n - n.min(65557);
        let mut i = n - 22;
        loop {
            if read_u32(buf, i) == Some(SIG_EOCD) && i + 22 + read_u16(buf, i + 20).unwrap() as usize <= n {
                let mut cd_off = read_u32(buf, i + 16).unwrap() as u64;
                let mut cd_size = read_u32(buf, i + 12).unwrap() as u64;
                let comment = &buf[i + 22..i + 22 + read_u16(buf, i + 20).unwrap() as usize];
                if (cd_off == U32_MAX || cd_size == U32_MAX || read_u16(buf, i + 10) == Some(U16_MAX))
                    && i >= 20
                    && read_u32(buf, i - 20) == Some(SIG_EOCD64_LOC)
                {
                    let e64 = read_u64(buf, i - 12).unwrap();
                    if e64.checked_add(56).is_some_and(|e| e <= n as u64)
                        && read_u32(buf, e64 as usize) == Some(SIG_EOCD64)
                    {
                        cd_size = read_u64(buf, e64 as usize + 40).unwrap();
                        cd_off = read_u64(buf, e64 as usize + 48).unwrap();
                        return Ok((cd_off, cd_size, comment, 0));
                    }
                }
                let base = i as i128 - cd_size as i128 - cd_off as i128;
                if base > 0
                    && (cd_off + 4 > n as u64 || read_u32(buf, cd_off as usize) != Some(SIG_CFH))
                    && read_u32(buf, (cd_off as i128 + base) as usize) == Some(SIG_CFH)
                {
                    return Ok((cd_off + base as u64, cd_size, comment, base as u64));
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

fn zip64_values(extra: &[u8], usize_: u64, csize: u64, off: u64) -> (u64, u64, u64) {
    let mut p = 0usize;
    while p + 4 <= extra.len() {
        let hid = read_u16(extra, p).unwrap();
        let hlen = read_u16(extra, p + 2).unwrap() as usize;
        let body = sl(extra, p + 4, p + 4 + hlen);
        if hid == 1 {
            let mut q = 0usize;
            let mut vals = [usize_, csize, off];
            for v in vals.iter_mut() {
                if *v == U32_MAX && q + 8 <= body.len() {
                    *v = read_u64(body, q).unwrap();
                    q += 8;
                }
            }
            return (vals[0], vals[1], vals[2]);
        }
        p += 4 + hlen;
    }
    (usize_, csize, off)
}

/// One item per zip entry, in central directory order.
pub fn read_entries(buf: &[u8], cd_off: u64, cd_size: u64, base: u64) -> Result<Vec<Item<'_>>> {
    let mut items = Vec::new();
    // Each entry's own bytes, local header to end of data: start -> end.
    // Entries that share bytes would be copied and unpacked once per entry.
    let mut spans: BTreeMap<u64, u64> = BTreeMap::new();
    let n = buf.len();
    let mut p = cd_off as usize;
    let end = cd_off.saturating_add(cd_size);
    while (p as u64) < end {
        if p + 46 > n {
            return Err(Error(format!("unpack_from requires a buffer of at least {} bytes", p + 46)));
        }
        let sig = need_u32(buf, p)?;
        if sig != SIG_CFH {
            return Err(Error(format!("Invalid CFH signature at 0x{p:X}")));
        }
        if items.len() >= crate::util::MAX_ENTRIES {
            return Err(Error(format!("it has more than {} entries", crate::util::MAX_ENTRIES)));
        }
        let made = need_u16(buf, p + 4)?;
        let cd_ver = need_u16(buf, p + 6)?;
        let cd_time = need_u16(buf, p + 12)?;
        let cd_date = need_u16(buf, p + 14)?;
        need_u32(buf, p + 16)?; // the CRC: read like the other fields, not needed
        let csize = need_u32(buf, p + 20)? as u64;
        let usize_ = need_u32(buf, p + 24)? as u64;
        let nlen = need_u16(buf, p + 28)? as usize;
        let xlen = need_u16(buf, p + 30)? as usize;
        let clen = need_u16(buf, p + 32)? as usize;
        let iattr = need_u16(buf, p + 36)?;
        let eattr = need_u32(buf, p + 38)?;
        let lfh_off = need_u32(buf, p + 42)? as u64;
        p += 46;
        let name_raw = sl(buf, p, p + nlen);
        let extra_cd = sl(buf, p + nlen, p + nlen + xlen);
        let comment = sl(buf, p + nlen + xlen, p + nlen + xlen + clen);
        p += nlen + xlen + clen;
        let (usize_, csize, lfh_off) = zip64_values(extra_cd, usize_, csize, lfh_off);
        let lfh_off = lfh_off.saturating_add(base);
        if lfh_off.saturating_add(30) > n as u64 {
            return Err(Error(format!("unpack_from requires a buffer of at least {} bytes", lfh_off + 30)));
        }
        let lo = lfh_off as usize;
        if need_u32(buf, lo)? != SIG_LFH {
            return Err(Error(format!("Invalid LFH signature at 0x{lo:X}")));
        }
        let ver = need_u16(buf, lo + 4)?;
        let gpf = need_u16(buf, lo + 6)?;
        let method = need_u16(buf, lo + 8)?;
        let dtime = need_u16(buf, lo + 10)?;
        let ddate = need_u16(buf, lo + 12)?;
        let lcsize = need_u32(buf, lo + 18)? as u64;
        let lnlen = need_u16(buf, lo + 26)? as usize;
        let lxlen = need_u16(buf, lo + 28)? as usize;
        let extra_lfh = sl(buf, lo + 30 + lnlen, lo + 30 + lnlen + lxlen);
        let data_off = lo as u64 + 30 + lnlen as u64 + lxlen as u64;
        let comp_len = if lcsize == 0 || lcsize == U32_MAX { csize } else { lcsize };
        let use_dd = gpf & GPF_DATA_DESCRIPTOR != 0;
        let dd_has_sig = use_dd
            && data_off + comp_len + 4 <= n as u64
            && read_u32(buf, (data_off + comp_len) as usize) == Some(SIG_DD);
        let name = decode_zip_name(name_raw, gpf);
        let is_dir = name_raw.ends_with(b"/");
        if data_off.saturating_add(comp_len) > n as u64 {
            return Err(Error(format!("entry {} runs past the end of the file", pointer::py_repr(&name))));
        }
        let span = (lo as u64, data_off + comp_len);
        let before = spans.range(..=span.0).next_back().is_some_and(|(_, &end)| end > span.0);
        let after = spans.range(span.0..).next().is_some_and(|(&start, _)| start < span.1);
        if before || after {
            return Err(Error(format!("entry {} shares bytes with another entry", pointer::py_repr(&name))));
        }
        spans.insert(span.0, span.1);
        let entry = Entry {
            name: name.clone(),
            name_raw: name_raw.to_vec(),
            is_dir,
            lfh: pointer::Lfh {
                version_needed: ver,
                flags: gpf,
                method,
                dos_time: dtime,
                dos_date: ddate,
                extra: extra_lfh.to_vec(),
            },
            cd: pointer::Cd {
                version_made_by: made,
                version_needed: cd_ver,
                dos_time: cd_time,
                dos_date: cd_date,
                internal_attr: iattr,
                external_attr: eattr,
                extra: extra_cd.to_vec(),
                comment: comment.to_vec(),
            },
            policy: Policy { use_data_descriptor: use_dd, dd_has_signature: dd_has_sig, ..Default::default() },
        };
        let d = data_off as usize;
        items.push(Item {
            name,
            entry,
            method,
            is_dir,
            comp: &buf[d..d + comp_len as usize],
            usize_,
            region: (d, comp_len as usize),
            flags: gpf,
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
/// same total on the 2,019-document sample and a slower median (REPORT §4.5).
pub fn unpack(items: &mut [Item]) {
    // What is left of the document's budget of unpacked bytes: the sizes in
    // a zip's headers are the author's claim, and a few KB can unpack to GBs.
    let mut left = crate::util::max_unpacked();
    for it in items.iter_mut() {
        let r = unpack_one(it, left);
        it.opaque = None;
        it.data = None;
        match r {
            None => {}
            Some(Ok(mut d)) => {
                if let Cow::Owned(v) = &mut d {
                    // the buffer was reserved by the header's claim
                    v.shrink_to_fit();
                    left = left.saturating_sub(v.len() as u64);
                }
                // from here on the size is the real one, not the header's
                it.usize_ = d.len() as u64;
                it.data = Some(d)
            }
            Some(Err(e)) => it.opaque = Some(if e.0.is_empty() { "Error".into() } else { e.0 }),
        }
    }
}

/// An entry's plain bytes; None for a folder.
fn unpack_one<'a>(it: &Item<'a>, left: u64) -> Option<Result<Cow<'a, [u8]>>> {
    if it.is_dir {
        return None;
    }
    if it.flags & GPF_ENCRYPTED != 0 {
        return Some(Err(Error("it is encrypted".into())));
    }
    let over = || {
        Error(format!(
            "it would unpack past the limit of {} MiB per document ({})",
            crate::util::max_unpacked() >> 20,
            crate::util::MAX_UNPACKED_ENV
        ))
    };
    if it.method != METHOD_STORE && !it.comp.is_empty() && it.usize_ > left {
        return Some(Err(over()));
    }
    let limit = (it.usize_ as usize).saturating_add(crate::zlib::UNPACK_SLACK).min(left as usize);
    if othermethods::is_other(it.method) && it.usize_ > crate::util::MAX_CODEC_SEARCH_BYTES {
        return Some(Err(Error("it is too large to search for its bzip2 or LZMA settings".into())));
    }
    Some(match it.method {
        METHOD_STORE => Ok(Cow::Borrowed(it.comp)),
        METHOD_DEFLATE if it.comp.is_empty() => Ok(Cow::Owned(Vec::new())),
        METHOD_DEFLATE => match crate::zlib::inflate_raw(it.comp, it.usize_ as usize, limit) {
            Ok((data, true)) => Ok(Cow::Owned(data)),
            Ok((_, false)) => Err(Error("its deflate stream is cut short".into())),
            Err(e) => Err(e),
        },
        m if othermethods::is_other(m) => othermethods::decompress(m, it.comp, limit).map(Cow::Owned),
        m => Err(Error(format!("it uses compression method {m}"))),
    })
}

/// Where each entry's plain bytes go in the parts tree.
pub fn assign_paths<'a, 'b>(items: &'b mut [Item<'a>]) -> Vec<(String, usize)> {
    let mut folders: BTreeSet<String> = BTreeSet::new();
    for it in items.iter() {
        // a name too deep for the tree is not stored under its name at all
        if !ziplayout::safe_name(&it.name) {
            continue;
        }
        let bits: Vec<&str> = crate::util::rstrip(&it.name, "/").split('/').collect();
        let upto = if it.is_dir { bits.len() + 1 } else { bits.len() };
        for k in 1..upto {
            folders.insert(bits[..k].join("/"));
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
        if !ziplayout::safe_name(name) || taken.contains(name) || folders.contains(name) {
            it.part = Some(n);
            it.path = Some(ziplayout::part_path(n, name));
        } else {
            it.path = Some(name.clone());
            taken.insert(name.clone());
        }
        parts.push((it.path.clone().unwrap(), n));
    }
    parts
}

fn stream_shape(comp: &[u8], empty: bool, flushes: &[u64]) -> Shape {
    if !empty {
        return Shape::Plain;
    }
    if flushes.is_empty() && comp.ends_with(profiles::SYNC_TAIL) {
        return Shape::Tail;
    }
    Shape::Flushes
}

type Fit = (u8, Vec<u64>);

fn fit_entry(
    raw: &[u8],
    comp: &[u8],
    usize_: u64,
    flushes: &[u64],
    p: &Profile,
    allow_fit: bool,
) -> Result<Option<Fit>> {
    if p.flush == Flush::Full {
        let kind = if flushes.is_empty() { BREAK_NONE } else { BREAK_FULL };
        if profiles::entry_matches(raw, comp, p, kind, flushes)? {
            return Ok(Some((kind, flushes.to_vec())));
        }
        return Ok(None);
    }
    if profiles::entry_matches(raw, comp, p, BREAK_NONE, &[])? {
        return Ok(Some((BREAK_NONE, Vec::new())));
    }
    if !(allow_fit && profiles::fittable(p)) {
        return Ok(None);
    }
    Ok(breaks::fit_breaks(raw, comp, usize_, p.level, p.memlevel, p.strategy)?.map(|o| (BREAK_BLOCK, o)))
}

pub type Assign = BTreeMap<usize, (&'static str, u8, Vec<u64>)>;

/// The profile for every deflated entry.
fn choose_profile(items: &[Item]) -> Result<(Option<&'static str>, Assign)> {
    let mut deflated: Vec<usize> =
        (0..items.len()).filter(|&i| items[i].deflated() && !items[i].comp.is_empty()).collect();
    if deflated.is_empty() {
        return Ok((Some(profiles::table()[0].listed_spec), Assign::new()));
    }
    deflated.sort_by_key(|&i| std::cmp::Reverse(items[i].comp.len()));
    let probe = deflated[0];
    let mut flushes: HashMap<usize, Vec<u64>> = HashMap::new();
    let mut shape: HashMap<usize, Shape> = HashMap::new();
    for &i in &deflated {
        let (empty, f) = match breaks::empty_blocks(items[i].comp, items[i].usize_) {
            Ok(r) => r,
            Err(e) => {
                warning!("block scan failed for {}: {}", items[i].name, e);
                (false, Vec::new())
            }
        };
        shape.insert(i, stream_shape(items[i].comp, empty, &f));
        flushes.insert(i, f);
    }
    let usable: Vec<&'static Profile> = profiles::table().iter().collect();
    let ranked = |profs: Vec<&'static Profile>, i: usize| -> Result<Vec<&'static Profile>> {
        let mut scored = Vec::with_capacity(profs.len());
        for (n, p) in profs.into_iter().enumerate() {
            scored.push((std::cmp::Reverse(profiles::matching_prefix(items[i].raw(), items[i].comp, p)?), n, p));
        }
        scored.sort_by_key(|t| (t.0, t.1));
        Ok(scored.into_iter().map(|t| t.2).collect())
    };

    // 1. one profile for every entry
    let shapes: BTreeSet<u8> = deflated.iter().map(|i| shape[i] as u8).collect();
    let plain = Shape::Plain as u8;
    let tail_only = shapes.len() == 1 && shapes.contains(&(Shape::Tail as u8));
    let mut candidates: Vec<&'static Profile> = Vec::new();
    if !shapes.contains(&plain) {
        candidates.extend(usable.iter().copied().filter(|p| p.flush == Flush::Full));
        if tail_only {
            let tail: Vec<_> = usable
                .iter()
                .copied()
                .filter(|p| p.flush != Flush::Full && profiles::accepts(p, Shape::Tail))
                .collect();
            candidates.extend(ranked(tail, probe)?);
        }
    } else if shapes.len() == 1 {
        let pl: Vec<_> = usable.iter().copied().filter(|p| profiles::accepts(p, Shape::Plain)).collect();
        candidates.extend(ranked(pl, probe)?);
    }
    'cand: for p in candidates {
        let mut assign = Assign::new();
        for &i in &deflated {
            match fit_entry(items[i].raw(), items[i].comp, items[i].usize_, &flushes[&i], p, true)? {
                Some((k, o)) => {
                    assign.insert(i, (p.listed_spec, k, o));
                }
                None => {
                    debug!("Profile {} rejected", p.name);
                    continue 'cand;
                }
            }
        }
        info!("Profile {} reproduces every deflated entry", p.name);
        return Ok((Some(p.listed_spec), assign));
    }

    // 2. per entry
    let mut used: Vec<&'static Profile> = Vec::new();
    let mut assign = Assign::new();
    for &i in &deflated {
        let it = &items[i];
        let allowed: Vec<&'static Profile> =
            usable.iter().copied().filter(|p| profiles::accepts(p, shape[&i])).collect();
        let has = |v: &[&'static Profile], p: &'static Profile| v.iter().any(|q| std::ptr::eq(*q, p));
        let mut order: Vec<&'static Profile> = used.iter().copied().filter(|p| has(&allowed, p)).collect();
        order.extend(allowed.iter().copied().filter(|p| !has(&used, p)));
        let mut hit: Option<(&'static Profile, Fit)> = None;
        for p in order {
            if let Some(f) = fit_entry(it.raw(), it.comp, it.usize_, &flushes[&i], p, false)? {
                hit = Some((p, f));
                break;
            }
        }
        if hit.is_none() {
            let mut fits: Vec<&'static Profile> =
                used.iter().copied().filter(|p| has(&allowed, p) && profiles::fittable(p)).collect();
            let fittable: Vec<_> = allowed.iter().copied().filter(|p| profiles::fittable(p)).collect();
            for p in ranked(fittable, i)? {
                if !has(&fits, p) {
                    fits.push(p);
                }
            }
            for p in fits.into_iter().take(FIT_ATTEMPTS) {
                if let Some(f) = fit_entry(it.raw(), it.comp, it.usize_, &flushes[&i], p, true)? {
                    hit = Some((p, f));
                    break;
                }
            }
        }
        let Some((p, (k, o))) = hit else {
            info!("No profile reproduces {}", it.name);
            continue;
        };
        if !has(&used, p) {
            used.push(p);
        }
        assign.insert(i, (p.listed_spec, k, o));
    }
    if assign.is_empty() {
        warning!("No profile reproduces any entry; the pointer records PROFILE fallback");
        return Ok((None, assign));
    }
    let mut counts: Vec<(&'static str, usize)> = used.iter().map(|p| (p.listed_spec, 0)).collect();
    for (name, _, _) in assign.values() {
        counts.iter_mut().find(|c| c.0 == *name).unwrap().1 += 1;
    }
    let mut default = counts[0];
    for c in &counts[1..] {
        if c.1 > default.1 {
            default = *c;
        }
    }
    info!(
        "Profiles per entry: {}; {} for the fallback",
        counts.iter().map(|(n, c)| format!("{n} x{c}")).collect::<Vec<_>>().join(", "),
        deflated.len() - assign.len()
    );
    Ok((Some(default.0), assign))
}

/// Fallback version, corrections per entry, entries it failed on and why.
type Corrections = (Option<String>, BTreeMap<usize, Vec<u8>>, Vec<(usize, String)>);

/// The preflate tier for the entries in `only`.
fn preflate_corrections(items: &[Item], only: &BTreeSet<usize>) -> Corrections {
    let deflated: Vec<usize> =
        (0..items.len()).filter(|&i| items[i].deflated() && !items[i].comp.is_empty() && only.contains(&i)).collect();
    if deflated.is_empty() {
        return (None, BTreeMap::new(), Vec::new());
    }
    if !preflate::is_available() {
        let e = "the fallback compression (preflate-rs) is turned off by ZIPPY_PREFLATE";
        warning!("fallback unavailable: {e}");
        return (None, BTreeMap::new(), deflated.iter().map(|&i| (i, e.to_string())).collect());
    }
    let tool = preflate::version();
    let streams: Vec<&[u8]> = deflated.iter().map(|&i| items[i].comp).collect();
    let results = preflate::split(&streams);
    let mut corrections = BTreeMap::new();
    let mut failed = Vec::new();
    for (&i, r) in deflated.iter().zip(results) {
        match r {
            Ok(c) => {
                corrections.insert(i, c);
            }
            Err(why) => {
                warning!("preflate cannot model {}: {}", items[i].name, why);
                failed.push((i, format!("preflate cannot model it: {why}")));
            }
        }
    }
    info!(
        "Fallback {tool}: {} of {} deflated entries, {} bytes of corrections",
        corrections.len(),
        deflated.len(),
        corrections.values().map(|c| c.len()).sum::<usize>()
    );
    (Some(tool), corrections, failed)
}

/// The exact model per entry, and the closest ones for the entries without.
type Deductions = (BTreeMap<usize, Model>, HashMap<usize, Vec<Model>>);

/// deduce for the entries no profile reproduces, largest first, hints first.
fn deduce_models(items: &[Item], todo: &BTreeSet<usize>) -> Result<Deductions> {
    let mut found = BTreeMap::new();
    let mut closest = HashMap::new();
    let mut hints: Vec<Model> = Vec::new();
    if std::env::var(DEDUCE_ENV).map(|v| v == "0").unwrap_or(false) {
        return Ok((found, closest));
    }
    let mut order: Vec<usize> = todo.iter().copied().collect();
    order.sort_by_key(|&i| (std::cmp::Reverse(items[i].comp.len()), i));
    let mut left = crate::util::max_search();
    for i in order {
        let size = items[i].raw().len() as u64;
        if size > left {
            info!(
                "{} is not searched for its compressor: the document's parts are past {} MiB ({})",
                items[i].name,
                crate::util::max_search() >> 20,
                crate::util::MAX_SEARCH_ENV
            );
            continue;
        }
        left -= size;
        let key = crate::cache::key(items[i].comp, &hints, deduce::FIT_CANDIDATES);
        let cached = key.as_deref().and_then(|k| crate::cache::get(k, items[i].raw(), items[i].comp));
        let r = match cached {
            Some(r) => {
                debug!("deduce cache hit for {}", items[i].name);
                r
            }
            None => {
                let r = deduce::deduce(items[i].raw(), items[i].comp, &hints, deduce::FIT_CANDIDATES, false)?;
                if let Some(k) = &key {
                    crate::cache::put(k, &r);
                }
                r
            }
        };
        if let Some(m) = r.model {
            let bare = Model::bare(m.p);
            if hints.len() < crate::util::MAX_HINTS && !hints.contains(&bare) {
                hints.push(bare);
            }
            info!(
                "Deduced {}: deflate={} events={} ({} tried)",
                items[i].name,
                m.params_text(),
                if m.events.is_empty() { "-".to_string() } else { m.events_text() },
                r.tried
            );
            found.insert(i, m);
        } else {
            info!("No compressor model reproduces {} ({} tried)", items[i].name, r.tried);
            closest.insert(i, r.nearest);
        }
    }
    Ok((found, closest))
}

#[derive(Clone)]
enum ResModel {
    Deflate(Model),
    Codec(String),
}

enum Closest {
    Models(Vec<Model>),
    Codecs(Vec<String>),
}

/// Closest model, the patch from its output, and why the entry needs one.
type Residual = (ResModel, Vec<u8>, String);

fn residuals(
    items: &[Item],
    todo: &[(usize, String)],
    closest: &HashMap<usize, Closest>,
) -> Result<BTreeMap<usize, Residual>> {
    let mut out = BTreeMap::new();
    for (i, why) in todo {
        let i = *i;
        let (data, comp) = (items[i].raw(), items[i].comp);
        let (model, patch, have) = if othermethods::is_other(items[i].method) {
            let codecs: &[String] = match closest.get(&i) {
                Some(Closest::Codecs(c)) => c,
                _ => &[],
            };
            let mut best: Option<(String, Vec<u8>)> = None;
            for c in codecs {
                let patch = crate::patch::make_patch(&othermethods::compress(c, data)?, comp);
                if best.as_ref().is_none_or(|b| patch.len() < b.1.len()) {
                    best = Some((c.clone(), patch));
                }
            }
            let (c, patch) = best.ok_or_else(|| Error(format!("no codec model for {}", items[i].name)))?;
            let have = othermethods::compress(&c, data)?;
            (ResModel::Codec(c), patch, have)
        } else {
            let default = [Model::bare(Params {
                engine: crate::zlib::Engine::Zlib,
                level: 6,
                memlevel: 8,
                wbits: 15,
                strategy: 0,
            })];
            let near: &[Model] = match closest.get(&i) {
                Some(Closest::Models(m)) if !m.is_empty() => m,
                _ => &default,
            };
            let (m, patch) = deduce::best_residual(data, comp, near)?.unwrap();
            let have = deduce::compress(data, &m)?;
            (ResModel::Deflate(m), patch, have)
        };
        if crate::patch::apply_patch(&have, &patch)? != comp {
            return Err(Error(format!("residual for {} does not rebuild it", items[i].name)));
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
    let mut left = crate::util::MAX_CODEC_SEARCH_DOC;
    for (i, it) in items.iter().enumerate() {
        if it.is_dir || it.opaque.is_some() || !othermethods::is_other(it.method) {
            continue;
        }
        if (it.raw().len() as u64) > left {
            // the document's search budget is spent: no search, a residual
            // against the first candidate
            if let Some(first) = othermethods::candidates(it.method, it.comp)?.into_iter().next() {
                closest.insert(i, vec![first]);
                continue;
            }
        }
        left = left.saturating_sub(it.raw().len() as u64);
        let (codec, near) = othermethods::deduce(it.method, it.raw(), it.comp)?;
        match codec {
            Some(c) => {
                found.insert(i, c);
            }
            None => {
                closest.insert(i, near);
            }
        }
    }
    Ok((found, closest))
}

/// What the writer is handed for entry n.
pub fn writer_part<'a>(entry: &Entry, comp: &'a [u8], data: Option<&[u8]>) -> ziplayout::Part<'a> {
    if entry.is_dir {
        return (Cow::Borrowed(ziplayout::dir_data(entry.lfh.method)), 0, 0);
    }
    match data {
        None => (Cow::Borrowed(comp), 0, 0),
        Some(d) => (Cow::Borrowed(comp), crc32_of(d), d.len() as u64),
    }
}

fn layout(buf: &[u8], items: &[Item], comment: &[u8]) -> Result<Option<Vec<u8>>> {
    let entries: Vec<Entry> = items.iter().map(|it| it.entry.clone()).collect();
    let mut regions = Vec::new();
    let rebuilt = ziplayout::write_archive(
        &entries,
        &mut |n, e| Ok(writer_part(e, items[n].comp, items[n].data.as_deref())),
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

pub enum Plan<'a> {
    Original { reason: String, parts: Vec<(String, Cow<'a, [u8]>)>, dirs: Vec<String> },
    Pointer(Box<PointerPlan<'a>>),
}

pub struct PointerPlan<'a> {
    items: Vec<Item<'a>>,
    profile: String,
    assign: Assign,
    fallback: Option<String>,
    corrections: BTreeMap<usize, Vec<u8>>,
    models: BTreeMap<usize, Model>,
    residual: BTreeMap<usize, (ResModel, Vec<u8>, String)>,
    codecs: BTreeMap<usize, String>,
    layout: Option<Vec<u8>>,
    comment: Vec<u8>,
    parts: Vec<(String, usize)>,
    dirs: Vec<String>,
}

pub fn plan_document(buf: &[u8]) -> Result<Plan<'_>> {
    crate::util::debug_fail("plan")?;
    let (mut items, comment) = match (|| {
        let (cd_off, cd_size, comment, base) = locate(buf)?;
        let mut items = read_entries(buf, cd_off, cd_size, base)?;
        unpack(&mut items);
        Ok::<_, Error>((items, comment))
    })() {
        Ok(r) => r,
        Err(e) => {
            return Ok(Plan::Original {
                reason: format!("it is not a zip this extension can read ({e})"),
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
        .map(|it| crate::util::rstrip(&it.name, "/").to_string())
        .collect();
    let lay = match layout(buf, &items, comment) {
        Ok(l) => l,
        Err(e) => {
            let parts = parts.into_iter().map(|(p, n)| (p, items[n].data.take().unwrap_or_default())).collect();
            return Ok(Plan::Original { reason: format!("its zip layout cannot be described ({e})"), parts, dirs });
        }
    };

    let (profile_name, assign) = choose_profile(&items)?;
    let mut unexplained: Vec<(usize, String)> = (0..items.len())
        .filter(|&i| items[i].deflated() && items[i].comp.is_empty())
        .map(|i| (i, "it has no deflate data".to_string()))
        .collect();
    let mut rest: BTreeSet<usize> = (0..items.len())
        .filter(|&i| items[i].deflated() && !items[i].comp.is_empty() && !assign.contains_key(&i))
        .collect();
    let (mut fallback, mut corrections) = (None, BTreeMap::new());
    let mut models = BTreeMap::new();
    let mut closest: HashMap<usize, Closest> = HashMap::new();
    if !rest.is_empty() {
        let (m, c) = deduce_models(&items, &rest)?;
        for i in m.keys() {
            rest.remove(i);
        }
        models = m;
        closest.extend(c.into_iter().map(|(i, v)| (i, Closest::Models(v))));
    }
    if !rest.is_empty() {
        let (f, c, failed) = preflate_corrections(&items, &rest);
        fallback = f;
        corrections = c;
        unexplained.extend(failed);
    }
    let (codecs, codec_closest) = codec_models(&items)?;
    for (&i, near) in &codec_closest {
        unexplained.push((i, "no bzip2/LZMA model reproduces it".into()));
        closest.insert(i, Closest::Codecs(near.clone()));
    }
    let residual = residuals(&items, &unexplained, &closest)?;
    let profile = match profile_name {
        Some(p) => {
            info!("Recording compression profile: {p}");
            p.to_string()
        }
        None => pointer::FALLBACK_PROFILE.to_string(),
    };
    let fallback = if corrections.is_empty() { None } else { fallback };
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

enum Node<'a> {
    Dir(BTreeMap<String, Node<'a>>),
    File(Cow<'a, [u8]>),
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
    fn node_for<'m, 'a>(
        root: &'m mut BTreeMap<String, Node<'a>>,
        comps: &[&str],
        full: &str,
    ) -> Result<&'m mut BTreeMap<String, Node<'a>>> {
        let mut node = root;
        for c in comps {
            let next = node.entry(c.to_string()).or_insert_with(|| Node::Dir(BTreeMap::new()));
            node = match next {
                Node::Dir(m) => m,
                Node::File(_) => return Err(Error(format!("{full}: a part and a folder share a name"))),
            };
        }
        Ok(node)
    }
    for d in dirs {
        let comps: Vec<&str> = d.split('/').collect();
        node_for(&mut root, &comps, d)?;
    }
    for (path, data) in files {
        let comps: Vec<&str> = path.split('/').collect();
        let (leaf, folders) = comps.split_last().unwrap();
        let node = node_for(&mut root, folders, &path)?;
        if matches!(node.get(*leaf), Some(Node::Dir(_))) {
            return Err(Error(format!("{path}: a part and a folder share a name")));
        }
        let blob = if path == ziplayout::ORIGINAL && !lfs_exts.is_empty() && !data.is_empty() {
            Cow::Owned(lfs::store(repo, &data)?)
        } else {
            match lfs::blob_for_part(repo, leaf, &data, lfs_exts)? {
                Some(p) => Cow::Owned(p),
                None => data,
            }
        };
        node.insert(leaf.to_string(), Node::File(blob));
    }
    fn write(repo: &Repository, node: &BTreeMap<String, Node>) -> Result<Oid> {
        let mut b = repo.treebuilder(None)?;
        for (name, v) in node {
            match v {
                Node::Dir(m) => {
                    let oid = write(repo, m)?;
                    b.insert(name, oid, 0o040000)?;
                }
                Node::File(d) => {
                    let oid = repo.blob(d)?;
                    b.insert(name, oid, 0o100644)?;
                }
            }
        }
        Ok(b.write()?)
    }
    write(repo, &root)
}

/// The document's parts as a git tree and its pointer.
pub fn store_document(
    repo: &Repository,
    buf: &[u8],
    doc_hash: &str,
    lfs_exts: &BTreeSet<String>,
    display: &str,
) -> Result<(Oid, String)> {
    let plan = plan_document(buf)?;
    let original = |reason: &str| {
        warning!("{display}: stored whole: {reason}");
        eprintln!(
            "[zippy] {}: stored whole, not unpacked for rebuilding, because {}",
            crate::util::q(display),
            crate::util::q(reason)
        );
    };
    match plan {
        Plan::Original { reason, mut parts, dirs } => {
            original(&reason);
            parts.push((ziplayout::ORIGINAL.to_string(), Cow::Borrowed(buf)));
            let tree = match write_tree(repo, parts, &dirs, lfs_exts) {
                Ok(t) => t,
                Err(e) => {
                    original(&e.0);
                    write_tree(repo, vec![(ziplayout::ORIGINAL.to_string(), Cow::Borrowed(buf))], &[], lfs_exts)?
                }
            };
            let text = pointer::write(&tree.to_string(), doc_hash, pointer::ORIGINAL_PROFILE, &[], None, b"", false)?;
            Ok((tree, text))
        }
        Plan::Pointer(p) => {
            let p = *p;
            let items = &p.items;
            let mut files: Vec<(String, Cow<[u8]>)> =
                p.parts.iter().map(|(path, n)| (path.clone(), Cow::Borrowed(items[*n].raw()))).collect();
            for (&i, (_, patch, _)) in &p.residual {
                files.push((ziplayout::residual_path(i, &items[i].name, items[i].part), Cow::Borrowed(&patch[..])));
            }
            let opaque: Vec<usize> = (0..items.len()).filter(|&i| items[i].opaque.is_some()).collect();
            for &i in &opaque {
                files.push((ziplayout::opaque_path(i), Cow::Borrowed(items[i].comp)));
            }
            if !opaque.is_empty() {
                let reasons: BTreeSet<String> = opaque
                    .iter()
                    .map(|&i| format!("{}: {}", items[i].name, items[i].opaque.as_ref().unwrap()))
                    .collect();
                warning!(
                    "{display}: {} part(s) kept as stored, they cannot be unpacked: {}",
                    opaque.len(),
                    reasons.into_iter().collect::<Vec<_>>().join("; ")
                );
            }
            if let Some(l) = &p.layout {
                files.push((ziplayout::LAYOUT.to_string(), Cow::Borrowed(&l[..])));
            }
            if !p.residual.is_empty() {
                let size: usize = p.residual.values().map(|r| r.1.len()).sum();
                let comp: usize = p.residual.keys().map(|&i| items[i].comp.len()).sum();
                let reasons: BTreeSet<&str> = p.residual.values().map(|r| r.2.as_str()).collect();
                warning!(
                    "{display}: {} part(s) with a residual ({} of {} compressed bytes): {}",
                    p.residual.len(),
                    thousands(size),
                    thousands(comp),
                    reasons.into_iter().collect::<Vec<_>>().join("; ")
                );
            }
            let tree = match write_tree(repo, files, &p.dirs, lfs_exts) {
                Ok(t) => t,
                Err(e) => {
                    original(&e.0);
                    let tree =
                        write_tree(repo, vec![(ziplayout::ORIGINAL.to_string(), Cow::Borrowed(buf))], &[], lfs_exts)?;
                    let text =
                        pointer::write(&tree.to_string(), doc_hash, pointer::ORIGINAL_PROFILE, &[], None, b"", false)?;
                    return Ok((tree, text));
                }
            };
            let entries = pointer_entries(&p);
            info!(
                "{} entries, profile {}, {} deduced, {} with preflate data, {} with a residual",
                entries.len(),
                p.profile,
                p.models.len(),
                p.corrections.len(),
                p.residual.len()
            );
            let text = pointer::write(
                &tree.to_string(),
                doc_hash,
                &p.profile,
                &entries,
                p.fallback.as_deref(),
                &p.comment,
                p.layout.is_some(),
            )?;
            Ok((tree, text))
        }
    }
}

fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn pointer_entries(p: &PointerPlan) -> Vec<Entry> {
    let mut out = Vec::with_capacity(p.items.len());
    for (i, it) in p.items.iter().enumerate() {
        let (name, kind, offs) = match p.assign.get(&i) {
            Some((n, k, o)) => (Some(*n), *k, o.clone()),
            None => (None, BREAK_NONE, Vec::new()),
        };
        let mut e = it.entry.clone();
        let res = p.residual.get(&i).map(|r| r.0.clone());
        let mut model: Option<Model> = p.models.get(&i).cloned();
        let mut codec: Option<String> = p.codecs.get(&i).cloned();
        if model.is_none() {
            match res {
                Some(ResModel::Deflate(m)) => model = Some(m),
                Some(ResModel::Codec(c)) if codec.is_none() => codec = Some(c),
                _ => {}
            }
        }
        if codec.is_some() {
            model = None;
        }
        e.policy = Policy {
            use_data_descriptor: e.policy.use_data_descriptor,
            dd_has_signature: e.policy.dd_has_signature,
            break_kind: if offs.is_empty() { BREAK_NONE } else { kind },
            flush_offsets: offs.clone(),
            preflate: p.corrections.get(&i).cloned(),
            raw: false,
            profile: name.filter(|n| *n != p.profile).map(|n| n.to_string()),
            deflate: model.as_ref().map(|m| m.params_text()),
            events: model.as_ref().map(|m| m.events_text()).unwrap_or_default(),
            residual: p.residual.contains_key(&i),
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
            ["none", "full", "block"][kind as usize],
            if offs.is_empty() { "-".to_string() } else { format!("{offs:?}") }
        );
        out.push(e);
    }
    out
}

// --- fast path -----------------------------------------------------------------

fn split_matches(repo: &Repository, tree: &git2::Tree, exts: &BTreeSet<String>, prefix: &str) -> Result<bool> {
    // The tree is named by a pointer in the index, so by whoever wrote the
    // commit: no parts tree clean writes is deeper or larger than this, and a
    // tree that is is not one to keep a pointer for.
    let mut left = crate::util::MAX_PARTS;
    let mut passed = std::collections::HashSet::new();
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
    passed: &mut std::collections::HashSet<git2::Oid>,
) -> Result<bool> {
    let odb = repo.odb()?;
    for entry in tree.iter() {
        if *left == 0 {
            return Ok(false);
        }
        *left -= 1;
        let name = entry.name().ok_or_else(|| Error("tree entry name is not UTF-8".into()))?;
        let path = format!("{prefix}{name}");
        if entry.filemode() == 0o040000 {
            if depth >= crate::util::MAX_NAME_DEPTH + 4 {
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
    if std::env::var_os(FULL_CLEAN_ENV).is_some_and(|v| !v.is_empty()) {
        return None;
    }
    let r: Result<Option<Vec<u8>>> = (|| {
        let index = repo.index()?;
        let Some(entry) = index.get_path(std::path::Path::new(path), 0) else { return Ok(None) };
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
        let text = std::str::from_utf8(data)?;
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
        if !crate::cache::is_verified(repo, entry.id) {
            // guarded: a pointer whose rebuild panics is one that does not rebuild
            let rebuilt = crate::util::guard(|| {
                crate::util::debug_fail("panic-kept")?;
                crate::smudge::recreate_docx(repo, &ptr, path)
            });
            if rebuilt.is_err() {
                warning!(
                    "{path}: the pointer in the index names this document's hash but does not rebuild it; cleaning it again"
                );
                return Ok(None);
            }
            crate::cache::mark_verified(repo, entry.id);
        }
        Ok(Some(data.to_vec()))
    })();
    r.ok().flatten()
}

fn is_index_pointer(repo: &Repository, rel_path: &str, data: &[u8]) -> bool {
    let Ok(index) = repo.index() else { return false };
    let Some(e) = index.get_path(std::path::Path::new(rel_path), 0) else { return false };
    Oid::hash_object(ObjectType::Blob, data).map(|o| o == e.id).unwrap_or(false)
}

pub const CONVERT_ENV: &str = "ZIPPY_CONVERT_PLAIN";

/// A document that git already holds as itself, not as a pointer: it was
/// committed where zippy was not installed (another machine, a web upload,
/// history from before zippy). While its bytes are the ones in the index it
/// stays as it is, so no clone shows it modified and old history needs no
/// rewrite; the first real change sends it through the whole process.
/// `git zippy convert` (ZIPPY_CONVERT_PLAIN=1) and ZIPPY_FULL_CLEAN turn
/// this off.
fn is_plain_in_index(repo: &Repository, rel_path: &str, data: &[u8]) -> bool {
    let off = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    if off(CONVERT_ENV) || off(FULL_CLEAN_ENV) {
        return false;
    }
    let Ok(index) = repo.index() else { return false };
    let Some(e) = index.get_path(std::path::Path::new(rel_path), 0) else { return false };
    // the size first: hashing a large document only to find it was edited would be waste
    let same_size = repo
        .odb()
        .and_then(|o| o.read_header(e.id))
        .is_ok_and(|(size, kind)| kind == ObjectType::Blob && size == data.len());
    same_size && Oid::hash_object(ObjectType::Blob, data).is_ok_and(|o| o == e.id)
}

pub const VERIFY_ENV: &str = "ZIPPY_VERIFY_CLEAN";

/// The pointer clean is about to hand to git, proven: the document is rebuilt
/// from the stored parts tree and the pointer text exactly as a checkout
/// would do it, and must come out with the same sha256. A pointer that fails
/// is replaced by one that stores the document whole, so no pointer that
/// cannot be checked out leaves this function. ZIPPY_VERIFY_CLEAN=0 skips
/// the check (each tier has compared its own bytes already).
fn checked(
    repo: &Repository,
    docx: &[u8],
    doc_hash: &str,
    lfs_exts: &BTreeSet<String>,
    display: &str,
    tree: Oid,
    text: String,
) -> Result<(Oid, String)> {
    if std::env::var(VERIFY_ENV).is_ok_and(|v| v == "0") {
        return Ok((tree, text));
    }
    let r = pointer::parse(&text).and_then(|ptr| {
        if ptr.hash != doc_hash || ptr.tree != tree.to_string() {
            return Err(Error("the pointer does not read back as it was written".into()));
        }
        crate::util::debug_fail("rebuild")?;
        crate::smudge::recreate_docx(repo, &ptr, display).map(|_| ())
    });
    let Err(e) = r else {
        crate::cache::mark_verified_text(repo, text.as_bytes());
        return Ok((tree, text));
    };
    if text.contains(&format!("\nPROFILE {}\n", pointer::ORIGINAL_PROFILE)) {
        // nothing simpler to fall back to: the stored copy itself does not read back
        return Err(Error(format!("the stored copy of {display} does not read back: {e}")));
    }
    store_whole(repo, docx, doc_hash, lfs_exts, display, &format!("its rebuild check failed ({e})"))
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
    let tree = write_tree(repo, vec![(ziplayout::ORIGINAL.to_string(), Cow::Borrowed(docx))], &[], lfs_exts)
        .map_err(|e| Error(format!("{display} could not be stored ({e}); it was to be stored whole, because {why}")))?;
    crate::error!("{display}: stored whole: {why}");
    eprintln!(
        "[zippy] {}: stored whole, because {}. Please report this document's producer.",
        crate::util::q(display),
        crate::util::q(why)
    );
    let text = pointer::write(&tree.to_string(), doc_hash, pointer::ORIGINAL_PROFILE, &[], None, b"", false)?;
    let ptr = pointer::parse(&text)?;
    crate::smudge::recreate_docx(repo, &ptr, display)
        .map_err(|e| Error(format!("the stored copy of {display} does not read back: {e}")))?;
    crate::cache::mark_verified_text(repo, text.as_bytes());
    Ok((tree, text))
}

pub enum CleanError {
    Refused(String),
    Failed(Error),
}

impl From<Error> for CleanError {
    fn from(e: Error) -> Self {
        CleanError::Failed(e)
    }
}

/// (pointer blob oid, parts tree oid) written by this process, not recorded yet.
pub static NEW_TREES: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// The pointer for `docx`, the content of `path` that git handed the filter.
pub fn clean_bytes(repo: &Repository, path: &str, docx: &[u8]) -> std::result::Result<Vec<u8>, CleanError> {
    // Windows callers may pass backslashes; elsewhere a backslash is an
    // ordinary character of the name and must stay one for the index lookup.
    let rel_path = if cfg!(windows) { path.replace('\\', "/") } else { path.to_string() };
    info!("Cleaning {rel_path}: {} bytes", docx.len());
    crate::cache::set_repo(repo.path());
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
            path = crate::util::q(path),
            quoted = crate::util::sh_quote(path)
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
    let described = crate::util::guard(|| {
        crate::util::debug_fail("panic-clean")?;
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
        Ok(v) => v,
        Err(e) => {
            store_whole(repo, docx, &hash, &lfs_exts, path, &format!("it could not be unpacked for rebuilding ({e})"))?
        }
    };
    info!("Wrote pointer for {rel_path}: tree={tree} hash={hash}");
    let data = text.into_bytes();
    let blob = Oid::hash_object(ObjectType::Blob, &data).map_err(Error::from)?;
    NEW_TREES.lock().unwrap().push((blob.to_string(), tree.to_string()));
    Ok(data)
}

/// Add NEW_TREES to refs/zippy/staged; a failure costs only the protection.
pub fn record_new_trees(repo: &Repository) {
    let trees: Vec<(String, String)> = std::mem::take(&mut *NEW_TREES.lock().unwrap());
    if trees.is_empty() {
        return;
    }
    if let Err(e) = crate::container::record_staged(repo, &trees) {
        warning!("could not record {} parts tree(s) in refs/zippy/staged: {}", trees.len(), e);
        eprintln!(
            "[zippy] warning: could not protect {} new document version(s) from 'git gc' ({e}); commit and push them soon",
            trees.len()
        );
    }
    if let Some(wd) = repo.workdir() {
        crate::setup::warn_if_hooks_inactive(wd);
    }
}
