//! Compression profiles and Word's tuned zlib: the one place a profile becomes deflate bytes.
//! Clean verifies with it and smudge rebuilds with it.
//!
//! Every generator here hands its output to a `sink` as it is produced; the
//! sink returns false to stop early (a comparison against the original stops
//! at the first block that differs).

use std::iter;
use std::sync::OnceLock;

use crate::compression::breaks;
use crate::compression::zlib::{Deflater, Engine, Z_FINISH, Z_FULL_FLUSH, Z_SYNC_FLUSH};
use crate::document::pointer::{BREAK_BLOCK, BREAK_FULL, BREAK_NONE};
use crate::json::{self, Json};
use crate::num::{to_u64, to_usize};
use crate::util::{self, Error, Result, common_prefix};

/// Input is fed to compressors in pieces of this size.
pub const STREAM_CHUNK: usize = 1 << 16;

/// Receives the output piece by piece; returns false to stop.
pub type Sink<'data> = &'data mut dyn FnMut(&[u8]) -> bool;

/// What the compressor does besides compressing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Flush {
    /// Nothing: compress, finish.
    None,
    /// A sync flush before finishing (the stream ends 00 00 ff ff 03 00).
    Sync,
    /// A full flush after every piece the part was handed over in (the
    /// entry's flush= offsets) and one before finishing: desktop Word.
    Full,
}

/// One compressor: everything that decides the bytes it writes. A profile is
/// data; `spec()` is its text in a pointer, `name` only a label for
/// people (profiles.json, logs, `git zippy profiles`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Profile {
    /// From profiles.json; "" for a profile read from a pointer that the
    /// table does not list.
    pub name: &'static str,
    /// `spec()` of a listed profile; "" otherwise.
    pub listed_spec: &'static str,
    /// The library that compresses.
    pub engine: Engine,
    /// How hard it searches for repeats: 0 (stores only) to 9.
    pub level: i32,
    /// How much it collects before it writes a block: 1 to 9.
    pub memlevel: i32,
    /// The window it searches, as a power of two: 9 to 15.
    pub wbits: i32,
    /// zlib's number for how it picks repeats and codes: 0 (the default) to 4.
    pub strategy: i32,
    /// The four numbers of deflateTune, which replace those of the level:
    /// `good_length`, `max_lazy`, `nice_length`, `max_chain`.
    pub tune: Option<[i32; 4]>,
    /// The flushes it adds.
    pub flush: Flush,
}

impl Profile {
    /// The profile as pointer text: `zlib-6-8-15-0`, `zlib-6-9-15-0+sync`,
    /// `zlib-6-7-15-0+tune8.4.258.32+full`, `ng-6-8-15-0`. One text per
    /// profile: `parse_spec(p.spec()) == p` and the reverse.
    pub fn spec(&self) -> String {
        use std::fmt::Write as _;
        let mut text = format!(
            "{}-{}-{}-{}-{}",
            if self.engine == Engine::Zlib { "zlib" } else { "ng" },
            self.level,
            self.memlevel,
            self.wbits,
            self.strategy
        );
        if let Some([good, lazy, nice, chain]) = self.tune {
            util::best_effort(write!(text, "+tune{good}.{lazy}.{nice}.{chain}"));
        }
        match self.flush {
            Flush::None => {}
            Flush::Sync => text.push_str("+sync"),
            Flush::Full => text.push_str("+full"),
        }
        text
    }
}

/// A number from `lo` to `hi`, written without a sign or leading zeros.
fn canonical_int(text: &str, lo: i32, hi: i32) -> Option<i32> {
    if text.is_empty()
        || text.len() > 5
        || !text.bytes().all(|byte| byte.is_ascii_digit())
        || (text.len() > 1 && text.starts_with('0'))
    {
        return None;
    }
    let n: i32 = text.parse().ok()?;
    (lo..=hi).contains(&n).then_some(n)
}

/// A profile from its pointer text. Strict: anything `spec()` would not
/// write is refused, so equal profiles always have equal text. A profile the
/// table lists comes back with its name.
pub fn parse_spec(text: &str) -> Option<Profile> {
    let profile = parse_spec_unlisted(text)?;
    Some(table().iter().find(|listed| same_compressor(listed, &profile)).copied().unwrap_or(profile))
}

/// `parse_spec` without a look at the table: the profile has no name.
fn parse_spec_unlisted(text: &str) -> Option<Profile> {
    let mut plus = text.split('+');
    let base: Vec<&str> = plus.next()?.split('-').collect();
    let &[library, level, memlevel, wbits, strategy] = base.as_slice() else { return None };
    let engine = match library {
        "zlib" => Engine::Zlib,
        "ng" => Engine::Ng,
        _ => return None,
    };
    let mut profile = Profile {
        name: "",
        listed_spec: "",
        engine,
        level: canonical_int(level, 0, 9)?,
        memlevel: canonical_int(memlevel, 1, 9)?,
        wbits: canonical_int(wbits, 9, 15)?,
        strategy: canonical_int(strategy, 0, 4)?,
        tune: None,
        flush: Flush::None,
    };
    let mut next = plus.next();
    if let Some(numbers) = next.and_then(|extra| extra.strip_prefix("tune")) {
        let tune: Vec<&str> = numbers.split('.').collect();
        let &[good, lazy, nice, chain] = tune.as_slice() else { return None };
        // Within what zlib's own levels use. Beyond that the match search has no early exit
        // and walks the whole window for every byte.
        profile.tune = Some([
            canonical_int(good, 0, 258)?,
            canonical_int(lazy, 0, 258)?,
            canonical_int(nice, 1, 258)?,
            canonical_int(chain, 1, 4096)?,
        ]);
        next = plus.next();
    }
    match next {
        None => {}
        Some("sync") => profile.flush = Flush::Sync,
        Some("full") => profile.flush = Flush::Full,
        Some(_) => return None,
    }
    if plus.next().is_some() {
        return None;
    }
    Some(profile)
}

/// Whether both write the same bytes: everything but the name is equal.
fn same_compressor(one: &Profile, other: &Profile) -> bool {
    (one.engine, one.level, one.memlevel, one.wbits, one.strategy, one.tune, one.flush)
        == (other.engine, other.level, other.memlevel, other.wbits, other.strategy, other.tune, other.flush)
}

/// The profiles clean tries, built into the binary. Not read from disk at
/// run time: two machines with different tables would write different
/// pointers for the same document.
const TABLE_JSON: &str = include_str!("profiles.json");

/// The profiles of a profiles.json, or what is wrong with it.
fn load_table(text: &str) -> Result<Vec<Profile>> {
    let bad = |what: String| Error(format!("profiles.json: {what}"));
    let doc = json::parse(text)?;
    let list =
        doc.get("profiles").and_then(|json| json.as_array()).ok_or_else(|| bad("no \"profiles\" list".into()))?;
    let mut out: Vec<Profile> = Vec::new();
    for (n, item) in list.iter().enumerate() {
        let name =
            item.get("name").and_then(|json| json.as_str()).ok_or_else(|| bad(format!("profile {n} has no name")))?;
        let here = |what: &str| bad(format!("profile {name}: {what}"));
        for key in item.keys() {
            if !["name", "engine", "level", "memlevel", "wbits", "strategy", "tune", "flush", "producers"]
                .contains(&key)
            {
                return Err(here(&format!("unknown key {key}")));
            }
        }
        let int = |key: &str| {
            item.get(key).and_then(Json::as_int).ok_or_else(|| here(&format!("{key} must be a whole number")))
        };
        let tune = match item.get("tune") {
            None | Some(Json::Null) => String::new(),
            Some(json) => {
                let numbers: Vec<String> = json
                    .as_array()
                    .unwrap_or(&[])
                    .iter()
                    .filter_map(Json::as_int)
                    .map(|number| number.to_string())
                    .collect();
                if numbers.len() != 4 {
                    return Err(here("tune must be four whole numbers"));
                }
                format!("+tune{}", numbers.join("."))
            }
        };
        let flush = match item.get("flush").and_then(|json| json.as_str()) {
            Some("none") => "",
            Some("sync") => "+sync",
            Some("full") => "+full",
            _ => return Err(here("flush must be \"none\", \"sync\" or \"full\"")),
        };
        let engine = item.get("engine").and_then(|json| json.as_str()).ok_or_else(|| here("no engine"))?;
        let spec = format!(
            "{engine}-{}-{}-{}-{}{tune}{flush}",
            int("level")?,
            int("memlevel")?,
            int("wbits")?,
            int("strategy")?
        );
        // The same checks a pointer gets, so the table cannot hold what a pointer cannot say.
        let mut profile = parse_spec_unlisted(&spec).ok_or_else(|| here(&format!("{spec} is not a valid profile")))?;
        if out.iter().any(|known| known.name == name) {
            return Err(here("listed twice"));
        }
        if let Some(known) = out.iter().find(|known| same_compressor(known, &profile)) {
            return Err(here(&format!("the same compressor as {}", known.name)));
        }
        profile.name = Box::leak(name.to_owned().into_boxed_str());
        profile.listed_spec = Box::leak(spec.into_boxed_str());
        out.push(profile);
    }
    if out.is_empty() {
        return Err(bad("no profiles".into()));
    }
    Ok(out)
}

/// The profiles clean tries. In this order: it is part of how clean ranks and
/// picks profiles.
#[expect(clippy::expect_used, reason = "The file is part of the program, and every test that uses a profile loads it")]
pub fn table() -> &'static [Profile] {
    static TABLE: OnceLock<Vec<Profile>> = OnceLock::new();
    TABLE.get_or_init(|| load_table(TABLE_JSON).expect("the built-in table is valid"))
}

/// How a stream ends that was flushed (`Z_SYNC_FLUSH`) right before `Z_FINISH`.
pub const SYNC_TAIL: &[u8] = b"\x00\x00\xff\xff\x03\x00";

/// Profiles the break fitter may pair with `BREAK_BLOCK`: plain zlib only.
pub fn fittable(profile: &Profile) -> bool {
    profile.engine == Engine::Zlib && profile.flush == Flush::None && profile.tune.is_none() && profile.wbits == 15
}

/// What the flushes in an original stream look like.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Shape {
    /// No empty block, so no sign of a flush.
    Plain,
    /// Empty blocks only at the end: it ends with `SYNC_TAIL`.
    Tail,
    /// Empty blocks in any other place.
    Flushes,
}

/// Whether `profile` can have produced a stream of this shape.
pub fn accepts(profile: &Profile, shape: Shape) -> bool {
    match profile.flush {
        Flush::Full => shape != Shape::Plain,
        Flush::Sync => shape == Shape::Tail,
        Flush::None => shape == Shape::Plain,
    }
}

/// The profile for people: its spec, and its name if it has one.
pub fn describe(profile: &Profile) -> String {
    if profile.name.is_empty() { profile.spec() } else { format!("{} ({})", profile.spec(), profile.name) }
}

// --- generators -------------------------------------------------------------------

/// Runs one step of a compressor on a reusable buffer and hands the output, if
/// any, to the sink. Its methods return false when the sink wants no more.
struct Emit<'sink, 'data> {
    /// Where the output goes.
    sink: &'sink mut Sink<'data>,
    /// The output of one step.
    buf: Vec<u8>,
}

impl Emit<'_, '_> {
    /// Feed `input` to the compressor.
    fn compress(&mut self, co: &mut Deflater, input: &[u8]) -> Result<bool> {
        self.buf.clear();
        co.compress(input, &mut self.buf)?;
        Ok(self.buf.is_empty() || (self.sink)(&self.buf))
    }
    /// Flush the compressor.
    fn flush(&mut self, co: &mut Deflater, mode: i32) -> Result<bool> {
        self.buf.clear();
        co.flush(mode, &mut self.buf)?;
        Ok(self.buf.is_empty() || (self.sink)(&self.buf))
    }
}

/// A fresh compressor with the profile's settings.
fn deflater(profile: &Profile) -> Result<Deflater> {
    let mut co = Deflater::new(profile.engine, profile.level, profile.wbits, profile.memlevel, profile.strategy)?;
    if let Some([good, lazy, nice, chain]) = profile.tune {
        co.tune(good, lazy, nice, chain)?;
    }
    Ok(co)
}

/// `data` compressed without block breaks or full flushes.
fn plain(data: &[u8], profile: &Profile, mut sink: Sink) -> Result<bool> {
    let mut co = deflater(profile)?;
    let mut emit = Emit { sink: &mut sink, buf: Vec::with_capacity(STREAM_CHUNK) };
    for piece in data.chunks(STREAM_CHUNK) {
        if !emit.compress(&mut co, piece)? {
            return Ok(false);
        }
    }
    if profile.flush == Flush::Sync && !emit.flush(&mut co, Z_SYNC_FLUSH)? {
        return Ok(false);
    }
    emit.flush(&mut co, Z_FINISH)
}

/// `Flush::Full` (Word: memLevel 7, deflateTune(8, 4, 258, 32)): a full flush
/// after every piece the part was handed over in, then `Z_FINISH`.
fn stream_full_flushes(data: &[u8], profile: &Profile, flush_offsets: &[u64], mut sink: Sink) -> Result<bool> {
    let mut co = deflater(profile)?;
    let mut emit = Emit { sink: &mut sink, buf: Vec::with_capacity(STREAM_CHUNK) };
    let n = to_u64(data.len());
    let mut prev = 0_u64;
    let bounds = flush_offsets.iter().copied().chain(iter::once(n));
    for bound in bounds {
        // nothing when the offsets go back or past the end
        let piece = data.get(to_usize(prev)..to_usize(bound.min(n))).unwrap_or_default();
        for chunk in piece.chunks(STREAM_CHUNK) {
            if !emit.compress(&mut co, chunk)? {
                return Ok(false);
            }
        }
        if !emit.flush(&mut co, Z_FULL_FLUSH)? {
            return Ok(false);
        }
        prev = bound;
    }
    emit.flush(&mut co, Z_FINISH)
}

/// Raw deflate for one entry under `profile`, replaying the block breaks or
/// full flushes at `brks`. False when the sink stopped it.
pub fn stream_entry(data: &[u8], profile: &Profile, break_kind: u8, brks: &[u64], sink: Sink) -> Result<bool> {
    if profile.flush == Flush::Full {
        return stream_full_flushes(data, profile, if break_kind == BREAK_FULL { brks } else { &[] }, sink);
    }
    if break_kind == BREAK_FULL && !brks.is_empty() {
        return Err(Error(format!("profile {} has no full flushes to replay", describe(profile))));
    }
    if fittable(profile) {
        return breaks::stream_with_breaks(
            data,
            if break_kind == BREAK_BLOCK { brks } else { &[] },
            profile.level,
            profile.memlevel,
            profile.strategy,
            sink,
        );
    }
    if !brks.is_empty() && break_kind != BREAK_NONE {
        return Err(Error(format!("profile {} cannot replay block breaks", describe(profile))));
    }
    plain(data, profile, sink)
}

/// `stream_entry` into memory.
pub fn compress_entry(data: &[u8], profile: &Profile, break_kind: u8, brks: &[u64]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len() / 3 + 64);
    stream_entry(data, profile, break_kind, brks, &mut |bytes| {
        out.extend_from_slice(bytes);
        true
    })?;
    Ok(out)
}

/// A sink that compares against `target` and stops at the first difference.
pub struct Compare<'target> {
    /// The bytes the stream should have.
    pub target: &'target [u8],
    /// How many bytes agreed so far; never more than `target` has.
    pub pos: usize,
    /// A difference was found.
    pub diverged: bool,
    /// `matching_prefix`'s answer once the stream stops.
    pub prefix: usize,
}

impl<'target> Compare<'target> {
    /// A comparison that has seen nothing yet.
    pub fn new(target: &'target [u8]) -> Self {
        Compare { target, pos: 0, diverged: false, prefix: 0 }
    }
    /// Compare the next bytes of the stream; false when they differ.
    pub fn feed(&mut self, bytes: &[u8]) -> bool {
        let (_, wanted) = self.target.split_at(self.pos);
        if !wanted.starts_with(bytes) {
            self.prefix = self.pos + common_prefix(bytes, wanted);
            self.diverged = true;
            return false;
        }
        self.pos += bytes.len();
        self.prefix = self.pos;
        true
    }
    /// Whether every piece agreed and the stream is exactly `target`.
    pub fn matches(&self) -> bool {
        !self.diverged && self.pos == self.target.len()
    }
}

/// True when `profile` reproduces `target` exactly (stops at the first differing block).
pub fn entry_matches(data: &[u8], target: &[u8], profile: &Profile, break_kind: u8, brks: &[u64]) -> Result<bool> {
    let mut cmp = Compare::new(target);
    stream_entry(data, profile, break_kind, brks, &mut |bytes| cmp.feed(bytes))?;
    Ok(cmp.matches())
}

/// How many leading bytes of `target` the profile reproduces (no breaks).
pub fn matching_prefix(data: &[u8], target: &[u8], profile: &Profile) -> Result<usize> {
    let mut cmp = Compare::new(target);
    stream_entry(data, profile, BREAK_NONE, &[], &mut |bytes| cmp.feed(bytes))?;
    Ok(cmp.prefix)
}

#[cfg(test)]
mod tests;
