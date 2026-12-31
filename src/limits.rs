//! Limits on what a document or a pointer may ask for.

use crate::num::to_u64;
use crate::util;

/// A pointer is a few KB; never read a large blob to find out.
pub const MAX_POINTER_BYTES: usize = 1 << 20;
/// Folder levels of a part's path in the parts tree. Real documents use a
/// handful; a deeper name is stored under `.zippy/part/<n>` instead.
pub const MAX_NAME_DEPTH: usize = 32;
/// Entries of one document (what a zip without zip64 can hold).
pub const MAX_ENTRIES: usize = 0xFFFE;
/// Extra fields and comments one pointer may describe, decoded.
pub const MAX_POINTER_FIELD_BYTES: usize = 64 << 20;
/// Bytes a fit may hand to the compressor for a part of `n` bytes, over all
/// its rounds: enough for every fit of the documents seen so far by a wide
/// margin, and the point where the later tiers take over.
pub fn fit_budget(n: usize) -> u64 {
    // The fixed part is small, and smaller still for a small part: a
    // document can have 65,534 entries, each fitted several times. So the
    // fits of one document cost at most a multiple of what it unpacks to.
    64 * to_u64(n) + FIT_FLOOR.min(256 * to_u64(n))
}

/// Compressor models of one document that later entries are tried with first.
pub const MAX_HINTS: usize = 8;

/// The part of `fit_budget` that does not depend on the size, except for small parts.
const FIT_FLOOR: u64 = 1 << 20;

/// Block ends one scan of a deflate stream records.
pub const MAX_SCAN_POINTS: usize = 1 << 20;

/// Block ends or flush points one fit will follow.
pub const MAX_FIT_POINTS: usize = 4096;
/// Files of one parts tree.
pub const MAX_PARTS: usize = 4 * 0xFFFF;

/// Plain bytes of one document's parts that the compressor search may be
/// run on: 128 MiB; the largest of 20,187 real documents needs 21 MB. The
/// search costs many compressions of each part, so without a total a
/// document of crafted parts keeps `git add` busy for hours. Parts are taken
/// largest first; one that no longer fits is not searched and is stored by
/// the next tier. Part of what decides a pointer, so it is no setting.
pub fn max_search() -> u64 {
    util::test_limit("ZIPPY_MAX_SEARCH_MB", 128).saturating_mul(1 << 20)
}

/// Plain bytes clean unpacks from one document: 1 GiB. Entries past it are
/// stored as their packed bytes, so the document still round-trips. No
/// setting, for the same reason.
pub fn max_unpacked() -> u64 {
    util::test_limit("ZIPPY_MAX_UNPACKED_MB", 1024).saturating_mul(1 << 20)
}

/// Bytes of parts a checkout reads for one document: what a zip without zip64 can hold.
pub const MAX_PARTS_BYTES: u64 = 4 << 30;

#[cfg(test)]
mod tests;
