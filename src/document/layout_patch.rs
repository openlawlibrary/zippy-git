//! The layout patch: from the archive as `zip_writer` writes it to the original
//! document, for zips with other bytes between the entries, or in another order.
//!
//! After `LAYOUT_MAGIC` it has, for each entry in the order of the file, what
//! stands before its data (`GAP_PATCH` or `GAP_SAME`) and the data
//! (`DATA_SAME` or `DATA_PATCH`); then what follows the last entry.

use std::mem;
use std::ops::Range;

use crate::compression::patch::{self, apply_patch, diff_patch, read_varint, varint};
use crate::document::zip_writer::Archive;
use crate::num::{to_u64, to_usize};
use crate::util::{Error, Result};

/// The first bytes of a layout patch.
pub const LAYOUT_MAGIC: &[u8] = b"ZL1";

/// The bytes before an entry differ: a patch follows, after its length.
const GAP_PATCH: u8 = 0;
/// The entry has the data the writer wrote: its number follows.
const DATA_SAME: u8 = 1;
/// The entry's data differs: its number and a patch follow, after its length.
const DATA_PATCH: u8 = 2;
/// The bytes before an entry are those the writer wrote.
const GAP_SAME: u8 = 3;

/// The bytes around the entries' data.
struct Gaps {
    /// what is before each entry's data, by entry number
    before: Vec<Range<usize>>,
    /// what follows the last
    tail: Range<usize>,
}

/// The bytes between `regions`; `order` has the entries as they stand in the
/// file, whose length is `total`.
#[expect(clippy::indexing_slicing, reason = "`order` holds the numbers of `regions`, and `before` is as long")]
fn gaps(regions: &[Range<usize>], total: usize, order: &[usize]) -> Gaps {
    let mut before = vec![0..0; regions.len()];
    let mut end = 0;
    for &n in order {
        before[n] = end..regions[n].start;
        end = regions[n].end;
    }
    Gaps { before, tail: end..total }
}

/// The gaps of an archive as the writer makes it: its entries stand in order.
fn written_gaps(written: &Archive) -> Gaps {
    let order: Vec<usize> = (0..written.regions.len()).collect();
    gaps(&written.regions, written.bytes.len(), &order)
}

/// The patch that turns `written` into `original`, whose entries' data is at
/// `regions`. Error when they overlap or share data.
#[expect(
    clippy::indexing_slicing,
    reason = "Regions of the original are checked first; those of `written` come from write_archive, one per entry"
)]
pub fn make_layout(original: &[u8], regions: &[Range<usize>], written: &Archive) -> Result<Vec<u8>> {
    let mut order: Vec<usize> = (0..regions.len()).collect();
    order.sort_by_key(|&n| (regions[n].start, n));
    let mut end = 0;
    for &n in &order {
        if regions[n].start < end || regions[n].end > original.len() {
            return Err(Error::new("entries overlap or run past the end".into()));
        }
        end = regions[n].end;
    }
    let (theirs, ours) = (gaps(regions, original.len(), &order), written_gaps(written));
    let mut out = LAYOUT_MAGIC.to_vec();
    let mut diff_left = patch::DOC_DIFF_WORK;
    let mut gap = |old: &Range<usize>, new: &Range<usize>, sink: &mut Vec<u8>| {
        let (have, want) = (&written.bytes[new.clone()], &original[old.clone()]);
        if have == want {
            sink.push(GAP_SAME);
        } else {
            let patch = patch::diff_patch_within(have, want, &mut diff_left);
            sink.push(GAP_PATCH);
            varint(to_u64(patch.len()), sink);
            sink.extend_from_slice(&patch);
        }
    };
    for &n in &order {
        gap(&theirs.before[n], &ours.before[n], &mut out);
        let (have, want) = (&written.bytes[written.regions[n].clone()], &original[regions[n].clone()]);
        if have == want {
            out.push(DATA_SAME);
            varint(to_u64(n), &mut out);
        } else {
            let patch = diff_patch(have, want);
            out.push(DATA_PATCH);
            varint(to_u64(n), &mut out);
            varint(to_u64(patch.len()), &mut out);
            out.extend_from_slice(&patch);
        }
    }
    gap(&theirs.tail, &ours.tail, &mut out);
    Ok(out)
}

/// The error for a patch that `make_layout` did not write.
fn bad() -> Error {
    Error::new("bad layout patch".into())
}

/// A layout patch while it is read.
struct Reader<'patch> {
    /// the whole patch
    patch: &'patch [u8],
    /// where to read next
    at: usize,
}

impl<'patch> Reader<'patch> {
    /// The kind of the next record; None at the end.
    fn kind(&mut self) -> Option<u8> {
        let kind = self.patch.get(self.at).copied()?;
        self.at += 1;
        Some(kind)
    }

    /// The next number.
    fn number(&mut self) -> Result<usize> {
        let (number, next) = read_varint(self.patch, self.at)?;
        self.at = next;
        Ok(to_usize(number))
    }

    /// The next patch of bytes: its length, then the patch itself.
    fn bytes(&mut self) -> Result<&'patch [u8]> {
        let len = self.number()?;
        let end = self.at.checked_add(len).ok_or_else(bad)?;
        let bytes = self.patch.get(self.at..end).ok_or_else(bad)?;
        self.at = end;
        Ok(bytes)
    }
}

/// The original document, from the archive as written and the layout patch.
#[expect(
    clippy::indexing_slicing,
    reason = "Entry numbers from the patch are checked; the regions of `written` come from write_archive"
)]
pub fn apply_layout(written: &Archive, patch: &[u8]) -> Result<Vec<u8>> {
    if !patch.starts_with(LAYOUT_MAGIC) {
        return Err(Error::new("not a zippy layout patch".into()));
    }
    let gaps = written_gaps(written);
    let mut out = Vec::with_capacity(written.bytes.len() + 1024);
    let gap = |range: &Range<usize>, change: Option<&[u8]>, sink: &mut Vec<u8>| -> Result<()> {
        let have = &written.bytes[range.clone()];
        match change {
            // an empty patch, too, leaves the bytes as they are
            None | Some([]) => sink.extend_from_slice(have),
            Some(bytes) => sink.extend_from_slice(&apply_patch(have, bytes)?),
        }
        Ok(())
    };
    let mut reader = Reader { patch, at: LAYOUT_MAGIC.len() };
    // what the patch says about the next gap, until the entry after it is known
    let mut pending: Option<Option<&[u8]>> = None;
    // Every entry is written once. Without this a few bytes of patch could
    // repeat a large entry until memory runs out.
    let mut used = vec![false; written.regions.len()];
    while let Some(kind) = reader.kind() {
        match kind {
            GAP_PATCH => pending = Some(Some(reader.bytes()?)),
            GAP_SAME => pending = Some(None),
            _ => {
                let n = reader.number()?;
                let change = pending.take().ok_or_else(bad)?;
                if n >= used.len() || mem::replace(&mut used[n], true) {
                    return Err(bad());
                }
                gap(&gaps.before[n], change, &mut out)?;
                let data = &written.bytes[written.regions[n].clone()];
                match kind {
                    DATA_SAME => out.extend_from_slice(data),
                    DATA_PATCH => out.extend_from_slice(&apply_patch(data, reader.bytes()?)?),
                    _ => return Err(bad()),
                }
            }
        }
    }
    let change = pending.ok_or_else(|| Error::new("layout patch without its tail".into()))?;
    gap(&gaps.tail, change, &mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests;
