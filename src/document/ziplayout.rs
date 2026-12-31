//! The one zip writer: smudge writes documents with it, clean
//! runs it on the original's compressed bytes and records what differs as a
//! layout patch. Also the reserved `.zippy/` paths and `safe_name`.

use std::borrow::Cow;
use std::mem;

use crate::compression::patch::{self, apply_patch, diff_patch, read_varint, varint};
use crate::document::pointer::Entry;
use crate::limits;
use crate::num::{to_u16, to_u32, to_u64, to_usize};
use crate::text;
use crate::util::{Error, Result};

/// The four bytes before each entry's data: a local file header.
pub const SIG_LFH: u32 = 0x0403_4B50;
/// The four bytes before each record of the central directory.
pub const SIG_CFH: u32 = 0x0201_4B50;
/// The four bytes before the record that ends the archive.
pub const SIG_EOCD: u32 = 0x0605_4B50;
/// The four bytes a data descriptor may start with.
pub const SIG_DD: u32 = 0x0807_4B50;
/// The zip method number of data that is not compressed.
pub const METHOD_STORE: u16 = 0;
/// The zip method number of deflate.
pub const METHOD_DEFLATE: u16 = 8;

/// The folder of a parts tree that holds what is not a part under its own name.
pub const RESERVED: &str = ".zippy";
/// Patches from what a compressor model writes to the original stream.
pub const RESIDUAL_DIR: &str = ".zippy/residual";
/// Parts that cannot go under their own name.
pub const PART_DIR: &str = ".zippy/part";
/// Compressed bytes of entries that are stored as they are.
pub const OPAQUE_DIR: &str = ".zippy/opaque";
/// The layout patch (`make_layout`).
pub const LAYOUT: &str = ".zippy/layout";
/// The whole document, when it is stored as it is.
pub const ORIGINAL: &str = ".zippy/original";

/// Where a part goes that cannot go under its own name: its number, with the
/// name's extension when that is short and plain.
pub fn part_path(n: usize, name: &str) -> String {
    let leaf = text::rstrip(name, "/").rsplit('/').next().unwrap_or("");
    let ext = if leaf.contains('.') { leaf.rsplit('.').next().unwrap_or("") } else { "" };
    let ok = !ext.is_empty() && ext.len() <= 8 && ext.bytes().all(|byte| byte.is_ascii_alphanumeric());
    if ok { format!("{PART_DIR}/{n}.{}", ext.to_ascii_lowercase()) } else { format!("{PART_DIR}/{n}") }
}

/// Where the plain bytes of entry `n` are in the parts tree.
pub fn entry_path(n: usize, entry: &Entry) -> String {
    if entry.policy.part.is_some() { part_path(n, &entry.name) } else { entry.name.clone() }
}

/// Where the residual of entry `n` is in the parts tree; `part` as in the entry's policy.
pub fn residual_path(n: usize, name: &str, part: Option<usize>) -> String {
    if part.is_some() { format!("{RESIDUAL_DIR}/{PART_DIR}/{n}") } else { format!("{RESIDUAL_DIR}/{name}") }
}

/// Where the compressed bytes of entry `n` are in the parts tree.
pub fn opaque_path(n: usize) -> String {
    format!("{OPAQUE_DIR}/{n}")
}

/// A deflate stream of no bytes, as compressors write it.
pub const EMPTY_DEFLATE: &[u8] = b"\x03\x00";

/// The data of a folder's entry: nothing, compressed with `method`.
pub fn dir_data(method: u16) -> &'static [u8] {
    if method == METHOD_DEFLATE { EMPTY_DEFLATE } else { b"" }
}

/// What the writer is handed for an entry: compressed bytes, crc32, plain size.
pub type Part<'data> = (Cow<'data, [u8]>, u32, u64);

/// The archive. `regions`, when given, receives (offset, length) of each
/// entry's data in the output, in entry order.
pub fn write_archive<'data>(
    entries: &[Entry],
    part: &mut dyn FnMut(usize, &Entry) -> Result<Part<'data>>,
    archive_comment: &[u8],
    mut regions: Option<&mut Vec<(usize, usize)>>,
) -> Result<Vec<u8>> {
    let mut out: Vec<u8> = Vec::new();
    let mut cd: Vec<u8> = Vec::new();
    for (n, entry) in entries.iter().enumerate() {
        let (lfh, directory, policy) = (&entry.lfh, &entry.cd, &entry.policy);
        let lfh_off = to_u64(out.len());
        let (comp, crc, unpacked) = part(n, entry)?;
        let csize = to_u64(comp.len());
        if csize >= 0xFFFF_FFFF || unpacked >= 0xFFFF_FFFF || lfh_off >= 0xFFFF_FFFF {
            return Err(Error("zip64 is not supported (an entry or offset exceeds 4 GiB)".into()));
        }
        let use_dd = policy.use_data_descriptor;
        if n == 0 {
            // a guess, not a promise: never more than 1 GiB up front, and a
            // refusal is this document's failure, not the process's
            let guess = comp.len().saturating_mul(entries.len().min(4)).saturating_add(4096).min(1 << 30);
            out.try_reserve(guess).map_err(|_err| Error("not enough memory to rebuild the document".into()))?;
        }
        out.extend_from_slice(&SIG_LFH.to_le_bytes());
        for value in [lfh.version_needed, lfh.flags, lfh.method, lfh.dos_time, lfh.dos_date] {
            out.extend_from_slice(&value.to_le_bytes());
        }
        for value in [
            if use_dd { 0 } else { crc },
            if use_dd { 0 } else { to_u32(csize) },
            if use_dd { 0 } else { to_u32(unpacked) },
        ] {
            out.extend_from_slice(&value.to_le_bytes());
        }
        out.extend_from_slice(&to_u16(entry.name_raw.len()).to_le_bytes());
        out.extend_from_slice(&to_u16(lfh.extra.len()).to_le_bytes());
        out.extend_from_slice(&entry.name_raw);
        out.extend_from_slice(&lfh.extra);
        if let Some(list) = regions.as_deref_mut() {
            list.push((out.len(), comp.len()));
        }
        out.extend_from_slice(&comp);
        if use_dd {
            if policy.dd_has_signature {
                out.extend_from_slice(&SIG_DD.to_le_bytes());
            }
            for value in [crc, to_u32(csize), to_u32(unpacked)] {
                out.extend_from_slice(&value.to_le_bytes());
            }
        }
        cd.extend_from_slice(&SIG_CFH.to_le_bytes());
        for value in [
            directory.version_made_by,
            directory.version_needed,
            lfh.flags,
            lfh.method,
            directory.dos_time,
            directory.dos_date,
        ] {
            cd.extend_from_slice(&value.to_le_bytes());
        }
        for value in [crc, to_u32(csize), to_u32(unpacked)] {
            cd.extend_from_slice(&value.to_le_bytes());
        }
        for value in [
            to_u16(entry.name_raw.len()),
            to_u16(directory.extra.len()),
            to_u16(directory.comment.len()),
            0,
            directory.internal_attr,
        ] {
            cd.extend_from_slice(&value.to_le_bytes());
        }
        cd.extend_from_slice(&directory.external_attr.to_le_bytes());
        cd.extend_from_slice(&to_u32(lfh_off).to_le_bytes());
        cd.extend_from_slice(&entry.name_raw);
        cd.extend_from_slice(&directory.extra);
        cd.extend_from_slice(&directory.comment);
    }
    let cd_start = to_u64(out.len());
    let cd_size = to_u64(cd.len());
    if cd_start >= 0xFFFF_FFFF || entries.len() >= 0xFFFF {
        return Err(Error("zip64 is not supported (too many entries or too large)".into()));
    }
    out.extend_from_slice(&cd);
    out.extend_from_slice(&SIG_EOCD.to_le_bytes());
    for value in [0_u16, 0, to_u16(entries.len()), to_u16(entries.len())] {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out.extend_from_slice(&to_u32(cd_size).to_le_bytes());
    out.extend_from_slice(&to_u32(cd_start).to_le_bytes());
    out.extend_from_slice(&to_u16(archive_comment.len()).to_le_bytes());
    out.extend_from_slice(archive_comment);
    Ok(out)
}

/// Characters that macOS file systems leave out when they compare names.
fn hfs_ignored(ch: char) -> bool {
    let code = u32::from(ch);
    (0x200C..0x2010).contains(&code)
        || (0x202A..0x202F).contains(&code)
        || (0x206A..0x2070).contains(&code)
        || code == 0xFEFF
}

/// Whether git, on some system, takes this path component for one of its own
/// files (`.git`, `.gitmodules`, ...).
fn git_name(component: &str) -> bool {
    let text: String = component.chars().filter(|&ch| !hfs_ignored(ch)).collect();
    let lower = text.to_lowercase();
    let base = text::rstrip(&lower, " .");
    // .git, .gitmodules, .gitattributes, .gitignore ... and the 8.3 names
    // NTFS gives them (git~1, gitmod~1, gi7eba~1, gitatt~1, gi7d29~1 ...):
    // a server that checks received objects rejects trees that hold them.
    // The last form is git's own fallback rule: eight characters, any prefix
    // of a hashed short name, then ~ and digits (gi7e~123, g~123456).
    base.starts_with(".git")
        || base == "git~1"
        || base.split_once('~').is_some_and(|(stem, n)| {
            let digits = !n.is_empty() && n.bytes().all(|byte| byte.is_ascii_digit());
            (["gitmod", "gi7eba", "gitatt", "gi7d29", "gitign", "gi250a"].contains(&stem)
                && n.starts_with(|ch: char| ch.is_ascii_digit()))
                || (digits
                    && base.len() == 8
                    && ["gi7eba", "gi7d29", "gi250a"].iter().any(|name| name.starts_with(stem)))
        })
}

/// A name that can be a path in the parts tree, and is not one of ours.
pub fn safe_name(name: &str) -> bool {
    if name.is_empty() || name.starts_with('/') || name.contains('\\') || name.contains(':') || name.contains('\0') {
        return false;
    }
    let trimmed = text::rstrip(name, "/");
    if trimmed.bytes().filter(|&byte| byte == b'/').count() >= limits::MAX_NAME_DEPTH {
        return false;
    }
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.iter().any(|path| path.is_empty() || *path == "." || *path == ".." || git_name(path)) {
        return false;
    }
    parts.first() != Some(&RESERVED)
}

// --- layout patch ------------------------------------------------------------

/// The first bytes of a layout patch.
pub const LAYOUT_MAGIC: &[u8] = b"ZL1";

/// The bytes between entries as (start, end): what is before each entry's data,
/// by entry number, and what follows the last. `order`: the entries as they
/// stand in the file, whose length is `total`.
#[expect(clippy::indexing_slicing, reason = "`order` holds the numbers of `regions`, and `gaps` is as long")]
fn gaps(regions: &[(usize, usize)], total: usize, order: &[usize]) -> (Vec<(usize, usize)>, (usize, usize)) {
    let mut gaps = vec![(0, 0); regions.len()];
    let mut prev = 0;
    for &n in order {
        let (off, len) = regions[n];
        gaps[n] = (prev, off);
        prev = off + len;
    }
    (gaps, (prev, total))
}

/// The patch that turns `written` into `original`. Error when the original's
/// entries overlap or share data.
#[expect(
    clippy::indexing_slicing,
    reason = "Regions of the original are checked first; `written` and its regions come from write_archive, one per entry"
)]
pub fn make_layout(
    original: &[u8],
    orig_regions: &[(usize, usize)],
    written: &[u8],
    w_regions: &[(usize, usize)],
) -> Result<Vec<u8>> {
    let mut order: Vec<usize> = (0..orig_regions.len()).collect();
    order.sort_by_key(|&n| (orig_regions[n].0, n));
    let mut prev_end = 0;
    for &n in &order {
        let (off, len) = orig_regions[n];
        if off < prev_end || off + len > original.len() {
            return Err(Error("entries overlap or run past the end".into()));
        }
        prev_end = off + len;
    }
    let (o_gaps, o_tail) = gaps(orig_regions, original.len(), &order);
    let w_order: Vec<usize> = (0..w_regions.len()).collect();
    let (w_gaps, w_tail) = gaps(w_regions, written.len(), &w_order);
    let mut out = LAYOUT_MAGIC.to_vec();
    let mut diff_left = patch::DOC_DIFF_WORK;
    let mut gap = |old: (usize, usize), new: (usize, usize), patches: &mut Vec<u8>| {
        let (theirs, ours) = (&original[old.0..old.1], &written[new.0..new.1]);
        if theirs == ours {
            patches.push(3);
        } else {
            let patch = patch::diff_patch_within(ours, theirs, &mut diff_left);
            patches.push(0);
            varint(to_u64(patch.len()), patches);
            patches.extend_from_slice(&patch);
        }
    };
    for &n in &order {
        gap(o_gaps[n], w_gaps[n], &mut out);
        let ((oo, ol), (wo, wl)) = (orig_regions[n], w_regions[n]);
        if original[oo..oo + ol] == written[wo..wo + wl] {
            out.push(1);
            varint(to_u64(n), &mut out);
        } else {
            let patch = diff_patch(&written[wo..wo + wl], &original[oo..oo + ol]);
            out.push(2);
            varint(to_u64(n), &mut out);
            varint(to_u64(patch.len()), &mut out);
            out.extend_from_slice(&patch);
        }
    }
    gap(o_tail, w_tail, &mut out);
    Ok(out)
}

/// The original document, from what `write_archive` wrote and the layout patch.
#[expect(
    clippy::indexing_slicing,
    reason = "Entry numbers and lengths from the patch are checked; `written` and its regions come from write_archive"
)]
pub fn apply_layout(written: &[u8], w_regions: &[(usize, usize)], patch: &[u8]) -> Result<Vec<u8>> {
    if !patch.starts_with(LAYOUT_MAGIC) {
        return Err(Error("not a zippy layout patch".into()));
    }
    let order: Vec<usize> = (0..w_regions.len()).collect();
    let (w_gaps, w_tail) = gaps(w_regions, written.len(), &order);
    let bad = || Error("bad layout patch".into());
    let mut out = Vec::with_capacity(written.len() + 1024);
    let mut i = LAYOUT_MAGIC.len();
    let mut pending: Option<&[u8]> = None;
    // Every entry is written once. Without this a few bytes of patch could
    // repeat a large entry until memory runs out.
    let mut used = vec![false; w_regions.len()];
    while i < patch.len() {
        let kind = patch[i];
        i += 1;
        if kind == 0 {
            let (len, start) = read_varint(patch, i)?;
            let end = start.checked_add(to_usize(len)).filter(|&end| end <= patch.len()).ok_or_else(bad)?;
            pending = Some(&patch[start..end]);
            i = end;
            continue;
        }
        if kind == 3 {
            pending = Some(b"");
            continue;
        }
        let (number, next) = read_varint(patch, i)?;
        i = next;
        let n = to_usize(number);
        let Some(gap_patch) = pending.take() else { return Err(bad()) };
        if n >= w_regions.len() || mem::replace(&mut used[n], true) {
            return Err(bad());
        }
        let known = w_gaps[n];
        if gap_patch.is_empty() {
            out.extend_from_slice(&written[known.0..known.1]);
        } else {
            out.extend_from_slice(&apply_patch(&written[known.0..known.1], gap_patch)?);
        }
        let (wo, wl) = w_regions[n];
        match kind {
            1 => out.extend_from_slice(&written[wo..wo + wl]),
            2 => {
                let (len, start) = read_varint(patch, i)?;
                let end = start.checked_add(to_usize(len)).filter(|&end| end <= patch.len()).ok_or_else(bad)?;
                out.extend_from_slice(&apply_patch(&written[wo..wo + wl], &patch[start..end])?);
                i = end;
            }
            _ => return Err(bad()),
        }
    }
    let Some(gap_patch) = pending else {
        return Err(Error("layout patch without its tail".into()));
    };
    if gap_patch.is_empty() {
        out.extend_from_slice(&written[w_tail.0..w_tail.1]);
    } else {
        out.extend_from_slice(&apply_patch(&written[w_tail.0..w_tail.1], gap_patch)?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
