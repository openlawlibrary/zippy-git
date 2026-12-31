//! Reproduce deflate streams whose block boundaries are not
//! zlib's (`Z_BLOCK` at recorded offsets), read empty blocks, and fit breaks.

use std::collections::{BTreeSet, HashSet};
use std::iter;

use crate::compression::profiles::{STREAM_CHUNK, Sink};
use crate::compression::zlib::{BlockInflater, Deflater, Engine, Z_BLOCK, Z_FINISH, scan_boundaries};
use crate::limits;
use crate::num::{to_u64, to_usize};
use crate::util::{Error, Result};

/// Where a compressor was interrupted, as offsets in the plain bytes. The
/// lists are never empty: without an offset it is `None`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Breaks {
    /// Nowhere: the part was compressed in one go.
    #[default]
    None,
    /// A full flush at each offset, as Word makes them.
    FullFlushes(Vec<u64>),
    /// A block was cut early at each offset.
    BlockEnds(Vec<u64>),
}

impl Breaks {
    /// Full flushes at `offsets`, if there are any.
    pub fn full_flushes(offsets: Vec<u64>) -> Self {
        if offsets.is_empty() { Breaks::None } else { Breaks::FullFlushes(offsets) }
    }

    /// Blocks cut early at `offsets`, if there are any.
    pub fn block_ends(offsets: Vec<u64>) -> Self {
        if offsets.is_empty() { Breaks::None } else { Breaks::BlockEnds(offsets) }
    }
}

/// Distinct interior block boundaries, in order of appearance.
pub fn block_ends(comp: &[u8], unpacked: u64) -> Result<Vec<u64>> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for offset in scan_boundaries(comp, unpacked)? {
        if 0 < offset && offset < unpacked && seen.insert(offset) {
            out.push(offset);
        }
    }
    Ok(out)
}

/// (any empty block at all, offsets of the empty blocks inside the stream,
/// excluding the one at the very end), from one scan.
pub fn empty_blocks(comp: &[u8], unpacked: u64) -> Result<(bool, Vec<u64>)> {
    let offs = scan_boundaries(comp, unpacked)?;
    let mut dups: Vec<u64> = offs
        .iter()
        .zip(offs.iter().skip(1))
        .filter(|(before, offset)| before == offset)
        .map(|(_, &offset)| offset)
        .collect();
    dups.sort_unstable();
    dups.dedup();
    let any = !dups.is_empty();
    Ok((any, dups.into_iter().filter(|&offset| offset != unpacked).collect()))
}

/// Raw deflate with a block forced to end at each offset in `breaks`.
#[expect(clippy::indexing_slicing, reason = "Each offset is checked against the one before it and the data's end")]
pub fn stream_with_breaks(
    data: &[u8],
    breaks: &[u64],
    level: i32,
    memlevel: i32,
    strategy: i32,
    sink: Sink,
) -> Result<bool> {
    let mut co = Deflater::new(Engine::Zlib, level, 15, memlevel, strategy)?;
    let mut buf = Vec::with_capacity(STREAM_CHUNK);
    let n = to_u64(data.len());
    let mut prev = 0_u64;
    for off in breaks.iter().copied().chain(iter::once(n)) {
        if off < prev || off > n {
            return Err(Error(format!("block break {off} out of order or past end of data")));
        }
        for piece in data[to_usize(prev)..to_usize(off)].chunks(STREAM_CHUNK) {
            buf.clear();
            co.compress(piece, &mut buf)?;
            if !buf.is_empty() && !sink(&buf) {
                return Ok(false);
            }
        }
        if off < n {
            buf.clear();
            co.flush(Z_BLOCK, &mut buf)?;
            if !buf.is_empty() && !sink(&buf) {
                return Ok(false);
            }
        }
        prev = off;
    }
    buf.clear();
    co.flush(Z_FINISH, &mut buf)?;
    Ok(buf.is_empty() || sink(&buf))
}

/// Whether `bytes` are not what `target` holds from `at` on; also when `target` ends before them.
#[expect(clippy::indexing_slicing, reason = "Both ends are limited to the length of `target`")]
fn differs(target: &[u8], at: usize, bytes: &[u8]) -> bool {
    let end = (at + bytes.len()).min(target.len());
    target[at.min(end)..end] != *bytes
}

/// The minimal set of forced breaks that reproduces `target`, or None when
/// this profile cannot produce it. Each round confirms one
/// break or rejects the profile.
pub fn fit_breaks(
    data: &[u8],
    target: &[u8],
    unpacked: u64,
    level: i32,
    memlevel: i32,
    strategy: i32,
) -> Result<Option<Vec<u64>>> {
    fit_within(data, target, unpacked, (level, memlevel, strategy), limits::fit_budget(data.len()))
}

/// `work`: the bytes all rounds together may compress. A round can compress
/// megabytes before zlib writes a byte to compare.
#[expect(
    clippy::indexing_slicing,
    reason = "Positions in `data` are limited to its length; the others are earlier lengths of buffers that only grow, \
              and `target` is as long as the output so far plus `new` where it is cut"
)]
fn fit_within(
    data: &[u8],
    target: &[u8],
    unpacked: u64,
    (level, memlevel, strategy): (i32, i32, i32),
    mut work: u64,
) -> Result<Option<Vec<u64>>> {
    let Ok(want) = block_ends(target, unpacked) else { return Ok(None) };
    // one round per block end: a stream cut into very many blocks is left to the later tiers
    if want.len() > limits::MAX_FIT_POINTS {
        return Ok(None);
    }
    let n = data.len();
    let mut breaks: Vec<u64> = Vec::new();
    let mut snap = Deflater::new(Engine::Zlib, level, 15, memlevel, strategy)?;
    let mut snap_in = 0_usize;
    let mut snap_len = 0_usize;
    let mut parked = BlockInflater::new(to_usize(unpacked))?;
    // each round takes at least one block end off the list, and none is left at the end
    loop {
        let mut co = snap.try_clone()?;
        let mut new: Vec<u8> = Vec::new();
        let mut pos = snap_in;
        let mut finished = false;
        let mut diverged = false;
        while pos < n && !diverged {
            let before = new.len();
            if work < to_u64(STREAM_CHUNK) {
                return Ok(None);
            }
            work -= to_u64(STREAM_CHUNK);
            co.compress(&data[pos..(pos + STREAM_CHUNK).min(n)], &mut new)?;
            pos = (pos + STREAM_CHUNK).min(n);
            if new.len() > before {
                diverged = differs(target, snap_len + before, &new[before..]);
            }
        }
        if !diverged {
            co.flush(Z_FINISH, &mut new)?;
            finished = true;
            if snap_len + new.len() == target.len() && target[snap_len..] == new[..] {
                return Ok(Some(breaks));
            }
        }
        let ahead: Vec<u64> = want.iter().copied().filter(|&offset| offset > to_u64(snap_in)).collect();
        let mut probe = parked.copy()?;
        let mut seen = BTreeSet::new();
        let mut fed = 0_usize;
        let mut reached: Vec<u64>;
        let mut matching;
        loop {
            seen.extend(
                probe.feed(&new[fed..])?.into_iter().filter(|&offset| to_u64(snap_in) < offset && offset < unpacked),
            );
            fed = new.len();
            reached = seen.iter().copied().collect();
            matching = ahead.iter().zip(&reached).take_while(|(theirs, ours)| theirs == ours).count();
            if matching < reached.len() || finished {
                break;
            }
            if pos < n {
                if work < to_u64(STREAM_CHUNK) {
                    return Ok(None);
                }
                work -= to_u64(STREAM_CHUNK);
                co.compress(&data[pos..(pos + STREAM_CHUNK).min(n)], &mut new)?;
                pos = (pos + STREAM_CHUNK).min(n);
            } else {
                co.flush(Z_FINISH, &mut new)?;
                finished = true;
            }
        }
        drop(probe);
        let Some(&theirs) = ahead.get(matching) else {
            return Ok(None); // zlib ends a block the original does not
        };
        if reached.get(matching).is_some_and(|&ours| ours < theirs) {
            return Ok(None); // zlib ends a block sooner than the original
        }
        let nxt = to_usize(theirs);
        let mut forced = snap.try_clone()?;
        let mut piece = Vec::new();
        for i in (snap_in..nxt).step_by(STREAM_CHUNK) {
            forced.compress(&data[i..(i + STREAM_CHUNK).min(nxt)], &mut piece)?;
        }
        forced.flush(Z_BLOCK, &mut piece)?;
        if differs(target, snap_len, &piece) {
            return Ok(None);
        }
        breaks.push(to_u64(nxt));
        parked.feed(&piece)?;
        snap = forced;
        snap_in = nxt;
        snap_len += piece.len();
    }
}

#[cfg(test)]
mod tests;
