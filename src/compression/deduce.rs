//! Work out how a deflate stream was compressed, from the stream
//! itself. A Model (engine, level, memLevel, windowBits, strategy, events)
//! rebuilds the stream from the plain part alone.
//!
//! Determinism: the search order, tie-breaks and the `CPython` / `zlib_ng`
//! buffer behaviour are part of what a pointer means: changing any of them
//! gives the same part another pointer.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{self, AtomicUsize};
use std::time::{Duration, Instant};

use crate::compression::blocks::BlockEnds;
use crate::compression::candidates::candidates;
use crate::compression::fit::fit;
use crate::compression::patch::make_patch;
use crate::compression::settings::{Engine, Event, FlushMode, Model, Settings};
use crate::compression::stream::{Compare, compress, run};
use crate::compression::zlib::Deflater;
use crate::log::{self, Level};
use crate::num::{to_i64, to_u64};
use crate::threads;
use crate::util::{self, Result, common_prefix};

/// Input piece size while scoring (a wrong candidate stops sooner).
const SCORE_CHUNK: usize = 4096;

/// How many of the best candidates are fitted with flushes after the search.
const FIT_CANDIDATES: usize = 6;
/// How many of the closest models are tried for the smallest residual.
const RESIDUAL_CANDIDATES: usize = 8;
/// How many of the best settings are tried again with smaller windows.
const COARSE_KEEP: usize = 4;
/// Fewer matching bytes than this from the best candidate: a closer search is not worth it.
const GIVE_UP: i64 = 32;

/// How many leading bytes of `target` the model's parameters reproduce.
fn score_model(data: &[u8], target: &[u8], model: &Model) -> Result<usize> {
    let mut deflater = Deflater::new(&model.settings)?;
    let mut compared = Compare::new(target);
    if !run(&mut deflater, data, &model.events, SCORE_CHUNK, &mut |bytes| compared.feed(bytes))? {
        return Ok(compared.prefix);
    }
    let (_, rest) = target.split_at(compared.pos);
    let mut other = deflater.try_clone()?;
    let mut end = Vec::new();
    deflater.finish(&mut end)?;
    if end == rest {
        return Ok(target.len());
    }
    // the original may have flushed here first: its last data block is not marked as final then
    let mut flushed = Vec::new();
    other.flush(FlushMode::Sync, &mut flushed)?;
    Ok(compared.pos + common_prefix(&end, rest).max(common_prefix(&flushed, rest)))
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
    [Model::bare(Settings { engine: Engine::Zlib, level: 0, memlevel: 8, wbits: 15, strategy: 0 })]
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
    Score(i64, Vec<Event>),
}

/// One bare model scored with every event guess.
fn score_bare(data: &[u8], target: &[u8], guesses: &[Vec<Event>], bare: Settings) -> Outcome {
    let mut got: i64 = -1;
    let mut guess: Vec<Event> = Vec::new();
    for events in guesses {
        let model = Model { settings: bare, events: events.clone() };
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
    bare: Settings,
    /// The event guess that matched furthest.
    guess: Vec<Event>,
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
        rank: grid.iter().enumerate().map(|(i, settings)| (*settings, to_i64(i))).collect(),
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
fn event_guesses(data: &[u8], target: &[u8]) -> Vec<Vec<Event>> {
    let mut points: Vec<(u64, usize)> = Vec::new();
    if let Ok(blocks) = BlockEnds::scan(target, to_u64(data.len())) {
        points.extend(blocks.empty_inside().into_iter().filter(|point| point.1 <= 3));
    }
    if points.is_empty() {
        return vec![Vec::new()];
    }
    [FlushMode::Sync, FlushMode::Full]
        .map(|mode| points.iter().map(|&(at, count)| Event { at, modes: vec![mode; count] }).collect())
        .into()
}

/// The search for one stream, and what it has found out so far.
struct Search<'data> {
    /// The plain part.
    data: &'data [u8],
    /// The stream to reproduce.
    target: &'data [u8],
    /// The flushes every candidate is scored with.
    guesses: Vec<Vec<Event>>,
    /// Each candidate's place in the search order.
    rank: HashMap<Settings, i64>,
    /// The parameters scored so far; none of them was exact.
    scored: HashMap<Settings, Scored>,
    /// How many scores and fits there were.
    tried: usize,
    /// Threads for the parallel steps.
    threads: usize,
}

impl Search<'_> {
    /// The exact model, or else the closest ones: hints first, then every
    /// candidate with a full window, smaller windows for the best of them, and
    /// a fit of the best ones.
    fn steps(&mut self, grid: &[Settings], hints: &[Model], marks: &mut Marks) -> Result<(Option<Model>, Vec<Model>)> {
        marks.push(("structure", Instant::now()));
        if let Some(model) = self.try_hints(hints)? {
            return Ok((Some(model), Vec::new()));
        }
        marks.push(("hints", Instant::now()));
        let stage1: Vec<Settings> = grid.iter().copied().filter(|settings| settings.wbits == 15).collect();
        if let Some(model) = self.run(&stage1) {
            return Ok((Some(model), Vec::new()));
        }
        marks.push(("stage1", Instant::now()));
        let promising = self.scored.values().any(|entry| -entry.neg >= GIVE_UP);
        if promising {
            let families = self.best_families();
            let stage2: Vec<Settings> =
                grid.iter().copied().filter(|settings| families.contains(&family(settings))).collect();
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
            if let Entry::Vacant(slot) = self.scored.entry(hint.settings) {
                self.tried += 1;
                match score_bare(self.data, self.target, &self.guesses, hint.settings) {
                    Outcome::Exact(model) => return Ok(Some(model)),
                    Outcome::Score(got, guess) => {
                        slot.insert(Scored { neg: -got, order: -count + to_i64(i), bare: hint.settings, guess });
                    }
                }
            }
            if let Some(fitted) = fit(self.data, self.target, &hint.settings)? {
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
    fn run(&mut self, list: &[Settings]) -> Option<Model> {
        let mut seen: HashSet<Settings> = HashSet::new();
        let todo: Vec<Settings> = list
            .iter()
            .copied()
            .filter(|settings| !self.scored.contains_key(settings) && seen.insert(*settings))
            .collect();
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
    fn best_families(&self) -> Vec<Settings> {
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
                batch.iter().map(|entry| Model { settings: entry.bare, events: entry.guess.clone() }).collect();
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
        let fits: Vec<Settings> = distinct
            .iter()
            .take(FIT_CANDIDATES)
            .take_while(|candidate| candidate.0 != 0)
            .map(|candidate| candidate.1.settings)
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

/// The settings without the window size: with the same one in its place.
fn family(settings: &Settings) -> Settings {
    Settings { wbits: 15, ..*settings }
}

#[cfg(test)]
mod tests;
