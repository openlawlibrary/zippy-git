//! Work out how a deflate stream was compressed, from the stream
//! itself. A Model (engine, level, memLevel, windowBits, strategy, events)
//! rebuilds the stream from the plain part alone.
//!
//! Determinism: the search order, tie-breaks and the `CPython` / `zlib_ng`
//! buffer behaviour are part of what a pointer means: changing any of them
//! gives the same part another pointer.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{self, AtomicUsize};
use std::time::{Duration, Instant};

use crate::compression::patch::make_patch;
use crate::compression::profiles::{self, Flush};
use crate::compression::zlib::{
    BlockInflater, Deflater, Engine, Z_BLOCK, Z_FINISH, Z_FULL_FLUSH, Z_PARTIAL_FLUSH, Z_SYNC_FLUSH, scan_boundaries,
};
use crate::limits;
use crate::log::{self, Level};
use crate::num::{to_i64, to_u64, to_usize};
use crate::threads;
use crate::util::{self, Error, Result, common_prefix};

/// Input piece size when compressing: the same as for profiles.
pub const STREAM_CHUNK: usize = profiles::STREAM_CHUNK;
/// Input piece size while scoring (a wrong candidate stops sooner).
pub const SCORE_CHUNK: usize = 4096;

/// The engines, in the order in which the search tries them.
pub const CANONICAL_ENGINES: [Engine; 2] = [Engine::Zlib, Engine::Ng];
/// Compression levels in search order: the default one first, then the usual others.
pub const CANONICAL_LEVELS: [i32; 10] = [6, 1, 9, 5, 4, 3, 2, 7, 8, 0];
/// zlib's memLevel in search order; it decides after how many symbols a block ends.
pub const CANONICAL_MEMLEVELS: [i32; 9] = [8, 9, 7, 6, 5, 4, 3, 2, 1];
/// Window sizes in search order, as powers of two.
pub const CANONICAL_WBITS: [i32; 7] = [15, 14, 13, 12, 11, 10, 9];
/// zlib's strategy numbers in search order: default, filtered, fixed codes, Huffman only, run lengths.
pub const CANONICAL_STRATEGIES: [i32; 5] = [0, 1, 4, 2, 3];

/// How many of the best candidates are fitted with flushes after the search.
const FIT_CANDIDATES: usize = 6;
/// Most flushes tried between the last data and the end of the stream.
const MAX_TAIL: usize = 3;
/// Flush points a choice of flushes is followed past, to see which choice goes on best.
const LOOKAHEAD_POINTS: usize = 2;
/// How many of the closest models are tried for the smallest residual.
pub const RESIDUAL_CANDIDATES: usize = 8;
/// How many of the best settings are tried again with smaller windows.
const COARSE_KEEP: usize = 4;
/// Fewer matching bytes than this from the best candidate: a closer search is not worth it.
const GIVE_UP: i64 = 32;
/// Flushes that leave an empty block behind (all but `Z_BLOCK`).
const EMPTY_MODES: &[u8] = b"SFP";

/// zlib's number for a flush, from its letter in the pointer.
fn mode(byte: u8) -> i32 {
    match byte {
        b'B' => Z_BLOCK,
        b'P' => Z_PARTIAL_FLUSH,
        b'S' => Z_SYNC_FLUSH,
        _ => Z_FULL_FLUSH, // F: parse_events takes no other
    }
}

/// The engine as a pointer names it.
pub fn engine_name(engine: Engine) -> &'static str {
    match engine {
        Engine::Zlib => "zlib",
        Engine::Ng => "ng",
    }
}

/// What a compressor is started with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Params {
    /// zlib or zlib-ng.
    pub engine: Engine,
    /// Compression level, 0 to 9.
    pub level: i32,
    /// zlib's memLevel, 1 to 9.
    pub memlevel: i32,
    /// The window size as a power of two, 9 to 15.
    pub wbits: i32,
    /// zlib's strategy number, 0 to 4.
    pub strategy: i32,
}

/// A compressor and what it was told while it ran: all it takes to write a stream again.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Model {
    /// The compressor's settings.
    pub params: Params,
    /// (uncompressed offset, flush modes there)
    pub events: Vec<(u64, String)>,
}

impl Model {
    /// A compressor that never flushes before the end.
    pub fn bare(params: Params) -> Model {
        Model { params, events: Vec::new() }
    }

    /// The settings as `deflate=` has them in a pointer.
    pub fn params_text(&self) -> String {
        let params = &self.params;
        format!(
            "{}-{}-{}-{}-{}",
            engine_name(params.engine),
            params.level,
            params.memlevel,
            params.wbits,
            params.strategy
        )
    }

    /// The flushes as `events=` has them in a pointer: gaps, not offsets.
    pub fn events_text(&self) -> String {
        let mut out = Vec::with_capacity(self.events.len());
        let mut prev = 0_u64;
        for (off, modes) in &self.events {
            out.push(format!("{}{}", off - prev, modes));
            prev = *off;
        }
        out.join(",")
    }
}

/// A model's parameters from pointer text: a profile's description without
/// the pieces after `+`.
pub fn parse_params(text: &str) -> Option<Params> {
    let profile =
        profiles::parse_spec(text).filter(|profile| profile.tune.is_none() && profile.flush == Flush::None)?;
    Some(Params {
        engine: profile.engine,
        level: profile.level,
        memlevel: profile.memlevel,
        wbits: profile.wbits,
        strategy: profile.strategy,
    })
}

/// Events from pointer text, (0|[1-9][0-9]*)[BPSF]+(,[1-9][0-9]*[BPSF]+)*:
/// gaps become offsets.
pub fn parse_events(text: &str) -> Option<Vec<(u64, String)>> {
    let mut out = Vec::new();
    let mut off = 0_u64;
    for (n, item) in text.split(',').enumerate() {
        let (digits, modes) = item.split_at(item.bytes().take_while(u8::is_ascii_digit).count());
        if modes.is_empty()
            || !modes.bytes().all(|byte| b"BPSF".contains(&byte))
            || (digits.starts_with('0') && digits != "0")
        {
            return None;
        }
        let gap: u64 = digits.parse().ok().filter(|&gap| gap > 0 || n == 0)?;
        off = off.checked_add(gap)?;
        out.push((off, modes.to_owned()));
    }
    Some(out)
}

/// The inverse of `params_text` / `events_text`.
pub fn parse_model(params: &str, events: &str) -> Result<Model> {
    let bad = || Error(format!("bad deflate model {params} {events}"));
    Ok(Model {
        params: parse_params(params).ok_or_else(bad)?,
        events: if events.is_empty() { Vec::new() } else { parse_events(events).ok_or_else(bad)? },
    })
}

/// A compressor with these settings that has seen no data.
fn new_co(params: &Params) -> Result<Deflater> {
    Deflater::new(params.engine, params.level, params.wbits, params.memlevel, params.strategy)
}

/// Compresses `data[start..end]` in pieces of `chunk` bytes, appending to `out`.
#[expect(clippy::indexing_slicing, reason = "Callers pass offsets inside the data, the smaller one first")]
fn feed(deflater: &mut Deflater, data: &[u8], start: usize, end: usize, chunk: usize, out: &mut Vec<u8>) -> Result<()> {
    for piece in data[start..end].chunks(chunk) {
        deflater.compress(piece, out)?;
    }
    Ok(())
}

/// Flushes once for each letter in `modes`, appending to `out`.
fn flushes(deflater: &mut Deflater, modes: &str, out: &mut Vec<u8>) -> Result<()> {
    for byte in modes.bytes() {
        deflater.flush(mode(byte), out)?;
    }
    Ok(())
}

/// Raw deflate for `data` under `model`, handed to `sink` as it is produced
/// (sink returns false to stop).
#[expect(clippy::indexing_slicing, reason = "Each event is checked against the one before and the data's end")]
pub fn stream(data: &[u8], model: &Model, sink: crate::compression::profiles::Sink) -> Result<bool> {
    let mut deflater = new_co(&model.params)?;
    let mut buf = Vec::with_capacity(STREAM_CHUNK);
    let mut prev = 0_usize;
    for (offset, modes) in &model.events {
        let off = to_usize(*offset);
        if off < prev || off > data.len() {
            return Err(Error(format!("event at {off} out of order or past the end of the data")));
        }
        for piece in data[prev..off].chunks(STREAM_CHUNK) {
            buf.clear();
            deflater.compress(piece, &mut buf)?;
            if !buf.is_empty() && !sink(&buf) {
                return Ok(false);
            }
        }
        for byte in modes.bytes() {
            buf.clear();
            deflater.flush(mode(byte), &mut buf)?;
            if !buf.is_empty() && !sink(&buf) {
                return Ok(false);
            }
        }
        prev = off;
    }
    for piece in data[prev..].chunks(STREAM_CHUNK) {
        buf.clear();
        deflater.compress(piece, &mut buf)?;
        if !buf.is_empty() && !sink(&buf) {
            return Ok(false);
        }
    }
    buf.clear();
    deflater.flush(Z_FINISH, &mut buf)?;
    Ok(buf.is_empty() || sink(&buf))
}

/// The whole stream `model` writes for `data`.
pub fn compress(data: &[u8], model: &Model) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len() / 3 + 64);
    stream(data, model, &mut |bytes| {
        out.extend_from_slice(bytes);
        true
    })?;
    Ok(out)
}

// --- the search -------------------------------------------------------------------

/// The smallest window that reaches over the whole part: larger ones write the same stream.
fn effective_wbits(unpacked: usize) -> i32 {
    for wbits in 9..16 {
        if unpacked + 262 <= (1_usize << wbits) {
            return wbits;
        }
    }
    15
}

/// Every parameter set worth trying, in canonical order.
pub fn candidates(unpacked: usize) -> Vec<Params> {
    let eff = effective_wbits(unpacked);
    let windows: Vec<i32> = CANONICAL_WBITS.iter().copied().filter(|&wbits| wbits == 15 || wbits < eff).collect();
    let mut out = Vec::new();
    for engine in CANONICAL_ENGINES {
        for strategy in CANONICAL_STRATEGIES {
            for level in CANONICAL_LEVELS {
                if (strategy == 2 || strategy == 3) && level != 6 {
                    continue;
                }
                if strategy == 1 && engine == Engine::Zlib && level < 4 {
                    continue;
                }
                if level == 0 && strategy != 0 {
                    continue;
                }
                for memlevel in CANONICAL_MEMLEVELS {
                    for &wbits in &windows {
                        if (strategy == 2 || strategy == 3) && wbits != 15 {
                            continue;
                        }
                        out.push(Params { engine, level, memlevel, wbits, strategy });
                    }
                }
            }
        }
    }
    out
}

/// (distinct block ends inside the part, {offset: empty blocks there},
/// empty blocks at the very end) from one inflate pass.
pub fn structure(target: &[u8], unpacked: u64) -> Result<(Vec<u64>, BTreeMap<u64, usize>, usize)> {
    let mut count: BTreeMap<u64, usize> = BTreeMap::new();
    for offset in scan_boundaries(target, unpacked)? {
        *count.entry(offset).or_default() += 1;
    }
    let mut want: Vec<u64> = Vec::new();
    let mut empties: BTreeMap<u64, usize> = BTreeMap::new();
    for (&offset, &ends) in count.range(..unpacked) {
        want.push(offset);
        // where data ends a block, one of the ends there is that block's; at 0 all are empty blocks
        let empty = if offset == 0 { ends } else { ends - 1 };
        if empty > 0 {
            empties.insert(offset, empty);
        }
    }
    let tail = count.get(&unpacked).copied().unwrap_or(1).saturating_sub(1);
    Ok((want, empties, tail))
}

/// Every text of `length` letters from `alphabet`, in the alphabet's order.
fn product(alphabet: &[u8], length: usize) -> Vec<String> {
    let mut out = vec![String::new()];
    for _ in 0..length {
        let mut next = Vec::with_capacity(out.len() * alphabet.len());
        for path in &out {
            for &byte in alphabet {
                let mut text = path.clone();
                text.push(char::from(byte));
                next.push(text);
            }
        }
        out = next;
    }
    out
}

/// Flush sequences to try before `Z_FINISH`, shortest first.
fn tails(n_empty: usize) -> Vec<String> {
    let mut out = vec![String::new()];
    for length in 1..=MAX_TAIL {
        if length > n_empty + 1 {
            break;
        }
        out.extend(product(b"SPFB", length));
    }
    out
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

/// The events that make `base`'s parameters reproduce `target`, or None.
pub fn fit(data: &[u8], target: &[u8], base: &Params) -> Result<Option<Model>> {
    fit_within(data, target, base, limits::fit_budget(data.len()))
}

/// `work`: the bytes all rounds and lookaheads together may compress.
fn fit_within(data: &[u8], target: &[u8], base: &Params, work: u64) -> Result<Option<Model>> {
    let Ok((want, empties, tail_empty)) = structure(target, to_u64(data.len())) else {
        return Ok(None);
    };
    // one round per flush point, each with a lookahead: bounded work, or the residual tier
    if want.len() + empties.len() > limits::MAX_FIT_POINTS {
        return Ok(None);
    }
    let mut fit = Fit {
        data,
        target,
        params: *base,
        want,
        empties,
        work,
        events: Vec::new(),
        snap: new_co(base)?,
        snap_in: 0,
        snap_len: 0,
        parked: BlockInflater::new(data.len())?,
    };
    let tails_list = tails(tail_empty);
    // each round takes at least one flush point off the list, and none is left at the end
    loop {
        let Some(mut ahead) = fit.run_on()? else {
            return Ok(None);
        };
        if !ahead.diverged {
            if let Some(model) = fit.ending(&ahead, &tails_list)? {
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

/// A fit under way: the events found so far, and the compressor as it stands
/// after the last of them. Up to there its output is the target's.
struct Fit<'data> {
    /// The plain part.
    data: &'data [u8],
    /// The stream to reproduce.
    target: &'data [u8],
    /// The compressor's settings; a fit only looks for the flushes.
    params: Params,
    /// Block ends inside the part, going up.
    want: Vec<u64>,
    /// How many empty blocks the target has at an offset: what flushes leave behind.
    empties: BTreeMap<u64, usize>,
    /// Bytes that may still be compressed.
    work: u64,
    /// The flushes found so far.
    events: Vec<(u64, String)>,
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
        self.deflater.flush(Z_FINISH, &mut self.out)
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
    /// of `tails_list` before the end gives the rest of the target.
    fn ending(&self, ahead: &Ahead, tails_list: &[String]) -> Result<Option<Model>> {
        for tail in tails_list {
            let mut deflater = ahead.deflater.try_clone()?;
            let mut bytes = ahead.out.clone();
            flushes(&mut deflater, tail, &mut bytes)?;
            deflater.flush(Z_FINISH, &mut bytes)?;
            if self.snap_len + bytes.len() == self.target.len() && !differs(self.target, self.snap_len, &bytes) {
                let mut events = self.events.clone();
                if !tail.is_empty() {
                    events.push((to_u64(self.data.len()), tail.clone()));
                }
                return Ok(Some(Model { params: self.params, events }));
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
            .want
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
                .take_while(|&(at, own)| at == own && !self.empties.contains_key(at))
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
    fn options(&self, point: u64) -> Vec<String> {
        let mut options: Vec<String> = match self.empties.get(&point) {
            Some(&count) if count <= 3 => product(EMPTY_MODES, count),
            Some(_) => Vec::new(),
            None => vec!["B".to_owned()],
        };
        if let Some((_, last)) = self.events.last()
            && let Some(i) = options.iter().position(|option| option == last)
        {
            let option = options.remove(i);
            options.insert(0, option);
        }
        options
    }

    /// Adds the flushes at `point` after which the target is followed
    /// furthest, of equally good ones the first. False when none fits or the
    /// budget is spent.
    fn flush_at(&mut self, point: u64) -> Result<bool> {
        let at = to_usize(point);
        let options = self.options(point);
        let single = options.len() == 1;
        let mut best: Option<(usize, String, Deflater, Vec<u8>)> = None;
        for modes in options {
            let mut deflater = self.snap.try_clone()?;
            let mut piece = Vec::new();
            if !spend(&mut self.work, at - self.snap_in) {
                return Ok(false);
            }
            feed(&mut deflater, self.data, self.snap_in, at, STREAM_CHUNK, &mut piece)?;
            flushes(&mut deflater, &modes, &mut piece)?;
            let after = self.snap_len + piece.len();
            if differs(self.target, self.snap_len, &piece) || after > self.target.len() {
                continue;
            }
            if single {
                best = Some((0, modes, deflater, piece));
                break;
            }
            let Some(reach) = lookahead(&deflater, self.data, at, self.target, after, &self.empties, &mut self.work)?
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
        self.events.push((point, modes));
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
#[expect(clippy::indexing_slicing, reason = "The start is cut to the target's length")]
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
        feed(&mut look, data, pos, offset, STREAM_CHUNK, &mut out)?;
        look.flush(Z_SYNC_FLUSH, &mut out)?;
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
            feed(&mut look, data, pos, offset, STREAM_CHUNK, &mut out)?;
            pos = offset;
            broke = differs(target, at, &out);
        }
        if !broke {
            // the original may have flushed here too: its last data block is not marked as final then
            let mut flushed = out.clone();
            look.try_clone()?.flush(Z_SYNC_FLUSH, &mut flushed)?;
            look.flush(Z_FINISH, &mut out)?;
            return Ok(Some(matched(&out).max(matched(&flushed))));
        }
    }
    Ok(Some(matched(&out)))
}

/// How many leading bytes of `target` the model's parameters reproduce.
#[expect(
    clippy::indexing_slicing,
    reason = "The events come from the target's own block ends: going up, inside the data; the rest is cut to length"
)]
fn score_model(data: &[u8], target: &[u8], model: &Model) -> Result<usize> {
    let mut deflater = new_co(&model.params)?;
    let mut pos = 0_usize;
    let mut prev = 0_usize;
    let mut buf = Vec::with_capacity(SCORE_CHUNK * 2);
    // A piece that disagrees ends the score.
    macro_rules! check {
        () => {
            if differs(target, pos, &buf) {
                return Ok(pos + common_prefix(&buf, &target[pos.min(target.len())..]));
            }
            pos += buf.len();
        };
    }
    for (offset, modes) in &model.events {
        let off = to_usize(*offset);
        for piece in data[prev..off].chunks(SCORE_CHUNK) {
            buf.clear();
            deflater.compress(piece, &mut buf)?;
            check!();
        }
        for byte in modes.bytes() {
            buf.clear();
            deflater.flush(mode(byte), &mut buf)?;
            check!();
        }
        prev = off;
    }
    for piece in data[prev..].chunks(SCORE_CHUNK) {
        buf.clear();
        deflater.compress(piece, &mut buf)?;
        check!();
    }
    let rest = &target[pos.min(target.len())..];
    let mut other = deflater.try_clone()?;
    let mut fin = Vec::new();
    deflater.flush(Z_FINISH, &mut fin)?;
    if fin == rest {
        return Ok(target.len());
    }
    let mut sync = Vec::new();
    other.flush(Z_SYNC_FLUSH, &mut sync)?;
    Ok(pos + common_prefix(&fin, rest).max(common_prefix(&sync, rest)))
}

/// The outcome of the search for one stream.
#[derive(Debug, Default)]
pub struct Deduced {
    /// The model that writes the stream exactly, if one was found.
    pub model: Option<Model>,
    /// How many scores and fits it took, for the log.
    pub tried: usize,
    /// Residual candidates, best first.
    pub nearest: Vec<Model>,
}

/// What a residual is always tried with too: data stored without compression.
pub fn stored_models() -> [Model; 1] {
    [Model::bare(Params { engine: Engine::Zlib, level: 0, memlevel: 8, wbits: 15, strategy: 0 })]
}

/// (model, patch) with the smallest patch; ties go to the earlier model.
pub fn best_residual(data: &[u8], target: &[u8], nearest: &[Model]) -> Result<Option<(Model, Vec<u8>)>> {
    let mut list: Vec<Model> = nearest.to_vec();
    for model in stored_models() {
        if !nearest.contains(&model) {
            list.push(model);
        }
    }
    let mut best: Option<(Model, Vec<u8>)> = None;
    for model in list {
        let patch = make_patch(&compress(data, &model)?, target);
        if best.as_ref().is_none_or(|current| patch.len() < current.1.len()) {
            best = Some((model, patch));
        }
    }
    Ok(best)
}

/// What scoring one set of parameters gave.
enum Outcome {
    /// This model writes the target.
    Exact(Model),
    /// Best matching prefix over the event guesses, and that guess.
    Score(i64, Vec<(u64, String)>),
}

/// One bare model scored with every event guess.
fn score_bare(data: &[u8], target: &[u8], guesses: &[Vec<(u64, String)>], bare: Params) -> Outcome {
    let mut got: i64 = -1;
    let mut guess: Vec<(u64, String)> = Vec::new();
    for events in guesses {
        let model = Model { params: bare, events: events.clone() };
        let Ok(matching) = score_model(data, target, &model) else { continue };
        if matching == target.len() {
            return Outcome::Exact(model);
        }
        if to_i64(matching) > got {
            got = to_i64(matching);
            guess.clone_from(events);
        }
    }
    Outcome::Score(got, guess)
}

/// Parameters that were scored and did not match exactly.
struct Scored {
    /// Matching bytes, negative: the best come first when sorted.
    neg: i64,
    /// Place in the search order, which decides between equal scores; hints are below 0.
    order: i64,
    /// The parameters.
    bare: Params,
    /// The event guess that matched furthest.
    guess: Vec<(u64, String)>,
}

/// When each step of a search ended, for the debug log.
type Marks = Vec<(&'static str, Instant)>;

/// The model that reproduces `target` (raw deflate of `data`), or the
/// closest ones. Hints go first, then the two-stage search.
pub fn deduce(data: &[u8], target: &[u8], hints: &[Model]) -> Result<Deduced> {
    let start = Instant::now();
    let mut marks = Marks::new();
    let result = deduce_timed(data, target, hints, &mut marks);
    if log::enabled(Level::Debug) {
        let mut prev = start;
        let mut parts = Vec::new();
        for (name, instant) in &marks {
            parts.push(format!("{name} {:.1}", millis(*instant - prev)));
            prev = *instant;
        }
        parts.push(format!("rest {:.1}", millis(prev.elapsed())));
        let tried = result.as_ref().map_or(0, |deduced| deduced.tried);
        crate::debug!(
            "deduce {} -> {} bytes: {:.1} ms ({tried} tried; ms: {})",
            data.len(),
            target.len(),
            millis(start.elapsed()),
            parts.join(", ")
        );
    }
    result
}

/// Milliseconds with their fraction, for the log.
#[expect(clippy::float_arithmetic, reason = "A time to read; nothing is decided by it")]
fn millis(time: Duration) -> f64 {
    time.as_secs_f64() * 1e3
}

/// The search itself; adds to `marks` when each step ended.
fn deduce_timed(data: &[u8], target: &[u8], hints: &[Model], marks: &mut Marks) -> Result<Deduced> {
    if target.is_empty() {
        return Ok(Deduced::default());
    }
    let grid = candidates(data.len());
    let mut search = Search {
        data,
        target,
        guesses: event_guesses(data, target),
        rank: grid.iter().enumerate().map(|(i, params)| (*params, to_i64(i))).collect(),
        scored: HashMap::new(),
        tried: 0,
        threads: threads::threads(),
    };
    let (model, nearest) = search.steps(&grid, hints, marks)?;
    Ok(Deduced { model, tried: search.tried, nearest })
}

/// Flushes the target may have had, to score every candidate with: at each
/// place with empty blocks all sync or all full ones, or no flush at all when
/// there is no such place.
fn event_guesses(data: &[u8], target: &[u8]) -> Vec<Vec<(u64, String)>> {
    let mut points: Vec<(u64, usize)> = Vec::new();
    if let Ok((_, empties, _)) = structure(target, to_u64(data.len())) {
        points.extend(empties.into_iter().filter(|point| point.1 <= 3));
    }
    if points.is_empty() {
        return vec![Vec::new()];
    }
    ["S", "F"].map(|letter| points.iter().map(|&(offset, count)| (offset, letter.repeat(count))).collect()).into()
}

/// The search for one stream, and what it has found out so far.
struct Search<'data> {
    /// The plain part.
    data: &'data [u8],
    /// The stream to reproduce.
    target: &'data [u8],
    /// The flushes every candidate is scored with.
    guesses: Vec<Vec<(u64, String)>>,
    /// Each candidate's place in the search order.
    rank: HashMap<Params, i64>,
    /// The parameters scored so far; none of them was exact.
    scored: HashMap<Params, Scored>,
    /// How many scores and fits there were.
    tried: usize,
    /// Threads for the parallel steps.
    threads: usize,
}

impl Search<'_> {
    /// The exact model, or else the closest ones: hints first, then every
    /// candidate with a full window, smaller windows for the best of them, and
    /// a fit of the best ones.
    fn steps(&mut self, grid: &[Params], hints: &[Model], marks: &mut Marks) -> Result<(Option<Model>, Vec<Model>)> {
        marks.push(("structure", Instant::now()));
        if let Some(model) = self.try_hints(hints)? {
            return Ok((Some(model), Vec::new()));
        }
        marks.push(("hints", Instant::now()));
        let stage1: Vec<Params> = grid.iter().copied().filter(|params| params.wbits == 15).collect();
        if let Some(model) = self.run(&stage1) {
            return Ok((Some(model), Vec::new()));
        }
        marks.push(("stage1", Instant::now()));
        let promising = self.scored.values().any(|entry| -entry.neg >= GIVE_UP);
        if promising {
            let families = self.best_families();
            let stage2: Vec<Params> =
                grid.iter().copied().filter(|params| families.contains(&family(params))).collect();
            if let Some(model) = self.run(&stage2) {
                return Ok((Some(model), Vec::new()));
            }
        }
        marks.push(("stage2", Instant::now()));
        let distinct = self.distinct()?;
        marks.push(("distinct", Instant::now()));
        if promising && let Some(model) = self.fit_best(&distinct)? {
            return Ok((Some(model), Vec::new()));
        }
        let nearest = distinct.into_iter().take(RESIDUAL_CANDIDATES).map(|candidate| candidate.1).collect();
        Ok((None, nearest))
    }

    /// Scores and fits the models that earlier parts of the document had, one by one.
    fn try_hints(&mut self, hints: &[Model]) -> Result<Option<Model>> {
        let count = to_i64(hints.len());
        for (i, hint) in hints.iter().enumerate() {
            if let Entry::Vacant(slot) = self.scored.entry(hint.params) {
                self.tried += 1;
                match score_bare(self.data, self.target, &self.guesses, hint.params) {
                    Outcome::Exact(model) => return Ok(Some(model)),
                    Outcome::Score(got, guess) => {
                        slot.insert(Scored { neg: -got, order: -count + to_i64(i), bare: hint.params, guess });
                    }
                }
            }
            if let Some(fitted) = fit(self.data, self.target, &hint.params)? {
                return Ok(Some(fitted));
            }
        }
        Ok(None)
    }

    /// Scores `list` in parallel: one work queue, and once some candidate is
    /// exact, later ones are skipped. Every candidate before the first exact
    /// one is scored, so the result is the one-by-one result.
    #[expect(clippy::indexing_slicing, reason = "The jobs are numbered by the list they index")]
    #[expect(
        clippy::expect_used,
        clippy::unwrap_in_result,
        reason = "Only what comes after an exact candidate is skipped"
    )]
    fn run(&mut self, list: &[Params]) -> Option<Model> {
        let mut seen: HashSet<Params> = HashSet::new();
        let todo: Vec<Params> =
            list.iter().copied().filter(|params| !self.scored.contains_key(params) && seen.insert(*params)).collect();
        let stop = AtomicUsize::new(usize::MAX);
        let outs = threads::parallel_n(todo.len(), self.threads, |index| {
            if index > stop.load(atomic::Ordering::Relaxed) {
                return None;
            }
            let outcome = score_bare(self.data, self.target, &self.guesses, todo[index]);
            if matches!(outcome, Outcome::Exact(_)) {
                stop.fetch_min(index, atomic::Ordering::Relaxed);
            }
            Some(outcome)
        });
        for (&bare, outcome) in todo.iter().zip(outs) {
            self.tried += 1;
            match outcome.expect("scored: every candidate before the first exact one is") {
                Outcome::Exact(model) => return Some(model),
                Outcome::Score(got, guess) => {
                    let order = self.rank.get(&bare).copied().unwrap_or(0);
                    self.scored.insert(bare, Scored { neg: -got, order, bare, guess });
                }
            }
        }
        None
    }

    /// All that was scored, best first; of equal scores the one earlier in the search order.
    fn ranked(&self) -> Vec<&Scored> {
        let mut list: Vec<&Scored> = self.scored.values().collect();
        list.sort_by_key(|entry| (entry.neg, entry.order));
        list
    }

    /// The settings, window size aside, of the best candidates.
    fn best_families(&self) -> Vec<Family> {
        let mut families = Vec::new();
        for entry in self.ranked() {
            let found = family(&entry.bare);
            if !families.contains(&found) {
                families.push(found);
            }
            if families.len() >= COARSE_KEEP {
                break;
            }
        }
        families
    }

    /// The best candidates that write different streams, best first, each with
    /// its count of matching bytes. Each batch compresses only as many
    /// candidates as are still missing.
    #[expect(clippy::indexing_slicing, reason = "The jobs are numbered by the list they index")]
    fn distinct(&self) -> Result<Vec<(i64, Model)>> {
        let need = FIT_CANDIDATES.max(RESIDUAL_CANDIDATES);
        let ranked = self.ranked();
        let mut rest = ranked.as_slice();
        let mut distinct: Vec<(i64, Model)> = Vec::new();
        let mut outs: HashSet<[u8; 32]> = HashSet::new();
        while distinct.len() < need && !rest.is_empty() {
            let (batch, later) = rest.split_at((need - distinct.len()).min(rest.len()));
            rest = later;
            let models: Vec<Model> =
                batch.iter().map(|entry| Model { params: entry.bare, events: entry.guess.clone() }).collect();
            let digests = threads::parallel_n(models.len(), self.threads, |index| {
                compress(self.data, &models[index]).map(|bytes| util::sha256(&bytes))
            });
            for ((entry, model), digest) in batch.iter().zip(models).zip(digests) {
                if outs.insert(digest?) {
                    distinct.push((-entry.neg, model));
                }
            }
        }
        Ok(distinct)
    }

    /// Fits the best candidates all at once; the first success in rank order wins.
    #[expect(clippy::indexing_slicing, reason = "The jobs are numbered by the list they index")]
    fn fit_best(&mut self, distinct: &[(i64, Model)]) -> Result<Option<Model>> {
        let fits: Vec<Params> = distinct
            .iter()
            .take(FIT_CANDIDATES)
            .take_while(|candidate| candidate.0 != 0)
            .map(|candidate| candidate.1.params)
            .collect();
        let results = threads::parallel_n(fits.len(), self.threads, |index| fit(self.data, self.target, &fits[index]));
        for result in results {
            self.tried += 1;
            if let Some(fitted) = result? {
                return Ok(Some(fitted));
            }
        }
        Ok(None)
    }
}

/// Engine, level, memLevel and strategy: parameters without the window size.
type Family = (Engine, i32, i32, i32);

/// The family these parameters belong to.
fn family(params: &Params) -> Family {
    (params.engine, params.level, params.memlevel, params.strategy)
}

#[cfg(test)]
mod tests;
