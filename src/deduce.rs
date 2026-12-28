//! Work out how a deflate stream was compressed, from the stream
//! itself. A Model (engine, level, memLevel, windowBits, strategy, events)
//! rebuilds the stream from the plain part alone.
//!
//! Determinism: the search order, tie-breaks and the CPython / zlib_ng
//! buffer behaviour are part of what a pointer means: changing any of them
//! gives the same part another pointer.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::patch::make_patch;
use crate::util::{Error, Result, common_prefix};
use crate::zlib::{
    BlockInflater, Deflater, Engine, Z_BLOCK, Z_FINISH, Z_FULL_FLUSH, Z_PARTIAL_FLUSH, Z_SYNC_FLUSH, scan_boundaries,
};

pub const STREAM_CHUNK: usize = crate::profiles::STREAM_CHUNK;
/// Input piece size while scoring (a wrong candidate stops sooner).
pub const SCORE_CHUNK: usize = 4096;

pub const CANONICAL_ENGINES: [Engine; 2] = [Engine::Zlib, Engine::Ng];
pub const CANONICAL_LEVELS: [i32; 10] = [6, 1, 9, 5, 4, 3, 2, 7, 8, 0];
pub const CANONICAL_MEMLEVELS: [i32; 9] = [8, 9, 7, 6, 5, 4, 3, 2, 1];
pub const CANONICAL_WBITS: [i32; 7] = [15, 14, 13, 12, 11, 10, 9];
pub const CANONICAL_STRATEGIES: [i32; 5] = [0, 1, 4, 2, 3];

pub const FIT_CANDIDATES: usize = 6;
const MAX_TAIL: usize = 3;
const LOOKAHEAD_POINTS: usize = 2;
pub const RESIDUAL_CANDIDATES: usize = 8;
const COARSE_KEEP: usize = 4;
const GIVE_UP: i64 = 32;
/// Flushes that leave an empty block behind (all but Z_BLOCK).
const EMPTY_MODES: &[u8] = b"SFP";

fn mode(m: u8) -> i32 {
    match m {
        b'B' => Z_BLOCK,
        b'P' => Z_PARTIAL_FLUSH,
        b'S' => Z_SYNC_FLUSH,
        b'F' => Z_FULL_FLUSH,
        _ => unreachable!("event modes are validated"),
    }
}

pub fn engine_name(e: Engine) -> &'static str {
    match e {
        Engine::Zlib => "zlib",
        Engine::Ng => "ng",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Params {
    pub engine: Engine,
    pub level: i32,
    pub memlevel: i32,
    pub wbits: i32,
    pub strategy: i32,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Model {
    pub p: Params,
    /// (uncompressed offset, flush modes there)
    pub events: Vec<(u64, String)>,
}

impl Model {
    pub fn bare(p: Params) -> Model {
        Model { p, events: Vec::new() }
    }

    pub fn params_text(&self) -> String {
        let p = &self.p;
        format!("{}-{}-{}-{}-{}", engine_name(p.engine), p.level, p.memlevel, p.wbits, p.strategy)
    }

    pub fn events_text(&self) -> String {
        let mut out = Vec::with_capacity(self.events.len());
        let mut prev = 0u64;
        for (off, modes) in &self.events {
            out.push(format!("{}{}", off - prev, modes));
            prev = *off;
        }
        out.join(",")
    }
}

/// Python int() on a pointer field: surrounding whitespace, a sign, digits
/// (underscores between digits allowed).
fn py_int(s: &str) -> Option<i64> {
    let t = s.trim_matches(|c: char| c.is_whitespace());
    let (neg, digits) = match t.as_bytes().first() {
        Some(b'+') => (false, &t[1..]),
        Some(b'-') => (true, &t[1..]),
        _ => (false, t),
    };
    if digits.is_empty() || digits.starts_with('_') || digits.ends_with('_') || digits.contains("__") {
        return None;
    }
    let clean: String = digits.chars().filter(|&c| c != '_').collect();
    if !clean.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let v: i64 = clean.parse().ok()?;
    Some(if neg { -v } else { v })
}

/// The inverse of params_text / events_text.
pub fn parse_model(params: &str, events: &str) -> Result<Model> {
    let bad = || Error(format!("bad deflate model {}", crate::pointer::py_repr(params)));
    let bits: Vec<&str> = params.split('-').collect();
    if bits.len() != 5 {
        return Err(bad());
    }
    let engine = match bits[0] {
        "zlib" => Engine::Zlib,
        "ng" => Engine::Ng,
        _ => return Err(bad()),
    };
    let mut nums = [0i64; 4];
    for (i, b) in bits[1..].iter().enumerate() {
        nums[i] = py_int(b).ok_or_else(|| {
            Error(format!(
                "bad number {} in deflate model {}",
                crate::pointer::py_repr(b),
                crate::pointer::py_repr(params)
            ))
        })?;
    }
    let [level, mem, wb, strat] = nums;
    if !((0..=9).contains(&level) && (1..=9).contains(&mem) && (9..=15).contains(&wb) && (0..=4).contains(&strat)) {
        return Err(bad());
    }
    let mut evs = Vec::new();
    let mut off = 0u64;
    if !events.is_empty() {
        for (n, item) in events.split(',').enumerate() {
            let i = item.bytes().take_while(|b| b.is_ascii_digit()).count();
            let (gap, modes) = item.split_at(i);
            let bad_item = || Error(format!("bad events item {}", crate::pointer::py_repr(item)));
            if gap.is_empty()
                || (gap.len() > 1 && gap.starts_with('0'))
                || modes.is_empty()
                || modes.bytes().any(|m| !b"BPSF".contains(&m))
            {
                return Err(bad_item());
            }
            let g: u64 = gap.parse().map_err(|_| bad_item())?;
            if n > 0 && g == 0 {
                return Err(bad_item());
            }
            off += g;
            evs.push((off, modes.to_string()));
        }
    }
    Ok(Model {
        p: Params { engine, level: level as i32, memlevel: mem as i32, wbits: wb as i32, strategy: strat as i32 },
        events: evs,
    })
}

fn new_co(p: &Params) -> Result<Deflater> {
    Deflater::new(p.engine, p.level, p.wbits, p.memlevel, p.strategy)
}

/// _feed: compress data[start..end] in `chunk` pieces, appending to `out`.
fn feed(co: &mut Deflater, data: &[u8], start: usize, end: usize, chunk: usize, out: &mut Vec<u8>) -> Result<()> {
    let mut i = start;
    while i < end {
        let j = (i + chunk).min(end);
        co.compress(&data[i..j], out)?;
        i += chunk;
    }
    Ok(())
}

fn flushes(co: &mut Deflater, modes: &str, out: &mut Vec<u8>) -> Result<()> {
    for m in modes.bytes() {
        co.flush(mode(m), out)?;
    }
    Ok(())
}

/// iter_compress: raw deflate for `data` under `model`, handed to `sink` as
/// it is produced (sink returns false to stop).
pub fn stream(data: &[u8], model: &Model, sink: crate::profiles::Sink) -> Result<bool> {
    let mut co = new_co(&model.p)?;
    let mut buf = Vec::with_capacity(STREAM_CHUNK);
    let mut prev = 0usize;
    let n = data.len();
    for (off, modes) in &model.events {
        let off = *off as usize;
        if off < prev || off > n {
            return Err(Error(format!("event at {off} out of order or past the end of the data")));
        }
        let mut i = prev;
        while i < off {
            buf.clear();
            co.compress(&data[i..(i + STREAM_CHUNK).min(off)], &mut buf)?;
            if !buf.is_empty() && !sink(&buf) {
                return Ok(false);
            }
            i += STREAM_CHUNK;
        }
        for m in modes.bytes() {
            buf.clear();
            co.flush(mode(m), &mut buf)?;
            if !buf.is_empty() && !sink(&buf) {
                return Ok(false);
            }
        }
        prev = off;
    }
    let mut i = prev;
    while i < n {
        buf.clear();
        co.compress(&data[i..(i + STREAM_CHUNK).min(n)], &mut buf)?;
        if !buf.is_empty() && !sink(&buf) {
            return Ok(false);
        }
        i += STREAM_CHUNK;
    }
    buf.clear();
    co.flush(Z_FINISH, &mut buf)?;
    Ok(buf.is_empty() || sink(&buf))
}

pub fn compress(data: &[u8], model: &Model) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len() / 3 + 64);
    stream(data, model, &mut |c| {
        out.extend_from_slice(c);
        true
    })?;
    Ok(out)
}

// --- the search -------------------------------------------------------------------

fn effective_wbits(usize_: usize) -> i32 {
    for wb in 9..16 {
        if usize_ + 262 <= (1usize << wb) {
            return wb;
        }
    }
    15
}

/// Every parameter set worth trying, in canonical order.
pub fn candidates(usize_: usize) -> Vec<Params> {
    let eff = effective_wbits(usize_);
    let wbits: Vec<i32> = CANONICAL_WBITS.iter().copied().filter(|&wb| wb == 15 || wb < eff).collect();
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
                    for &wb in &wbits {
                        if (strategy == 2 || strategy == 3) && wb != 15 {
                            continue;
                        }
                        out.push(Params { engine, level, memlevel, wbits: wb, strategy });
                    }
                }
            }
        }
    }
    out
}

/// (distinct block ends inside the part, {offset: empty blocks there},
/// empty blocks at the very end) from one inflate pass.
pub fn structure(target: &[u8], usize_: u64) -> Result<(Vec<u64>, BTreeMap<u64, usize>, usize)> {
    let ends = scan_boundaries(target, usize_)?;
    let mut count: BTreeMap<u64, usize> = BTreeMap::new();
    for o in ends {
        *count.entry(o).or_default() += 1;
    }
    let inner: Vec<u64> = count.keys().copied().filter(|&o| o < usize_).collect();
    let mut empties: BTreeMap<u64, usize> = BTreeMap::new();
    for &o in &inner {
        if count[&o] > 1 {
            empties.insert(o, count[&o] - 1);
        }
    }
    if let Some(&c0) = count.get(&0) {
        empties.insert(0, c0);
    }
    let tail = count.get(&usize_).copied().unwrap_or(1).saturating_sub(1);
    let want = inner.into_iter().filter(|&o| o > 0 || empties.contains_key(&0)).collect();
    Ok((want, empties, tail))
}

/// itertools.product(alphabet, repeat=k), joined.
fn product(alphabet: &[u8], k: usize) -> Vec<String> {
    let mut out = vec![String::new()];
    for _ in 0..k {
        let mut next = Vec::with_capacity(out.len() * alphabet.len());
        for p in &out {
            for &c in alphabet {
                let mut s = p.clone();
                s.push(c as char);
                next.push(s);
            }
        }
        out = next;
    }
    out
}

/// Flush sequences to try before Z_FINISH, shortest first.
fn tails(n_empty: usize) -> Vec<String> {
    let mut out = vec![String::new()];
    for k in 1..=MAX_TAIL {
        if k > n_empty + 1 {
            break;
        }
        out.extend(product(b"SPFB", k));
    }
    out
}

fn differs(target: &[u8], at: usize, c: &[u8]) -> bool {
    let end = (at + c.len()).min(target.len());
    target[at.min(end)..end] != *c
}

/// The events that make `base`'s parameters reproduce `target`, or None.
pub fn fit(data: &[u8], target: &[u8], base: &Params) -> Result<Option<Model>> {
    let usize_ = data.len() as u64;
    let (want, empties, tail_empty) = match structure(target, usize_) {
        Ok(s) => s,
        Err(_) => return Ok(None),
    };
    // one round per flush point, each with a lookahead: bounded work, or the residual tier
    if want.len() + empties.len() > crate::util::MAX_FIT_POINTS {
        return Ok(None);
    }
    let n = data.len();
    let mut work = crate::util::fit_budget(n);
    let mut events: Vec<(u64, String)> = Vec::new();
    let mut snap = new_co(base)?;
    let mut snap_in = 0usize;
    let mut snap_len = 0usize;
    let mut parked = BlockInflater::new(n)?;
    let tails_list = tails(tail_empty);
    for _ in 0..want.len() + 2 {
        let mut co = snap.try_clone()?;
        let mut new: Vec<u8> = Vec::new();
        let mut pos = snap_in;
        let mut diverged = false;
        while pos < n && !diverged {
            let before = new.len();
            // every byte the rounds compress is charged, as in fit_breaks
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
            for tail in &tails_list {
                let mut c2 = co.try_clone()?;
                let mut t = new.clone();
                flushes(&mut c2, tail, &mut t)?;
                c2.flush(Z_FINISH, &mut t)?;
                if snap_len + t.len() == target.len() && target[snap_len..] == t[..] {
                    let mut evs = events.clone();
                    if !tail.is_empty() {
                        evs.push((n as u64, tail.clone()));
                    }
                    return Ok(Some(Model { p: *base, events: evs }));
                }
            }
        }
        let mut finished = false;
        if !diverged {
            co.flush(Z_FINISH, &mut new)?;
            finished = true;
        }

        let w: Vec<u64> = want
            .iter()
            .copied()
            .filter(|&w| w > snap_in as u64 || (w == 0 && events.is_empty() && snap_in == 0))
            .collect();
        let mut probe = parked.copy()?;
        let mut seen = std::collections::BTreeSet::new();
        let mut fed = 0usize;
        let mut h: Vec<u64>;
        let mut k;
        loop {
            match probe.feed(&new[fed..]) {
                Ok(ends) => seen.extend(ends.into_iter().filter(|&o| (snap_in as u64) < o && o < usize_)),
                Err(_) => return Ok(None),
            }
            fed = new.len();
            h = seen.iter().copied().collect();
            k = 0;
            while k < w.len() && k < h.len() && w[k] == h[k] && !empties.contains_key(&w[k]) {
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
        drop(co);

        if k >= w.len() {
            return Ok(None);
        }
        let nxt = w[k];
        if k < h.len() && h[k] < nxt {
            return Ok(None);
        }
        if k < h.len() && h[k] == nxt && !empties.contains_key(&nxt) {
            return Ok(None);
        }
        let mut options: Vec<String> = match empties.get(&nxt) {
            Some(&e) if e <= 3 => product(EMPTY_MODES, e),
            Some(_) => Vec::new(),
            None => vec!["B".to_string()],
        };
        if let Some((_, prev_modes)) = events.last()
            && let Some(i) = options.iter().position(|o| o == prev_modes)
        {
            let o = options.remove(i);
            options.insert(0, o);
        }

        let mut best: Option<(usize, String, Deflater, Vec<u8>)> = None;
        let single = options.len() == 1;
        for modes in options {
            let mut c = snap.try_clone()?;
            let mut piece = Vec::new();
            let cost = (nxt as usize).saturating_sub(snap_in) as u64;
            if work < cost {
                return Ok(None);
            }
            work -= cost;
            feed(&mut c, data, snap_in, nxt as usize, STREAM_CHUNK, &mut piece)?;
            flushes(&mut c, &modes, &mut piece)?;
            if differs(target, snap_len, &piece) || snap_len + piece.len() > target.len() {
                continue;
            }
            if single {
                best = Some((0, modes, c, piece));
                break;
            }
            let Some(reach) = lookahead(&c, data, nxt as usize, target, snap_len + piece.len(), &empties, &mut work)?
            else {
                return Ok(None);
            };
            if best.as_ref().is_none_or(|b| reach > b.0) {
                best = Some((reach, modes, c, piece));
            }
        }
        let Some((_, modes, c, piece)) = best else {
            return Ok(None);
        };
        events.push((nxt, modes));
        parked.feed(&piece)?;
        snap = c;
        snap_in = nxt as usize;
        snap_len += piece.len();
    }
    Ok(None)
}

/// Bytes of target[at..] matched by continuing `c` over the next
/// LOOKAHEAD_POINTS flush points of the original.
/// None when the fit's budget of compressed bytes is spent.
fn lookahead(
    c: &Deflater,
    data: &[u8],
    start: usize,
    target: &[u8],
    at: usize,
    empties: &BTreeMap<u64, usize>,
    work: &mut u64,
) -> Result<Option<usize>> {
    let mut look = c.try_clone()?;
    let mut out = Vec::new();
    let mut pos = start;
    let points: Vec<usize> =
        empties.keys().map(|&o| o as usize).filter(|&o| o > start).take(LOOKAHEAD_POINTS).collect();
    let mut broke = false;
    for o in points {
        let cost = (o - pos) as u64;
        if *work < cost {
            return Ok(None);
        }
        *work -= cost;
        feed(&mut look, data, pos, o, STREAM_CHUNK, &mut out)?;
        look.flush(Z_SYNC_FLUSH, &mut out)?;
        pos = o;
        if differs(target, at, &out) {
            broke = true;
            break;
        }
    }
    if !broke && (pos < data.len() || out.is_empty()) {
        // to the end of the data, but no further than the first byte that
        // differs: the answer is the length of the common prefix either way
        while pos < data.len() && !broke {
            let o = (pos + STREAM_CHUNK).min(data.len());
            if *work < (o - pos) as u64 {
                return Ok(None);
            }
            *work -= (o - pos) as u64;
            feed(&mut look, data, pos, o, STREAM_CHUNK, &mut out)?;
            pos = o;
            broke = differs(target, at, &out);
        }
        if !broke {
            look.flush(Z_FINISH, &mut out)?;
        }
    }
    let end = (at + out.len()).min(target.len());
    Ok(Some(common_prefix(&out, &target[at.min(end)..end])))
}

/// How many leading bytes of `target` the model's parameters reproduce.
fn score_model(data: &[u8], target: &[u8], model: &Model) -> Result<usize> {
    let mut co = new_co(&model.p)?;
    let mut pos = 0usize;
    let mut prev = 0usize;
    let mut buf = Vec::with_capacity(SCORE_CHUNK * 2);
    // A piece that disagrees ends the score.
    macro_rules! check {
        () => {
            if differs(target, pos, &buf) {
                let end = (pos + buf.len()).min(target.len());
                return Ok(pos + common_prefix(&buf, &target[pos.min(end)..end]));
            }
            pos += buf.len();
        };
    }
    for (off, modes) in &model.events {
        let off = *off as usize;
        if off >= data.len() {
            break;
        }
        let mut i = prev;
        while i < off {
            buf.clear();
            co.compress(&data[i..(i + SCORE_CHUNK).min(off)], &mut buf)?;
            if !buf.is_empty() {
                check!();
            }
            i += SCORE_CHUNK;
        }
        for m in modes.bytes() {
            buf.clear();
            co.flush(mode(m), &mut buf)?;
            check!();
        }
        prev = off;
    }
    let mut i = prev;
    while i < data.len() {
        buf.clear();
        co.compress(&data[i..(i + SCORE_CHUNK).min(data.len())], &mut buf)?;
        if !buf.is_empty() {
            check!();
        }
        i += SCORE_CHUNK;
    }
    let rest = &target[pos.min(target.len())..];
    let mut other = co.try_clone()?;
    let mut fin = Vec::new();
    co.flush(Z_FINISH, &mut fin)?;
    if fin == rest {
        return Ok(target.len());
    }
    let mut sync = Vec::new();
    other.flush(Z_SYNC_FLUSH, &mut sync)?;
    Ok(pos + common_prefix(&fin, rest).max(common_prefix(&sync, rest)))
}

#[derive(Debug, Default)]
pub struct Deduced {
    pub model: Option<Model>,
    pub tried: usize,
    /// Residual candidates, best first.
    pub nearest: Vec<Model>,
}

pub fn stored_models() -> [Model; 1] {
    [Model::bare(Params { engine: Engine::Zlib, level: 0, memlevel: 8, wbits: 15, strategy: 0 })]
}

/// (model, patch) with the smallest patch; ties go to the earlier model.
pub fn best_residual(data: &[u8], target: &[u8], nearest: &[Model]) -> Result<Option<(Model, Vec<u8>)>> {
    let mut list: Vec<Model> = nearest.to_vec();
    for m in stored_models() {
        if !nearest.contains(&m) {
            list.push(m);
        }
    }
    let mut best: Option<(Model, Vec<u8>)> = None;
    for m in list {
        let patch = make_patch(&compress(data, &m)?, target);
        if best.as_ref().is_none_or(|b| patch.len() < b.1.len()) {
            best = Some((m, patch));
        }
    }
    Ok(best)
}

enum Outcome {
    Exact(Model),
    /// Best matching prefix over the event guesses, and that guess.
    Score(i64, Vec<(u64, String)>),
}

/// One bare model scored with every event guess.
fn score_bare(data: &[u8], target: &[u8], guesses: &[Vec<(u64, String)>], bare: Params) -> Outcome {
    let mut got: i64 = -1;
    let mut guess: Vec<(u64, String)> = Vec::new();
    for g in guesses {
        let m = Model { p: bare, events: g.clone() };
        let Ok(sc) = score_model(data, target, &m) else { continue };
        if sc == target.len() {
            return Outcome::Exact(m);
        }
        if sc as i64 > got {
            got = sc as i64;
            guess = g.clone();
        }
    }
    Outcome::Score(got, guess)
}

struct Scored {
    neg: i64,
    order: i64,
    bare: Params,
    guess: Vec<(u64, String)>,
}

/// The model that reproduces `target` (raw deflate of `data`), or the
/// closest ones. Hints go first, then the two-stage search.
pub fn deduce(data: &[u8], target: &[u8], hints: &[Model], fit_candidates: usize, exhaustive: bool) -> Result<Deduced> {
    let start = std::time::Instant::now();
    let mut marks: Vec<(&'static str, std::time::Instant)> = Vec::new();
    let r = deduce_timed(data, target, hints, fit_candidates, exhaustive, &mut marks);
    if crate::log::enabled(crate::log::Level::Debug) {
        let mut prev = start;
        let mut parts = Vec::new();
        for (name, t) in &marks {
            parts.push(format!("{name} {:.1}", (*t - prev).as_secs_f64() * 1e3));
            prev = *t;
        }
        parts.push(format!("rest {:.1}", prev.elapsed().as_secs_f64() * 1e3));
        let tried = r.as_ref().map(|d| d.tried).unwrap_or(0);
        crate::debug!(
            "deduce {} -> {} bytes: {:.1} ms ({tried} tried; ms: {})",
            data.len(),
            target.len(),
            start.elapsed().as_secs_f64() * 1e3,
            parts.join(", ")
        );
    }
    r
}

fn deduce_timed(
    data: &[u8],
    target: &[u8],
    hints: &[Model],
    fit_candidates: usize,
    exhaustive: bool,
    marks: &mut Vec<(&'static str, std::time::Instant)>,
) -> Result<Deduced> {
    if target.is_empty() {
        return Ok(Deduced::default());
    }
    let mut guesses: Vec<Vec<(u64, String)>> = vec![Vec::new()];
    if let Ok((_, empties, _)) = structure(target, data.len() as u64) {
        let pts: Vec<(u64, usize)> = empties.iter().filter(|e| *e.1 <= 3).map(|(&o, &e)| (o, e)).collect();
        if !pts.is_empty() {
            guesses = b"SF"
                .iter()
                .map(|&m| pts.iter().map(|&(o, e)| (o, (m as char).to_string().repeat(e))).collect())
                .collect();
        }
    }

    let grid = candidates(data.len());
    let rank: HashMap<Params, i64> = grid.iter().enumerate().map(|(i, p)| (*p, i as i64)).collect();
    let mut scored: HashMap<Params, Scored> = HashMap::new();
    let mut tried = 0usize;
    let threads = crate::util::threads();
    let exact = |m: Model, tried: usize| Deduced { model: Some(m), tried, nearest: Vec::new() };

    // Scores `list` in parallel: one work queue, and once some candidate is
    // exact, later ones are skipped. Every candidate before the first exact
    // one is scored, so the result is the one-by-one result.
    let run = |list: &[Params], scored: &mut HashMap<Params, Scored>, tried: &mut usize| -> Option<Deduced> {
        let mut seen: HashSet<Params> = HashSet::new();
        let todo: Vec<Params> = list.iter().copied().filter(|p| !scored.contains_key(p) && seen.insert(*p)).collect();
        let stop = std::sync::atomic::AtomicUsize::new(usize::MAX);
        let outs = crate::util::parallel_n(todo.len(), threads, |k| {
            if k > stop.load(std::sync::atomic::Ordering::Relaxed) {
                return None;
            }
            let o = score_bare(data, target, &guesses, todo[k]);
            if matches!(o, Outcome::Exact(_)) {
                stop.fetch_min(k, std::sync::atomic::Ordering::Relaxed);
            }
            Some(o)
        });
        for (p, o) in todo.iter().zip(outs) {
            *tried += 1;
            match o.expect("scored: every candidate before the first exact one is") {
                Outcome::Exact(m) => return Some(exact(m, *tried)),
                Outcome::Score(got, guess) => {
                    scored.insert(*p, Scored { neg: -got, order: rank.get(p).copied().unwrap_or(0), bare: *p, guess });
                }
            }
        }
        None
    };

    marks.push(("structure", std::time::Instant::now()));
    let nh = hints.len() as i64;
    for (i, h) in hints.iter().enumerate() {
        if let std::collections::hash_map::Entry::Vacant(slot) = scored.entry(h.p) {
            tried += 1;
            match score_bare(data, target, &guesses, h.p) {
                Outcome::Exact(m) => return Ok(exact(m, tried)),
                Outcome::Score(got, guess) => {
                    slot.insert(Scored { neg: -got, order: -nh + i as i64, bare: h.p, guess });
                }
            }
        }
        if let Some(fitted) = fit(data, target, &h.p)? {
            return Ok(exact(fitted, tried));
        }
    }

    marks.push(("hints", std::time::Instant::now()));
    let stage1: Vec<Params> = grid.iter().copied().filter(|p| exhaustive || p.wbits == 15).collect();
    if let Some(r) = run(&stage1, &mut scored, &mut tried) {
        return Ok(r);
    }
    marks.push(("stage1", std::time::Instant::now()));
    let best = scored.values().map(|t| -t.neg).max().unwrap_or(0);
    let sorted_keys = |scored: &HashMap<Params, Scored>| -> Vec<Params> {
        let mut v: Vec<&Scored> = scored.values().collect();
        v.sort_by_key(|t| (t.neg, t.order));
        v.into_iter().map(|t| t.bare).collect()
    };
    if !exhaustive && best >= GIVE_UP {
        let mut families: Vec<(Engine, i32, i32, i32)> = Vec::new();
        for b in sorted_keys(&scored) {
            let fam = (b.engine, b.level, b.memlevel, b.strategy);
            if !families.contains(&fam) {
                families.push(fam);
            }
            if families.len() >= COARSE_KEEP {
                break;
            }
        }
        let stage2: Vec<Params> =
            grid.iter().copied().filter(|p| families.contains(&(p.engine, p.level, p.memlevel, p.strategy))).collect();
        if let Some(r) = run(&stage2, &mut scored, &mut tried) {
            return Ok(r);
        }
    }

    marks.push(("stage2", std::time::Instant::now()));
    let ranked = sorted_keys(&scored);
    // The first `need` distinct outputs in rank order; each batch compresses
    // only as many candidates as are still missing.
    let need = fit_candidates.max(RESIDUAL_CANDIDATES);
    let mut distinct: Vec<(i64, Params, Model)> = Vec::new();
    let mut outs: HashSet<[u8; 32]> = HashSet::new();
    let mut next = 0usize;
    while distinct.len() < need && next < ranked.len() {
        let batch = &ranked[next..(next + need - distinct.len()).min(ranked.len())];
        next += batch.len();
        let models: Vec<Model> = batch.iter().map(|b| Model { p: *b, events: scored[b].guess.clone() }).collect();
        let digests = crate::util::parallel_n(models.len(), threads, |k| {
            compress(data, &models[k]).map(|c| crate::util::sha256(&c))
        });
        for ((b, mm), d) in batch.iter().zip(models).zip(digests) {
            if distinct.len() >= need {
                break;
            }
            if outs.insert(d?) {
                distinct.push((-scored[b].neg, *b, mm));
            }
        }
    }
    marks.push(("distinct", std::time::Instant::now()));
    if exhaustive || best >= GIVE_UP {
        let fits: Vec<Params> = distinct.iter().take(fit_candidates).take_while(|t| t.0 != 0).map(|t| t.1).collect();
        // All fitted at once; the first success in rank order wins.
        let results = crate::util::parallel_n(fits.len(), threads, |k| fit(data, target, &fits[k]));
        for r in results {
            tried += 1;
            if let Some(fitted) = r? {
                return Ok(exact(fitted, tried));
            }
        }
    }
    Ok(Deduced { model: None, tried, nearest: distinct.into_iter().take(RESIDUAL_CANDIDATES).map(|t| t.2).collect() })
}
