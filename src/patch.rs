//! Residual and layout patches (deduce.py: make_patch, apply_patch,
//! diff_patch). Format `ZR1`: varint tags; tag = 2n copies n bytes of the
//! model's output, tag = 2n+1 then varint m skips n bytes of it and inserts
//! the next m bytes of the patch.

use crate::util::{Error, Result, common_prefix};

pub const PATCH_MAGIC: &[u8] = b"ZR1";
const SAME_RUN: usize = 8;
/// Inputs up to this size (together) are diffed with SequenceMatcher.
pub const DIFF_LIMIT: usize = 1 << 18;

pub fn varint(mut n: u64, out: &mut Vec<u8>) {
    loop {
        let b = (n & 0x7F) as u8;
        n >>= 7;
        if n != 0 {
            out.push(b | 0x80);
        } else {
            out.push(b);
            return;
        }
    }
}

pub fn read_varint(buf: &[u8], mut i: usize) -> Result<(u64, usize)> {
    let mut n: u64 = 0;
    let mut shift = 0u32;
    loop {
        let Some(&b) = buf.get(i) else {
            return Err(Error("truncated residual".into()));
        };
        i += 1;
        if shift < 64 {
            n |= ((b & 0x7F) as u64) << shift;
        }
        shift += 7;
        if b & 0x80 == 0 {
            return Ok((n, i));
        }
    }
}

/// A patch from `have` (a model's output) to `want` (the original stream).
pub fn make_patch(have: &[u8], want: &[u8]) -> Vec<u8> {
    let p = common_prefix(have, want);
    let lim = have.len().min(want.len()) - p;
    let mut s = 0;
    while s < lim && have[have.len() - 1 - s] == want[want.len() - 1 - s] {
        s += 1;
    }
    let mut ops = PATCH_MAGIC.to_vec();
    if p > 0 {
        varint(2 * p as u64, &mut ops);
    }
    let mid_have = &have[p..have.len() - s];
    let mid_want = &want[p..want.len() - s];
    if mid_have.len() == mid_want.len() {
        let n = mid_want.len();
        let mut i = 0;
        while i < n {
            let mut j = i;
            while j < n && mid_have[j] == mid_want[j] {
                j += 1;
            }
            if j > i {
                varint(2 * (j - i) as u64, &mut ops);
            }
            if j >= n {
                break;
            }
            let mut k = j;
            let mut same = 0;
            while k < n && same < SAME_RUN {
                same = if mid_have[k] == mid_want[k] { same + 1 } else { 0 };
                k += 1;
            }
            k -= same;
            varint(2 * (k - j) as u64 + 1, &mut ops);
            varint((k - j) as u64, &mut ops);
            ops.extend_from_slice(&mid_want[j..k]);
            i = k;
        }
    } else if !mid_have.is_empty() || !mid_want.is_empty() {
        varint(2 * mid_have.len() as u64 + 1, &mut ops);
        varint(mid_want.len() as u64, &mut ops);
        ops.extend_from_slice(mid_want);
    }
    if s > 0 {
        varint(2 * s as u64, &mut ops);
    }
    ops
}

pub fn apply_patch(have: &[u8], patch: &[u8]) -> Result<Vec<u8>> {
    if !patch.starts_with(PATCH_MAGIC) {
        return Err(Error("not a zippy residual".into()));
    }
    let mut out = Vec::with_capacity(have.len() + 64);
    let mut i = PATCH_MAGIC.len();
    let mut src = 0usize;
    while i < patch.len() {
        let (tag, ni) = read_varint(patch, i)?;
        i = ni;
        let n = (tag >> 1) as usize;
        if tag & 1 == 1 {
            let (m, ni) = read_varint(patch, i)?;
            i = ni;
            let m = m as usize;
            if i.checked_add(m).is_none_or(|e| e > patch.len()) || src.checked_add(n).is_none_or(|e| e > have.len()) {
                return Err(Error("residual runs past its data".into()));
            }
            out.extend_from_slice(&patch[i..i + m]);
            i += m;
            src += n;
        } else {
            if src.checked_add(n).is_none_or(|e| e > have.len()) {
                return Err(Error("residual copies past the model's output".into()));
            }
            out.extend_from_slice(&have[src..src + n]);
            src += n;
        }
    }
    if src != have.len() {
        return Err(Error("residual does not use the whole model output".into()));
    }
    Ok(out)
}

/// Byte pairs the matcher would compare in one pass (the sum over byte
/// values of count in `a` times count in `b`): two long runs of few
/// distinct bytes cost billions of steps for a diff nobody needs.
const DIFF_WORK: u64 = 400_000_000;

fn diff_work(a: &[u8], b: &[u8]) -> u64 {
    let (mut ca, mut cb) = ([0u64; 256], [0u64; 256]);
    for &x in a {
        ca[x as usize] += 1;
    }
    for &x in b {
        cb[x as usize] += 1;
    }
    (0..256).map(|i| ca[i] * cb[i]).sum()
}

/// diff_patch for one of many pieces of a document: `left` is what the
/// document may still spend on real diffs; once it is spent, the linear
/// patch.
pub fn diff_patch_within(have: &[u8], want: &[u8], left: &mut u64) -> Vec<u8> {
    if have == want {
        return diff_patch(have, want);
    }
    let cost = diff_work(have, want).max((have.len() + want.len()) as u64);
    if cost > *left {
        return make_patch(have, want);
    }
    *left -= cost;
    diff_patch(have, want)
}

/// Real diffs of one document's layout, over all its gaps.
pub const DOC_DIFF_WORK: u64 = 4 * DIFF_WORK;

/// A patch in make_patch's format, from a real diff when both are small.
pub fn diff_patch(have: &[u8], want: &[u8]) -> Vec<u8> {
    if have == want {
        let mut p = PATCH_MAGIC.to_vec();
        if !have.is_empty() {
            varint(2 * have.len() as u64, &mut p);
        }
        return p;
    }
    if have.len() + want.len() > DIFF_LIMIT || diff_work(have, want) > DIFF_WORK {
        return make_patch(have, want);
    }
    let Some(found) = crate::difflib::opcodes_within(have, want, 2 * DIFF_WORK) else {
        return make_patch(have, want);
    };
    let mut ops = PATCH_MAGIC.to_vec();
    for op in found {
        if op.tag == crate::difflib::Tag::Equal {
            varint(2 * (op.i2 - op.i1) as u64, &mut ops);
        } else {
            varint(2 * (op.i2 - op.i1) as u64 + 1, &mut ops);
            varint((op.j2 - op.j1) as u64, &mut ops);
            ops.extend_from_slice(&want[op.j1..op.j2]);
        }
    }
    let alt = make_patch(have, want);
    if alt.len() < ops.len() { alt } else { ops }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_entropy_regions_skip_the_quadratic_diff() {
        // two 120 KB regions of two byte values: the matcher would compare ~7e9 pairs
        let a: Vec<u8> = (0..120_000).map(|i| if i % 7 == 0 { b'a' } else { b'b' }).collect();
        let b: Vec<u8> = (0..120_000).map(|i| if i % 5 == 0 { b'a' } else { b'b' }).collect();
        assert!(diff_work(&a, &b) > DIFF_WORK);
        let start = std::time::Instant::now();
        let p = diff_patch(&a, &b);
        assert!(start.elapsed().as_secs() < 5);
        assert_eq!(apply_patch(&a, &p).unwrap(), b);
        // ordinary gaps (zip headers) still get a real diff
        let x = b"PK\x03\x04 header bytes of an entry, version 20".repeat(20);
        let mut y = x.clone();
        y[100] ^= 1;
        assert!(diff_work(&x, &y) < DIFF_WORK);
        assert!(diff_patch(&x, &y).len() < 40);
    }

    #[test]
    fn many_pieces_of_one_document_share_a_diff_budget() {
        let a = vec![7u8; 14_000];
        let mut b = a.clone();
        b.push(8);
        let mut left = DOC_DIFF_WORK;
        let mut paid = 0;
        for _ in 0..100 {
            let before = left;
            let p = diff_patch_within(&a, &b, &mut left);
            assert_eq!(apply_patch(&a, &p).unwrap(), b);
            if left < before {
                paid += 1;
            }
        }
        // 14,000 * 14,001 pairs each: the budget pays for 8 real diffs, the rest are linear
        assert_eq!(paid, 8);
    }

    #[test]
    fn one_byte_matches_do_not_make_the_diff_cubic() {
        // a = x1 x2 ..., b = x1 y x2 y ...: every pass finds a one-byte match
        let a: Vec<u8> = (0..60_000u32).map(|i| (i % 250) as u8).collect();
        let b: Vec<u8> = a.iter().flat_map(|&x| [x, 255]).collect();
        let start = std::time::Instant::now();
        let p = diff_patch(&a, &b);
        assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
        assert_eq!(apply_patch(&a, &p).unwrap(), b);
    }

    #[test]
    fn roundtrip() {
        let a = b"hello world, this is a test of the patch".to_vec();
        let b = b"hello wurld, this is a tost of the patch!!".to_vec();
        for p in [make_patch(&a, &b), diff_patch(&a, &b)] {
            assert_eq!(apply_patch(&a, &p).unwrap(), b);
        }
    }
}
