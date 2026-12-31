//! Where things are in a parts tree: each part under its own name when git can
//! hold that name, and what is not a part under `.zippy/`.

use crate::limits;
use crate::pointer::Entry;
use crate::text;

/// The folder of a parts tree that holds what is not a part under its own name.
pub const RESERVED: &str = ".zippy";
/// Patches from what a compressor model writes to the original stream.
pub const RESIDUAL_DIR: &str = ".zippy/residual";
/// Parts that cannot go under their own name.
pub const PART_DIR: &str = ".zippy/part";
/// Compressed bytes of entries that are stored as they are.
pub const OPAQUE_DIR: &str = ".zippy/opaque";
/// The layout patch (`layout_patch`).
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
    if entry.part.is_some() { part_path(n, &entry.name) } else { entry.name.clone() }
}

/// Where the residual of entry `n` is in the parts tree.
pub fn residual_path(n: usize, entry: &Entry) -> String {
    if entry.part.is_some() {
        format!("{RESIDUAL_DIR}/{PART_DIR}/{n}")
    } else {
        format!("{RESIDUAL_DIR}/{}", entry.name)
    }
}

/// Where the compressed bytes of entry `n` are in the parts tree.
pub fn opaque_path(n: usize) -> String {
    format!("{OPAQUE_DIR}/{n}")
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

#[cfg(test)]
mod tests;
