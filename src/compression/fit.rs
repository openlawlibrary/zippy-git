//! Finding the flushes a compressor made: with its settings given, the block
//! ends of the original say where it was interrupted, and compressing says by
//! which flush.
//!
//! The order in which flushes are tried is part of what a pointer means:
//! changing it gives the same part another pointer.

use std::collections::{BTreeMap, BTreeSet};

use crate::compression::blocks::BlockEnds;
use crate::compression::settings::{Event, FlushMode, Model, Settings};
use crate::compression::stream::STREAM_CHUNK;
use crate::compression::zlib::{BlockInflater, Deflater};
use crate::limits;
use crate::num::{to_u64, to_usize};
use crate::util::{Result, common_prefix};

/// Most flushes tried between the last data and the end of the stream.
const MAX_TAIL: usize = 3;
/// Flush points a choice of flushes is followed past, to see which choice goes on best.
const LOOKAHEAD_POINTS: usize = 2;
/// Flushes that leave an empty block behind (all but `Block`).
const EMPTY_MODES: &[FlushMode] = &[FlushMode::Sync, FlushMode::Full, FlushMode::Partial];
/// The flushes tried before the end of the stream.
const TAIL_MODES: &[FlushMode] = &[FlushMode::Sync, FlushMode::Partial, FlushMode::Full, FlushMode::Block];

/// What a stream says about its flushes, and which of them a fit may use.
struct Points {
    /// Offsets inside the part where a block ends, going up.
    ends: Vec<u64>,
    /// How many empty blocks there are at an offset: what flushes leave behind.
    empty: BTreeMap<u64, usize>,
    /// The flushes to try after all the data, in this order.
    tails: Vec<Vec<FlushMode>>,
}

impl Points {
    /// For any flush.
    fn of_flushes(blocks: &BlockEnds) -> Points {
        Points { ends: blocks.inside(), empty: blocks.empty_inside(), tails: tails(blocks.empty_at_end()) }
    }

    /// For blocks that were only cut early: a stream with an empty block is not
    /// followed past it.
    fn of_breaks(blocks: &BlockEnds) -> Points {
        let mut ends = blocks.inside();
        ends.retain(|&at| at > 0);
        Points { ends, empty: BTreeMap::new(), tails: vec![Vec::new()] }
    }
}

/// The flushes that make a compressor with these settings reproduce `target`, or None.
pub fn fit(data: &[u8], target: &[u8], settings: &Settings) -> Result<Option<Model>> {
    let Ok(blocks) = BlockEnds::scan(target, to_u64(data.len())) else { return Ok(None) };
    fit_within(data, target, settings, Points::of_flushes(&blocks), limits::fit_budget(data.len()))
}

/// The places where a block has to be cut early to reproduce `target`, as few
/// as possible, or None.
pub fn fit_breaks(data: &[u8], target: &[u8], settings: &Settings) -> Result<Option<Vec<u64>>> {
    let Ok(blocks) = BlockEnds::scan(target, to_u64(data.len())) else { return Ok(None) };
    let found = fit_within(data, target, settings, Points::of_breaks(&blocks), limits::fit_budget(data.len()))?;
    Ok(found.map(|model| model.events.iter().map(|event| event.at).collect()))
}

/// `work`: the bytes all rounds and lookaheads together may compress. A round
/// can compress megabytes before zlib writes a byte to compare.
fn fit_within(data: &[u8], target: &[u8], settings: &Settings, points: Points, work: u64) -> Result<Option<Model>> {
    // one round per flush point, each with a lookahead: bounded work, or the later tiers
    if points.ends.len() + points.empty.len() > limits::MAX_FIT_POINTS {
        return Ok(None);
    }
    let mut fit = Fit {
        data,
        target,
        settings: *settings,
        points,
        work,
        events: Vec::new(),
        snap: Deflater::new(settings)?,
        snap_in: 0,
        snap_len: 0,
        parked: BlockInflater::new(data.len())?,
    };
    // each round takes at least one flush point off the list, and none is left at the end
    loop {
        let Some(mut ahead) = fit.run_on()? else {
            return Ok(None);
        };
        if !ahead.diverged {
            if let Some(model) = fit.ending(&ahead)? {
                return Ok(Some(model));
            }
            ahead.finish()?;
        }
        let Some(point) = fit.next_point(ahead)? else {
            return Ok(None);
        };
        if !fit.flush_at(point)? {
            return Ok(None);
        }
    }
}

/// Every sequence of `length` flushes from `choice`, in the order of `choice`.
fn sequences(choice: &[FlushMode], length: usize) -> Vec<Vec<FlushMode>> {
    let mut out = vec![Vec::new()];
    for _ in 0..length {
        out = out
            .iter()
            .flat_map(|start: &Vec<FlushMode>| choice.iter().map(|&mode| [start.as_slice(), &[mode]].concat()))
            .collect();
    }
    out
}

/// Flush sequences to try before the end of the stream, shortest first.
fn tails(n_empty: usize) -> Vec<Vec<FlushMode>> {
    (0..=MAX_TAIL.min(n_empty + 1)).flat_map(|length| sequences(TAIL_MODES, length)).collect()
}

/// Whether `bytes` is not what `target` has from `at` on.
#[expect(clippy::indexing_slicing, reason = "Both ends are cut to the target's length")]
fn differs(target: &[u8], at: usize, bytes: &[u8]) -> bool {
    let end = (at + bytes.len()).min(target.len());
    target[at.min(end)..end] != *bytes
}

/// Takes `bytes` off what a fit may still compress; false when that is not enough.
fn spend(work: &mut u64, bytes: usize) -> bool {
    let Some(left) = work.checked_sub(to_u64(bytes)) else {
        return false;
    };
    *work = left;
    true
}

/// Compresses `data` in pieces, appending to `out`.
fn feed(deflater: &mut Deflater, data: &[u8], out: &mut Vec<u8>) -> Result<()> {
    data.chunks(STREAM_CHUNK).try_for_each(|piece| deflater.compress(piece, out))
}

/// Makes the flushes `modes`, appending to `out`.
fn flushes(deflater: &mut Deflater, modes: &[FlushMode], out: &mut Vec<u8>) -> Result<()> {
    modes.iter().try_for_each(|&mode| deflater.flush(mode, out))
}

/// A fit under way: the events found so far, and the compressor as it stands
/// after the last of them. Up to there its output is the target's.
struct Fit<'data> {
    /// The plain part.
    data: &'data [u8],
    /// The stream to reproduce.
    target: &'data [u8],
    /// The compressor's settings; a fit only looks for the flushes.
    settings: Settings,
    /// What the target says about the flushes.
    points: Points,
    /// Bytes that may still be compressed.
    work: u64,
    /// The flushes found so far.
    events: Vec<Event>,
    /// The compressor after the last of these flushes.
    snap: Deflater,
    /// Bytes of `data` that `snap` has read.
    snap_in: usize,
    /// Bytes of `target` that `snap` has written.
    snap_len: usize,
    /// An inflater that has read those bytes.
    parked: BlockInflater,
}

/// A copy of the fit's compressor that runs on without another flush.
struct Ahead {
    /// The compressor.
    deflater: Deflater,
    /// What it wrote after the last flush found.
    out: Vec<u8>,
    /// Bytes of the data it has read.
    pos: usize,
    /// Its output is no longer the target's.
    diverged: bool,
    /// The stream is ended; nothing more comes.
    finished: bool,
}

impl Ahead {
    /// Ends the stream.
    fn finish(&mut self) -> Result<()> {
        self.finished = true;
        self.deflater.finish(&mut self.out)
    }
}

impl Fit<'_> {
    /// Hands `ahead` the next piece of the data; false when the budget is spent.
    #[expect(clippy::indexing_slicing, reason = "Both ends are inside the data")]
    fn step(&mut self, ahead: &mut Ahead) -> Result<bool> {
        // every byte the rounds compress is charged, the last piece as a full one
        if !spend(&mut self.work, STREAM_CHUNK) {
            return Ok(false);
        }
        let end = (ahead.pos + STREAM_CHUNK).min(self.data.len());
        ahead.deflater.compress(&self.data[ahead.pos..end], &mut ahead.out)?;
        ahead.pos = end;
        Ok(true)
    }

    /// Compresses on from the last flush, to the first difference or the end
    /// of the data. None when the budget is spent.
    #[expect(clippy::indexing_slicing, reason = "The output only grows, so its earlier length is inside")]
    fn run_on(&mut self) -> Result<Option<Ahead>> {
        let mut ahead = Ahead {
            deflater: self.snap.try_clone()?,
            out: Vec::new(),
            pos: self.snap_in,
            diverged: false,
            finished: false,
        };
        while ahead.pos < self.data.len() && !ahead.diverged {
            let before = ahead.out.len();
            if !self.step(&mut ahead)? {
                return Ok(None);
            }
            if ahead.out.len() > before {
                ahead.diverged = differs(self.target, self.snap_len + before, &ahead.out[before..]);
            }
        }
        Ok(Some(ahead))
    }

    /// The finished model, when no flush inside the part is missing: then one
    /// of the tails before the end gives the rest of the target.
    fn ending(&self, ahead: &Ahead) -> Result<Option<Model>> {
        // `run_on` compared all that is written so far
        let at = self.snap_len + ahead.out.len();
        for tail in &self.points.tails {
            let mut deflater = ahead.deflater.try_clone()?;
            let mut bytes = Vec::new();
            flushes(&mut deflater, tail, &mut bytes)?;
            deflater.finish(&mut bytes)?;
            if at + bytes.len() == self.target.len() && !differs(self.target, at, &bytes) {
                let mut events = self.events.clone();
                if !tail.is_empty() {
                    events.push(Event { at: to_u64(self.data.len()), modes: tail.clone() });
                }
                return Ok(Some(Model { settings: self.settings, events }));
            }
        }
        Ok(None)
    }

    /// Where the next flush must be: the first block end of the target that
    /// the compressor does not make by itself, or that has empty blocks. None
    /// when there is no such place, when the compressor ends a block that the
    /// target does not, or when the budget is spent.
    #[expect(clippy::indexing_slicing, reason = "The output only grows, so its earlier length is inside")]
    fn next_point(&mut self, mut ahead: Ahead) -> Result<Option<u64>> {
        let start = to_u64(self.snap_in);
        let inside = start + 1..to_u64(self.data.len());
        let wanted: Vec<u64> = self
            .points
            .ends
            .iter()
            .copied()
            .filter(|&at| at > start || (at == 0 && self.events.is_empty() && start == 0))
            .collect();
        let mut probe = self.parked.copy()?;
        // block ends of the compressor's own output
        let mut reached = BTreeSet::new();
        let mut fed = 0_usize;
        loop {
            reached.extend(probe.feed(&ahead.out[fed..])?.into_iter().filter(|at| inside.contains(at)));
            fed = ahead.out.len();
            let matching = wanted
                .iter()
                .zip(&reached)
                .take_while(|&(at, own)| at == own && !self.points.empty.contains_key(at))
                .count();
            if matching < reached.len() || ahead.finished {
                let own = reached.iter().nth(matching);
                return Ok(wanted.get(matching).copied().filter(|at| own.is_none_or(|end| end >= at)));
            }
            if ahead.pos < self.data.len() {
                if !self.step(&mut ahead)? {
                    return Ok(None);
                }
            } else {
                ahead.finish()?;
            }
        }
    }

    /// The flushes that can leave the blocks the target has at `point`, those
    /// of the last event first: a producer mostly does the same every time.
    fn options(&self, point: u64) -> Vec<Vec<FlushMode>> {
        let mut options: Vec<Vec<FlushMode>> = match self.points.empty.get(&point) {
            Some(&count) if count <= 3 => sequences(EMPTY_MODES, count),
            Some(_) => Vec::new(),
            None => vec![vec![FlushMode::Block]],
        };
        if let Some(last) = self.events.last()
            && let Some(i) = options.iter().position(|option| *option == last.modes)
        {
            let option = options.remove(i);
            options.insert(0, option);
        }
        options
    }

    /// Adds the flushes at `point` after which the target is followed
    /// furthest, of equally good ones the first. False when none fits or the
    /// budget is spent.
    #[expect(clippy::indexing_slicing, reason = "`next_point` returns places after `snap_in`, inside the data")]
    fn flush_at(&mut self, point: u64) -> Result<bool> {
        let at = to_usize(point);
        let options = self.options(point);
        let single = options.len() == 1;
        let mut best: Option<(usize, Vec<FlushMode>, Deflater, Vec<u8>)> = None;
        for modes in options {
            let mut deflater = self.snap.try_clone()?;
            let mut piece = Vec::new();
            // A choice of one is not charged: these pieces of the data do not
            // overlap, so all of them together are the part once.
            if !single && !spend(&mut self.work, at - self.snap_in) {
                return Ok(false);
            }
            feed(&mut deflater, &self.data[self.snap_in..at], &mut piece)?;
            flushes(&mut deflater, &modes, &mut piece)?;
            let after = self.snap_len + piece.len();
            if differs(self.target, self.snap_len, &piece) || after > self.target.len() {
                continue;
            }
            if single {
                best = Some((0, modes, deflater, piece));
                break;
            }
            let Some(reach) =
                lookahead(&deflater, self.data, at, self.target, after, &self.points.empty, &mut self.work)?
            else {
                return Ok(false);
            };
            if best.as_ref().is_none_or(|current| reach > current.0) {
                best = Some((reach, modes, deflater, piece));
            }
        }
        let Some((_, modes, deflater, piece)) = best else {
            return Ok(false);
        };
        self.events.push(Event { at: point, modes });
        self.parked.feed(&piece)?;
        self.snap = deflater;
        self.snap_in = at;
        self.snap_len += piece.len();
        Ok(true)
    }
}

/// Bytes of target[at..] matched by continuing `deflater` over the next
/// `LOOKAHEAD_POINTS` flush points of the original.
/// None when the fit's budget of compressed bytes is spent.
#[expect(
    clippy::indexing_slicing,
    reason = "The start is cut to the target's length; the offsets go up and are inside the data"
)]
fn lookahead(
    deflater: &Deflater,
    data: &[u8],
    start: usize,
    target: &[u8],
    at: usize,
    empties: &BTreeMap<u64, usize>,
    work: &mut u64,
) -> Result<Option<usize>> {
    let matched = |out: &[u8]| common_prefix(out, &target[at.min(target.len())..]);
    let mut look = deflater.try_clone()?;
    let mut out = Vec::new();
    let mut pos = start;
    let points: Vec<usize> = empties
        .keys()
        .map(|&offset| to_usize(offset))
        .filter(|&offset| offset > start)
        .take(LOOKAHEAD_POINTS)
        .collect();
    let mut broke = false;
    for offset in points {
        if !spend(work, offset - pos) {
            return Ok(None);
        }
        feed(&mut look, &data[pos..offset], &mut out)?;
        look.flush(FlushMode::Sync, &mut out)?;
        pos = offset;
        if differs(target, at, &out) {
            broke = true;
            break;
        }
    }
    if !broke && (pos < data.len() || out.is_empty()) {
        // to the end of the data, but no further than the first byte that
        // differs: the answer is the length of the common prefix either way
        while pos < data.len() && !broke {
            let offset = (pos + STREAM_CHUNK).min(data.len());
            if !spend(work, offset - pos) {
                return Ok(None);
            }
            feed(&mut look, &data[pos..offset], &mut out)?;
            pos = offset;
            broke = differs(target, at, &out);
        }
        if !broke {
            // the original may have flushed here too: its last data block is not marked as final then
            let mut flushed = out.clone();
            look.try_clone()?.flush(FlushMode::Sync, &mut flushed)?;
            look.finish(&mut out)?;
            return Ok(Some(matched(&out).max(matched(&flushed))));
        }
    }
    Ok(Some(matched(&out)))
}

#[cfg(test)]
mod tests;
