//! Residual and layout patches. Format `ZR1`: varint tags; tag = 2n copies n bytes of the
//! model's output, tag = 2n+1 then varint m skips n bytes of it and inserts
//! the next m bytes of the patch.

use crate::compression::difflib::{self, Tag};
use crate::num::{to_u64, to_usize};
use crate::util::{Error, Result, common_prefix};

/// The first bytes of every patch.
pub const PATCH_MAGIC: &[u8] = b"ZR1";
/// This many equal bytes in a row end a replaced piece; fewer are replaced along with it.
const SAME_RUN: usize = 8;
/// Inputs up to this size (together) are diffed with `SequenceMatcher`.
pub const DIFF_LIMIT: usize = 1 << 18;

/// Appends `n`, 7 bits a byte, lowest first; the top bit says that more follow.
pub fn varint(mut n: u64, out: &mut Vec<u8>) {
    loop {
        let [low, ..] = n.to_le_bytes();
        let byte = low & 0x7F;
        n >>= 7;
        if n != 0 {
            out.push(byte | 0x80);
        } else {
            out.push(byte);
            return;
        }
    }
}

/// The number `varint` wrote at `buf[i..]`, and the position after it.
pub fn read_varint(buf: &[u8], mut i: usize) -> Result<(u64, usize)> {
    let mut n: u64 = 0;
    let mut shift = 0_u32;
    loop {
        let Some(&byte) = buf.get(i) else {
            return Err(Error::new("truncated residual".into()));
        };
        i += 1;
        if shift < 64 {
            n |= u64::from(byte & 0x7F) << shift;
        }
        shift += 7;
        if byte & 0x80 == 0 {
            return Ok((n, i));
        }
    }
}

/// A patch from `have` (a model's output) to `want` (the original stream).
#[expect(
    clippy::indexing_slicing,
    reason = "Prefix and suffix together are no longer than the shorter side; the walk stays below the common length"
)]
pub fn make_patch(have: &[u8], want: &[u8]) -> Vec<u8> {
    let prefix = common_prefix(have, want);
    let lim = have.len().min(want.len()) - prefix;
    let mut suffix = 0;
    while suffix < lim && have[have.len() - 1 - suffix] == want[want.len() - 1 - suffix] {
        suffix += 1;
    }
    let mut ops = PATCH_MAGIC.to_vec();
    if prefix > 0 {
        varint(2 * to_u64(prefix), &mut ops);
    }
    let mid_have = &have[prefix..have.len() - suffix];
    let mid_want = &want[prefix..want.len() - suffix];
    if mid_have.len() == mid_want.len() {
        let n = mid_want.len();
        let mut i = 0;
        while i < n {
            let mut j = i;
            while j < n && mid_have[j] == mid_want[j] {
                j += 1;
            }
            if j > i {
                varint(2 * to_u64(j - i), &mut ops);
            }
            // (the last bytes differ, or they would be part of the suffix: j < n)
            let mut end = j;
            let mut same = 0;
            while end < n && same < SAME_RUN {
                same = if mid_have[end] == mid_want[end] { same + 1 } else { 0 };
                end += 1;
            }
            end -= same;
            varint(2 * to_u64(end - j) + 1, &mut ops);
            varint(to_u64(end - j), &mut ops);
            ops.extend_from_slice(&mid_want[j..end]);
            i = end;
        }
    } else {
        varint(2 * to_u64(mid_have.len()) + 1, &mut ops);
        varint(to_u64(mid_want.len()), &mut ops);
        ops.extend_from_slice(mid_want);
    }
    if suffix > 0 {
        varint(2 * to_u64(suffix), &mut ops);
    }
    ops
}

/// What `make_patch` or `diff_patch` was given as `want`, from the same `have` and the patch.
pub fn apply_patch(have: &[u8], patch: &[u8]) -> Result<Vec<u8>> {
    if !patch.starts_with(PATCH_MAGIC) {
        return Err(Error::new("not a zippy residual".into()));
    }
    let mut out = Vec::with_capacity(have.len() + 64);
    let mut i = PATCH_MAGIC.len();
    let mut src = 0_usize;
    while i < patch.len() {
        let (tag, after_tag) = read_varint(patch, i)?;
        // the next bytes of `have`, to copy or to skip; None: it has fewer
        let passed = src.checked_add(to_usize(tag >> 1)).and_then(|end| have.get(src..end));
        if tag & 1 == 1 {
            let (length, start) = read_varint(patch, after_tag)?;
            let inserted = start.checked_add(to_usize(length)).and_then(|end| patch.get(start..end));
            let (Some(skipped), Some(new)) = (passed, inserted) else {
                return Err(Error::new("residual runs past its data".into()));
            };
            out.extend_from_slice(new);
            i = start + new.len();
            src += skipped.len();
        } else {
            let Some(copied) = passed else {
                return Err(Error::new("residual copies past the model's output".into()));
            };
            out.extend_from_slice(copied);
            i = after_tag;
            src += copied.len();
        }
    }
    if src != have.len() {
        return Err(Error::new("residual does not use the whole model output".into()));
    }
    Ok(out)
}

/// Byte pairs the matcher would compare in one pass (the sum over byte
/// values of count in `old` times count in `new`): two long runs of few
/// distinct bytes cost billions of steps for a diff nobody needs.
const DIFF_WORK: u64 = 400_000_000;

/// The byte pairs one pass over `old` and `new` compares; see `DIFF_WORK`.
#[expect(clippy::indexing_slicing, reason = "The tables have a place for each of the 256 byte values")]
fn diff_work(old: &[u8], new: &[u8]) -> u64 {
    let (mut ca, mut cb) = ([0_u64; 256], [0_u64; 256]);
    for &x in old {
        ca[to_usize(x)] += 1;
    }
    for &x in new {
        cb[to_usize(x)] += 1;
    }
    ca.iter().zip(&cb).map(|(in_old, in_new)| in_old * in_new).sum()
}

/// `diff_patch` for one of many pieces of a document: `left` is what the
/// document may still spend on real diffs; once it is spent, the linear
/// patch.
pub fn diff_patch_within(have: &[u8], want: &[u8], left: &mut u64) -> Vec<u8> {
    if have == want {
        return diff_patch(have, want);
    }
    let cost = diff_work(have, want).max(to_u64(have.len() + want.len()));
    if cost > *left {
        return make_patch(have, want);
    }
    *left -= cost;
    diff_patch(have, want)
}

/// Real diffs of one document's layout, over all its gaps.
pub const DOC_DIFF_WORK: u64 = 4 * DIFF_WORK;

/// A patch in `make_patch`'s format, from a real diff when both are small.
#[expect(clippy::indexing_slicing, reason = "The opcodes name pieces of `want`")]
pub fn diff_patch(have: &[u8], want: &[u8]) -> Vec<u8> {
    if have == want {
        let mut out = PATCH_MAGIC.to_vec();
        if !have.is_empty() {
            varint(2 * to_u64(have.len()), &mut out);
        }
        return out;
    }
    if have.len() + want.len() > DIFF_LIMIT || diff_work(have, want) > DIFF_WORK {
        return make_patch(have, want);
    }
    let Some(found) = difflib::opcodes_within(have, want, 2 * DIFF_WORK) else {
        return make_patch(have, want);
    };
    let mut ops = PATCH_MAGIC.to_vec();
    for op in found {
        if op.tag == Tag::Equal {
            varint(2 * to_u64(op.i2 - op.i1), &mut ops);
        } else {
            varint(2 * to_u64(op.i2 - op.i1) + 1, &mut ops);
            varint(to_u64(op.j2 - op.j1), &mut ops);
            ops.extend_from_slice(&want[op.j1..op.j2]);
        }
    }
    let alt = make_patch(have, want);
    if alt.len() < ops.len() { alt } else { ops }
}

#[cfg(test)]
mod tests;
