//! Python's difflib.SequenceMatcher(None, a, b, autojunk=False).get_opcodes()
//! over bytes, ported exactly: the layout patch is a git blob, so it must be
//! the same bytes on every machine.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tag {
    Replace,
    Delete,
    Insert,
    Equal,
}

#[derive(Clone, Copy, Debug)]
pub struct Opcode {
    pub tag: Tag,
    pub i1: usize,
    pub i2: usize,
    pub j1: usize,
    pub j2: usize,
}

struct Matcher<'a> {
    a: &'a [u8],
    b: &'a [u8],
    b2j: Vec<Vec<usize>>,
    // j2len rows: value valid only when stamp matches the row.
    len_prev: Vec<usize>,
    stamp_prev: Vec<usize>,
    len_cur: Vec<usize>,
    stamp_cur: Vec<usize>,
    row: usize,
    /// Positions the matcher may still compare, over all its passes.
    work: u64,
}

impl<'a> Matcher<'a> {
    fn new(a: &'a [u8], b: &'a [u8]) -> Self {
        let mut b2j = vec![Vec::new(); 256];
        for (j, &e) in b.iter().enumerate() {
            b2j[e as usize].push(j);
        }
        let n = b.len() + 1;
        Matcher {
            a,
            b,
            b2j,
            len_prev: vec![0; n],
            stamp_prev: vec![0; n],
            len_cur: vec![0; n],
            stamp_cur: vec![0; n],
            row: 0,
            work: u64::MAX,
        }
    }

    fn find_longest_match(&mut self, alo: usize, ahi: usize, blo: usize, bhi: usize) -> (usize, usize, usize) {
        let (a, b) = (self.a, self.b);
        let (mut besti, mut bestj, mut bestsize) = (alo, blo, 0usize);
        // j2len for the previous row: entries with stamp == prev_row are valid.
        self.row += 1;
        let mut prev_row = self.row; // nothing valid yet
        self.row += 1;
        for i in alo..ahi {
            let cur_row = self.row;
            self.row += 1;
            self.work = self.work.saturating_sub(self.b2j[a[i] as usize].len() as u64 + 1);
            if self.work == 0 {
                return (alo, blo, 0);
            }
            for &j in &self.b2j[a[i] as usize] {
                if j < blo {
                    continue;
                }
                if j >= bhi {
                    break;
                }
                let prev = if j > 0 && self.stamp_prev[j - 1] == prev_row { self.len_prev[j - 1] } else { 0 };
                let k = prev + 1;
                self.len_cur[j] = k;
                self.stamp_cur[j] = cur_row;
                if k > bestsize {
                    besti = i + 1 - k;
                    bestj = j + 1 - k;
                    bestsize = k;
                }
            }
            std::mem::swap(&mut self.len_prev, &mut self.len_cur);
            std::mem::swap(&mut self.stamp_prev, &mut self.stamp_cur);
            prev_row = cur_row;
        }
        // No junk: only the non-junk extensions can apply.
        while besti > alo && bestj > blo && a[besti - 1] == b[bestj - 1] {
            besti -= 1;
            bestj -= 1;
            bestsize += 1;
        }
        while besti + bestsize < ahi && bestj + bestsize < bhi && a[besti + bestsize] == b[bestj + bestsize] {
            bestsize += 1;
        }
        (besti, bestj, bestsize)
    }

    fn matching_blocks(&mut self) -> Vec<(usize, usize, usize)> {
        let (la, lb) = (self.a.len(), self.b.len());
        let mut queue = vec![(0usize, la, 0usize, lb)];
        let mut blocks = Vec::new();
        while let Some((alo, ahi, blo, bhi)) = queue.pop() {
            let (i, j, k) = self.find_longest_match(alo, ahi, blo, bhi);
            if self.work == 0 {
                return Vec::new();
            }
            if k > 0 {
                blocks.push((i, j, k));
                if alo < i && blo < j {
                    queue.push((alo, i, blo, j));
                }
                if i + k < ahi && j + k < bhi {
                    queue.push((i + k, ahi, j + k, bhi));
                }
            }
        }
        blocks.sort();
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

#[cfg(test)]
pub fn opcodes(a: &[u8], b: &[u8]) -> Vec<Opcode> {
    opcodes_within(a, b, u64::MAX).unwrap()
}

/// `opcodes`, or None once the matcher has compared `work` positions: the
/// number of passes depends on the data, and one-byte matches make it cubic.
pub fn opcodes_within(a: &[u8], b: &[u8], work: u64) -> Option<Vec<Opcode>> {
    let mut m = Matcher::new(a, b);
    m.work = work;
    let (mut i, mut j) = (0, 0);
    let mut answer = Vec::new();
    let blocks = m.matching_blocks();
    if m.work == 0 {
        return None;
    }
    for (ai, bj, size) in blocks {
        let tag = if i < ai && j < bj {
            Some(Tag::Replace)
        } else if i < ai {
            Some(Tag::Delete)
        } else if j < bj {
            Some(Tag::Insert)
        } else {
            None
        };
        if let Some(tag) = tag {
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
