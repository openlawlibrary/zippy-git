//! The one zip writer: smudge writes documents with it, clean
//! runs it on the original's compressed bytes and records what differs as a
//! layout patch. Also the reserved `.zippy/` paths and `safe_name`.

use crate::patch::{apply_patch, diff_patch, read_varint, varint};
use crate::pointer::Entry;
use crate::util::{Error, Result, rstrip};
use std::borrow::Cow;

pub const SIG_LFH: u32 = 0x04034B50;
pub const SIG_CFH: u32 = 0x02014B50;
pub const SIG_EOCD: u32 = 0x06054B50;
pub const SIG_DD: u32 = 0x08074B50;
pub const METHOD_STORE: u16 = 0;
pub const METHOD_DEFLATE: u16 = 8;

pub const RESERVED: &str = ".zippy";
pub const RAW_DIR: &str = ".zippy/raw";
pub const RESIDUAL_DIR: &str = ".zippy/residual";
pub const PART_DIR: &str = ".zippy/part";
pub const OPAQUE_DIR: &str = ".zippy/opaque";
pub const LAYOUT: &str = ".zippy/layout";
pub const ORIGINAL: &str = ".zippy/original";

pub fn part_path(n: usize, name: &str) -> String {
    let leaf = rstrip(name, "/").rsplit('/').next().unwrap_or("");
    let ext = if leaf.contains('.') { leaf.rsplit('.').next().unwrap_or("") } else { "" };
    let ok = !ext.is_empty() && ext.len() <= 8 && ext.bytes().all(|b| b.is_ascii_alphanumeric());
    if ok { format!("{PART_DIR}/{n}.{}", ext.to_ascii_lowercase()) } else { format!("{PART_DIR}/{n}") }
}

pub fn entry_path(n: usize, ent: &Entry) -> String {
    if ent.policy.part.is_some() { part_path(n, &ent.name) } else { ent.name.clone() }
}

pub fn residual_path(n: usize, name: &str, part: Option<usize>) -> String {
    if part.is_some() { format!("{RESIDUAL_DIR}/{PART_DIR}/{n}") } else { format!("{RESIDUAL_DIR}/{name}") }
}

pub fn opaque_path(n: usize) -> String {
    format!("{OPAQUE_DIR}/{n}")
}

pub const EMPTY_DEFLATE: &[u8] = b"\x03\x00";

pub fn dir_data(method: u16) -> &'static [u8] {
    if method == METHOD_DEFLATE { EMPTY_DEFLATE } else { b"" }
}

/// What the writer is handed for an entry: compressed bytes, crc32, plain size.
pub type Part<'a> = (Cow<'a, [u8]>, u32, u64);

/// The archive. `regions`, when given, receives (offset, length) of each
/// entry's data in the output, in entry order.
pub fn write_archive<'a>(
    entries: &[Entry],
    part: &mut dyn FnMut(usize, &Entry) -> Result<Part<'a>>,
    archive_comment: &[u8],
    mut regions: Option<&mut Vec<(usize, usize)>>,
) -> Result<Vec<u8>> {
    let mut out: Vec<u8> = Vec::new();
    let mut cd: Vec<u8> = Vec::new();
    for (n, ent) in entries.iter().enumerate() {
        let (lfh, c, pol) = (&ent.lfh, &ent.cd, &ent.policy);
        let lfh_off = out.len() as u64;
        let (comp, crc, usize_) = part(n, ent)?;
        let csize = comp.len() as u64;
        if csize >= 0xFFFFFFFF || usize_ >= 0xFFFFFFFF || lfh_off >= 0xFFFFFFFF {
            return Err(Error("zip64 is not supported (an entry or offset exceeds 4 GiB)".into()));
        }
        let use_dd = pol.use_data_descriptor;
        if n == 0 {
            // a guess, not a promise: never more than 1 GiB up front, and a
            // refusal is this document's failure, not the process's
            let guess = comp.len().saturating_mul(entries.len().min(4)).saturating_add(4096).min(1 << 30);
            out.try_reserve(guess).map_err(|_| Error("not enough memory to rebuild the document".into()))?;
        }
        out.extend_from_slice(&SIG_LFH.to_le_bytes());
        for v in [lfh.version_needed, lfh.flags, lfh.method, lfh.dos_time, lfh.dos_date] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in [
            if use_dd { 0 } else { crc },
            if use_dd { 0 } else { csize as u32 },
            if use_dd { 0 } else { usize_ as u32 },
        ] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&(ent.name_raw.len() as u16).to_le_bytes());
        out.extend_from_slice(&(lfh.extra.len() as u16).to_le_bytes());
        out.extend_from_slice(&ent.name_raw);
        out.extend_from_slice(&lfh.extra);
        if let Some(r) = regions.as_deref_mut() {
            r.push((out.len(), comp.len()));
        }
        out.extend_from_slice(&comp);
        if use_dd {
            if pol.dd_has_signature {
                out.extend_from_slice(&SIG_DD.to_le_bytes());
            }
            for v in [crc, csize as u32, usize_ as u32] {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        cd.extend_from_slice(&SIG_CFH.to_le_bytes());
        for v in [c.version_made_by, c.version_needed, lfh.flags, lfh.method, c.dos_time, c.dos_date] {
            cd.extend_from_slice(&v.to_le_bytes());
        }
        for v in [crc, csize as u32, usize_ as u32] {
            cd.extend_from_slice(&v.to_le_bytes());
        }
        for v in [ent.name_raw.len() as u16, c.extra.len() as u16, c.comment.len() as u16, 0, c.internal_attr] {
            cd.extend_from_slice(&v.to_le_bytes());
        }
        cd.extend_from_slice(&c.external_attr.to_le_bytes());
        cd.extend_from_slice(&(lfh_off as u32).to_le_bytes());
        cd.extend_from_slice(&ent.name_raw);
        cd.extend_from_slice(&c.extra);
        cd.extend_from_slice(&c.comment);
    }
    let cd_start = out.len() as u64;
    let cd_size = cd.len() as u64;
    if cd_start >= 0xFFFFFFFF || entries.len() >= 0xFFFF {
        return Err(Error("zip64 is not supported (too many entries or too large)".into()));
    }
    out.extend_from_slice(&cd);
    out.extend_from_slice(&SIG_EOCD.to_le_bytes());
    for v in [0u16, 0, entries.len() as u16, entries.len() as u16] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&(cd_size as u32).to_le_bytes());
    out.extend_from_slice(&(cd_start as u32).to_le_bytes());
    out.extend_from_slice(&(archive_comment.len() as u16).to_le_bytes());
    out.extend_from_slice(archive_comment);
    Ok(out)
}

fn hfs_ignored(c: char) -> bool {
    let u = c as u32;
    (0x200C..0x2010).contains(&u) || (0x202A..0x202F).contains(&u) || (0x206A..0x2070).contains(&u) || u == 0xFEFF
}

fn git_name(component: &str) -> bool {
    let t: String = component.chars().filter(|&c| !hfs_ignored(c)).collect();
    let lower = t.to_lowercase();
    let base = rstrip(&lower, " .");
    // .git, .gitmodules, .gitattributes, .gitignore ... and the 8.3 names
    // NTFS gives them (git~1, gitmod~1, gi7eba~1, gitatt~1, gi7d29~1 ...):
    // a server that checks received objects rejects trees that hold them.
    // The last form is git's own fallback rule: eight characters, any prefix
    // of a hashed short name, then ~ and digits (gi7e~123, g~123456).
    base.starts_with(".git")
        || base == "git~1"
        || base.split_once('~').is_some_and(|(stem, n)| {
            let digits = !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
            (["gitmod", "gi7eba", "gitatt", "gi7d29", "gitign", "gi250a"].contains(&stem)
                && n.starts_with(|c: char| c.is_ascii_digit()))
                || (digits && base.len() == 8 && ["gi7eba", "gi7d29", "gi250a"].iter().any(|f| f.starts_with(stem)))
        })
}

/// A name that can be a path in the parts tree, and is not one of ours.
pub fn safe_name(name: &str) -> bool {
    if name.is_empty() || name.starts_with('/') || name.contains('\\') || name.contains(':') || name.contains('\0') {
        return false;
    }
    let trimmed = rstrip(name, "/");
    if trimmed.bytes().filter(|&b| b == b'/').count() >= crate::util::MAX_NAME_DEPTH {
        return false;
    }
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.iter().any(|p| p.is_empty() || *p == "." || *p == ".." || git_name(p)) {
        return false;
    }
    parts[0] != RESERVED
}

// --- layout patch ------------------------------------------------------------

pub const LAYOUT_MAGIC: &[u8] = b"ZL1";

fn gaps(regions: &[(usize, usize)], total: usize, order: &[usize]) -> (Vec<(usize, usize)>, (usize, usize)) {
    let mut g = vec![(0, 0); regions.len()];
    let mut prev = 0;
    for &n in order {
        let (off, ln) = regions[n];
        g[n] = (prev, off);
        prev = off + ln;
    }
    (g, (prev, total))
}

/// The patch that turns `written` into `original`. Error when the original's
/// entries overlap or share data.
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
        let (off, ln) = orig_regions[n];
        if off < prev_end || off + ln > original.len() {
            return Err(Error("entries overlap or run past the end".into()));
        }
        prev_end = off + ln;
    }
    let (o_gaps, o_tail) = gaps(orig_regions, original.len(), &order);
    let w_order: Vec<usize> = (0..w_regions.len()).collect();
    let (w_gaps, w_tail) = gaps(w_regions, written.len(), &w_order);
    let mut out = LAYOUT_MAGIC.to_vec();
    let mut diff_left = crate::patch::DOC_DIFF_WORK;
    let mut gap = |o: (usize, usize), w: (usize, usize), out: &mut Vec<u8>| {
        let (ob, wb) = (&original[o.0..o.1], &written[w.0..w.1]);
        if ob == wb {
            out.push(3);
        } else {
            let p = crate::patch::diff_patch_within(wb, ob, &mut diff_left);
            out.push(0);
            varint(p.len() as u64, out);
            out.extend_from_slice(&p);
        }
    };
    for &n in &order {
        gap(o_gaps[n], w_gaps[n], &mut out);
        let ((oo, ol), (wo, wl)) = (orig_regions[n], w_regions[n]);
        if original[oo..oo + ol] == written[wo..wo + wl] {
            out.push(1);
            varint(n as u64, &mut out);
        } else {
            let p = diff_patch(&written[wo..wo + wl], &original[oo..oo + ol]);
            out.push(2);
            varint(n as u64, &mut out);
            varint(p.len() as u64, &mut out);
            out.extend_from_slice(&p);
        }
    }
    gap(o_tail, w_tail, &mut out);
    Ok(out)
}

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
            let (ln, ni) = read_varint(patch, i)?;
            let end = ni.checked_add(ln as usize).filter(|&e| e <= patch.len()).ok_or_else(bad)?;
            pending = Some(&patch[ni..end]);
            i = end;
            continue;
        }
        if kind == 3 {
            pending = Some(b"");
            continue;
        }
        let (n, ni) = read_varint(patch, i)?;
        i = ni;
        let n = n as usize;
        let Some(pg) = pending.take() else { return Err(bad()) };
        if n >= w_regions.len() || std::mem::replace(&mut used[n], true) {
            return Err(bad());
        }
        let g = w_gaps[n];
        if pg.is_empty() {
            out.extend_from_slice(&written[g.0..g.1]);
        } else {
            out.extend_from_slice(&apply_patch(&written[g.0..g.1], pg)?);
        }
        let (wo, wl) = w_regions[n];
        match kind {
            1 => out.extend_from_slice(&written[wo..wo + wl]),
            2 => {
                let (ln, ni) = read_varint(patch, i)?;
                let end = ni.checked_add(ln as usize).filter(|&e| e <= patch.len()).ok_or_else(bad)?;
                out.extend_from_slice(&apply_patch(&written[wo..wo + wl], &patch[ni..end])?);
                i = end;
            }
            _ => return Err(bad()),
        }
    }
    let Some(pg) = pending else {
        return Err(Error("layout patch without its tail".into()));
    };
    if pg.is_empty() {
        out.extend_from_slice(&written[w_tail.0..w_tail.1]);
    } else {
        out.extend_from_slice(&apply_patch(&written[w_tail.0..w_tail.1], pg)?);
    }
    Ok(out)
}

#[cfg(test)]
mod name_tests {
    use super::safe_name;

    #[test]
    fn names_git_checks_are_not_part_paths() {
        for n in [
            ".git",
            ".GIT/config",
            "a/.gitmodules",
            ".gitattributes",
            ".gitignore",
            "x/GITMOD~1",
            "gi7eba~1",
            "GITATT~2",
            "git~1",
            ".git .",
            ".g\u{200c}it",
            "gi7eb~12/a.xml",
            "gi7e~123",
            "g~123456",
            "~1234567",
        ] {
            assert!(!safe_name(n), "{n}");
        }
        for n in [
            "word/document.xml",
            "gif~1.png",
            "git.txt",
            "a/gi.xml",
            "images/logo~2.png",
            "g~12345",
            "ab~12345",
            "gi7e~12x",
        ] {
            assert!(safe_name(n), "{n}");
        }
    }

    #[test]
    fn deep_names_are_not_part_paths() {
        let ok = vec!["a"; crate::util::MAX_NAME_DEPTH].join("/");
        let deep = vec!["a"; crate::util::MAX_NAME_DEPTH + 1].join("/");
        assert!(safe_name(&ok));
        assert!(!safe_name(&deep));
        assert!(!safe_name(&"a/".repeat(30_000)));
    }
}
