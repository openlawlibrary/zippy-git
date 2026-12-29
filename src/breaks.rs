//! Reproduce deflate streams whose block boundaries are not
//! zlib's (Z_BLOCK at recorded offsets), read empty blocks, and fit breaks.

use crate::profiles::{STREAM_CHUNK, Sink};
use crate::util::{Error, Result};
use crate::zlib::{BlockInflater, Deflater, Engine, Z_BLOCK, Z_FINISH, scan_boundaries};

/// Distinct interior block boundaries, in order of appearance.
pub fn block_ends(comp: &[u8], usize_: u64) -> Result<Vec<u64>> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for o in scan_boundaries(comp, usize_)? {
        if 0 < o && o < usize_ && seen.insert(o) {
            out.push(o);
        }
    }
    Ok(out)
}

/// (any empty block at all, offsets of the empty blocks inside the stream,
/// excluding the one at the very end), from one scan.
pub fn empty_blocks(comp: &[u8], usize_: u64) -> Result<(bool, Vec<u64>)> {
    let offs = scan_boundaries(comp, usize_)?;
    let mut dups: Vec<u64> = (1..offs.len()).filter(|&i| offs[i] == offs[i - 1]).map(|i| offs[i]).collect();
    dups.sort_unstable();
    dups.dedup();
    let any = !dups.is_empty();
    Ok((any, dups.into_iter().filter(|&o| o != usize_).collect()))
}

/// Raw deflate with a block forced to end at each offset in `breaks`.
pub fn stream_with_breaks(
    data: &[u8],
    brks: &[u64],
    level: i32,
    memlevel: i32,
    strategy: i32,
    sink: Sink,
) -> Result<bool> {
    let mut co = Deflater::new(Engine::Zlib, level, 15, memlevel, strategy)?;
    let mut buf = Vec::with_capacity(STREAM_CHUNK);
    let n = data.len() as u64;
    let mut prev = 0u64;
    for off in brks.iter().copied().chain(std::iter::once(n)) {
        if off < prev || off > n {
            return Err(Error(format!("block break {off} out of order or past end of data")));
        }
        for piece in data[prev as usize..off as usize].chunks(STREAM_CHUNK) {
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

fn differs(target: &[u8], at: usize, c: &[u8]) -> bool {
    let end = (at + c.len()).min(target.len());
    target[at.min(end)..end] != *c
}

/// The minimal set of forced breaks that reproduces `target`, or None when
/// this profile cannot produce it (fit_breaks). Each round confirms one
/// break or rejects the profile.
pub fn fit_breaks(
    data: &[u8],
    target: &[u8],
    usize_: u64,
    level: i32,
    memlevel: i32,
    strategy: i32,
) -> Result<Option<Vec<u64>>> {
    fit_within(data, target, usize_, (level, memlevel, strategy), crate::util::fit_budget(data.len()))
}

/// `work`: the bytes all rounds together may compress. A round can compress
/// megabytes before zlib writes a byte to compare.
fn fit_within(
    data: &[u8],
    target: &[u8],
    usize_: u64,
    (level, memlevel, strategy): (i32, i32, i32),
    mut work: u64,
) -> Result<Option<Vec<u64>>> {
    let want = match block_ends(target, usize_) {
        Ok(w) => w,
        Err(_) => return Ok(None),
    };
    // one round per block end: a stream cut into very many blocks is left to the later tiers
    if want.len() > crate::util::MAX_FIT_POINTS {
        return Ok(None);
    }
    let n = data.len();
    let mut brks: Vec<u64> = Vec::new();
    let mut snap = Deflater::new(Engine::Zlib, level, 15, memlevel, strategy)?;
    let mut snap_in = 0usize;
    let mut snap_len = 0usize;
    let mut parked = BlockInflater::new(usize_ as usize)?;
    // each round takes at least one block end off the list, and none is left at the end
    loop {
        let mut co = snap.try_clone()?;
        let mut new: Vec<u8> = Vec::new();
        let mut pos = snap_in;
        let mut finished = false;
        let mut diverged = false;
        while pos < n && !diverged {
            let before = new.len();
            if work < STREAM_CHUNK as u64 {
                return Ok(None);
            }
            work -= STREAM_CHUNK as u64;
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
                return Ok(Some(brks));
            }
        }
        let w: Vec<u64> = want.iter().copied().filter(|&w| w > snap_in as u64).collect();
        let mut probe = parked.copy()?;
        let mut seen = std::collections::BTreeSet::new();
        let mut fed = 0usize;
        let mut h: Vec<u64>;
        let mut k;
        loop {
            seen.extend(probe.feed(&new[fed..])?.into_iter().filter(|&o| (snap_in as u64) < o && o < usize_));
            fed = new.len();
            h = seen.iter().copied().collect();
            k = 0;
            while k < w.len() && k < h.len() && w[k] == h[k] {
                k += 1;
            }
            if k < h.len() || finished {
                break;
            }
            if pos < n {
                if work < STREAM_CHUNK as u64 {
                    return Ok(None);
                }
                work -= STREAM_CHUNK as u64;
                co.compress(&data[pos..(pos + STREAM_CHUNK).min(n)], &mut new)?;
                pos = (pos + STREAM_CHUNK).min(n);
            } else {
                co.flush(Z_FINISH, &mut new)?;
                finished = true;
            }
        }
        drop(probe);
        if k >= w.len() {
            return Ok(None); // zlib ends a block the original does not
        }
        if k < h.len() && h[k] < w[k] {
            return Ok(None); // zlib ends a block sooner than the original
        }
        let nxt = w[k] as usize;
        let mut co = snap.try_clone()?;
        let mut piece = Vec::new();
        for i in (snap_in..nxt).step_by(STREAM_CHUNK) {
            co.compress(&data[i..(i + STREAM_CHUNK).min(nxt)], &mut piece)?;
        }
        co.flush(Z_BLOCK, &mut piece)?;
        if differs(target, snap_len, &piece) {
            return Ok(None);
        }
        brks.push(nxt as u64);
        parked.feed(&piece)?;
        snap = co;
        snap_in = nxt;
        snap_len += piece.len();
    }
}

#[cfg(test)]
mod tests;
