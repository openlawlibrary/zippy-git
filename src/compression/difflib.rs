//! The steps from one byte string to another, as `SequenceMatcher` of Python's
//! difflib finds them (with `autojunk=False`). They decide the bytes of a
//! layout patch, which is a git blob: another choice gives a document another
//! parts tree.

use std::mem;

use crate::num::{to_u64, to_usize};

/// What happens to a piece of the old bytes to get the new ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tag {
    /// Old bytes make room for new ones.
    Replace,
    /// Old bytes go, and nothing comes in their place.
    Delete,
    /// New bytes come in between; no old ones go.
    Insert,
    /// The same bytes on both sides.
    Equal,
}

/// One step of the way from the old bytes to the new: `old[i1..i2]` becomes `new[j1..j2]`.
#[derive(Clone, Copy, Debug)]
pub struct Opcode {
    /// The kind of step.
    pub tag: Tag,
    /// Where the old piece starts.
    pub i1: usize,
    /// Where the old piece ends.
    pub i2: usize,
    /// Where the new piece starts.
    pub j1: usize,
    /// Where the new piece ends.
    pub j2: usize,
}

/// The search for the longest pieces that two byte strings share.
struct Matcher<'data> {
    /// The bytes to start from.
    old: &'data [u8],
    /// The bytes to arrive at.
    new: &'data [u8],
    /// For each byte value, the places in `new` that hold it, going up.
    b2j: Vec<Vec<usize>>,
    /// For each place in `new`, the length of the match that ends there and at
    /// the previous byte of `old`. Valid only where `stamp_prev` names that row.
    len_prev: Vec<usize>,
    /// The row in which each number of `len_prev` was written.
    stamp_prev: Vec<usize>,
    /// The same lengths for the byte of `old` being compared now.
    len_cur: Vec<usize>,
    /// The row in which each number of `len_cur` was written.
    stamp_cur: Vec<usize>,
    /// The number of the next row; never used twice, so old rows need no clearing.
    row: usize,
    /// Positions the matcher may still compare, over all its passes.
    work: u64,
}

impl<'data> Matcher<'data> {
    /// A matcher that has compared nothing yet and has no limit on its work.
    #[expect(clippy::indexing_slicing, reason = "The table has a list for each of the 256 byte values")]
    fn new(old: &'data [u8], new: &'data [u8]) -> Self {
        let mut b2j = vec![Vec::new(); 256];
        for (j, &byte) in new.iter().enumerate() {
            b2j[to_usize(byte)].push(j);
        }
        let n = new.len() + 1;
        Matcher {
            old,
            new,
            b2j,
            len_prev: vec![0; n],
            stamp_prev: vec![0; n],
            len_cur: vec![0; n],
            stamp_cur: vec![0; n],
            row: 0,
            work: u64::MAX,
        }
    }

    /// The longest match inside `old[alo..ahi]` and `new[blo..bhi]`, as (place in `old`,
    /// place in `new`, length); of equally long ones the first.
    #[expect(
        clippy::indexing_slicing,
        reason = "The ranges lie inside both texts; the rows are longer than `new`, whose places `b2j` lists"
    )]
    fn find_longest_match(&mut self, alo: usize, ahi: usize, blo: usize, bhi: usize) -> (usize, usize, usize) {
        let (mut old_at, mut new_at, mut longest) = (alo, blo, 0_usize);
        // j2len for the previous row: entries with stamp == prev_row are valid.
        self.row += 1;
        let mut prev_row = self.row; // nothing valid yet
        self.row += 1;
        for (i, &byte) in (alo..).zip(&self.old[alo..ahi]) {
            let cur_row = self.row;
            self.row += 1;
            self.work = self.work.saturating_sub(to_u64(self.b2j[to_usize(byte)].len()) + 1);
            if self.work == 0 {
                return (alo, blo, 0);
            }
            for &j in &self.b2j[to_usize(byte)] {
                if j < blo {
                    continue;
                }
                if j >= bhi {
                    break;
                }
                let prev = if j > 0 && self.stamp_prev[j - 1] == prev_row { self.len_prev[j - 1] } else { 0 };
                let length = prev + 1;
                self.len_cur[j] = length;
                self.stamp_cur[j] = cur_row;
                if length > longest {
                    old_at = i + 1 - length;
                    new_at = j + 1 - length;
                    longest = length;
                }
            }
            mem::swap(&mut self.len_prev, &mut self.len_cur);
            mem::swap(&mut self.stamp_prev, &mut self.stamp_cur);
            prev_row = cur_row;
        }
        (old_at, new_at, longest)
    }

    /// Every match, in order, as (place in `old`, place in `new`, length), with an empty one at the
    /// end of both. Nothing once the work is spent.
    fn matching_blocks(&mut self) -> Vec<(usize, usize, usize)> {
        let (la, lb) = (self.old.len(), self.new.len());
        let mut queue = vec![(0_usize, la, 0_usize, lb)];
        let mut blocks = Vec::new();
        while let Some((alo, ahi, blo, bhi)) = queue.pop() {
            let (i, j, length) = self.find_longest_match(alo, ahi, blo, bhi);
            if self.work == 0 {
                return Vec::new();
            }
            if length > 0 {
                blocks.push((i, j, length));
                if alo < i && blo < j {
                    queue.push((alo, i, blo, j));
                }
                if i + length < ahi && j + length < bhi {
                    queue.push((i + length, ahi, j + length, bhi));
                }
            }
        }
        blocks.sort_unstable();
        let (mut i1, mut j1, mut k1) = (0, 0, 0);
        let mut out = Vec::new();
        for (i2, j2, k2) in blocks {
            if i1 + k1 == i2 && j1 + k1 == j2 {
                k1 += k2;
            } else {
                if k1 > 0 {
                    out.push((i1, j1, k1));
                }
                (i1, j1, k1) = (i2, j2, k2);
            }
        }
        if k1 > 0 {
            out.push((i1, j1, k1));
        }
        out.push((la, lb, 0));
        out
    }
}

/// The opcodes that turn `old` into `new`, or None once the matcher has compared `work` positions: the
/// number of passes depends on the data, and one-byte matches make it cubic.
pub fn opcodes_within(old: &[u8], new: &[u8], work: u64) -> Option<Vec<Opcode>> {
    let mut matcher = Matcher::new(old, new);
    matcher.work = work;
    let (mut i, mut j) = (0, 0);
    let mut answer = Vec::new();
    let blocks = matcher.matching_blocks();
    if matcher.work == 0 {
        return None;
    }
    for (ai, bj, size) in blocks {
        let change = if i < ai && j < bj {
            Some(Tag::Replace)
        } else if i < ai {
            Some(Tag::Delete)
        } else if j < bj {
            Some(Tag::Insert)
        } else {
            None
        };
        if let Some(tag) = change {
            answer.push(Opcode { tag, i1: i, i2: ai, j1: j, j2: bj });
        }
        i = ai + size;
        j = bj + size;
        if size > 0 {
            answer.push(Opcode { tag: Tag::Equal, i1: ai, i2: i, j1: bj, j2: j });
        }
    }
    Some(answer)
}

#[cfg(test)]
mod tests;
