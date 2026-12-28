//! Compression profiles and Word's tuned zlib: the one place a profile becomes deflate bytes.
//! Clean verifies with it and smudge rebuilds with it.
//!
//! Every generator here hands its output to a `sink` as it is produced; the
//! sink returns false to stop early (a comparison against the original stops
//! at the first block that differs).

use crate::breaks;
use crate::pointer::{BREAK_BLOCK, BREAK_FULL, BREAK_NONE};
use crate::util::{Error, Result, common_prefix};
use crate::zlib::{Deflater, Engine, Z_FINISH, Z_FULL_FLUSH, Z_SYNC_FLUSH};

/// Input is fed to compressors in pieces of this size.
pub const STREAM_CHUNK: usize = 1 << 16;

pub type Sink<'a> = &'a mut dyn FnMut(&[u8]) -> bool;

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
    pub engine: Engine,
    pub level: i32,
    pub memlevel: i32,
    pub wbits: i32,
    pub strategy: i32,
    /// deflateTune(good_length, max_lazy, nice_length, max_chain).
    pub tune: Option<[i32; 4]>,
    pub flush: Flush,
}

impl Profile {
    /// The profile as pointer text: `zlib-6-8-15-0`, `zlib-6-9-15-0+sync`,
    /// `zlib-6-7-15-0+tune8.4.258.32+full`, `ng-6-8-15-0`. One text per
    /// profile: `parse_spec(p.spec()) == p` and the reverse.
    pub fn spec(&self) -> String {
        let mut s = format!(
            "{}-{}-{}-{}-{}",
            if self.engine == Engine::Zlib { "zlib" } else { "ng" },
            self.level,
            self.memlevel,
            self.wbits,
            self.strategy
        );
        if let Some(t) = self.tune {
            s.push_str(&format!("+tune{}.{}.{}.{}", t[0], t[1], t[2], t[3]));
        }
        match self.flush {
            Flush::None => {}
            Flush::Sync => s.push_str("+sync"),
            Flush::Full => s.push_str("+full"),
        }
        s
    }
}

fn canonical_int(t: &str, lo: i64, hi: i64) -> Option<i32> {
    if t.is_empty() || t.len() > 5 || !t.bytes().all(|b| b.is_ascii_digit()) || (t.len() > 1 && t.starts_with('0')) {
        return None;
    }
    let n: i64 = t.parse().ok()?;
    (lo..=hi).contains(&n).then_some(n as i32)
}

/// A profile from its pointer text. Strict: anything `spec()` would not
/// write is refused, so equal profiles always have equal text. A profile the
/// table lists comes back with its name.
pub fn parse_spec(text: &str) -> Option<Profile> {
    let p = parse_spec_unlisted(text)?;
    Some(table().iter().find(|l| same_compressor(l, &p)).copied().unwrap_or(p))
}

fn parse_spec_unlisted(text: &str) -> Option<Profile> {
    let mut plus = text.split('+');
    let base: Vec<&str> = plus.next()?.split('-').collect();
    if base.len() != 5 {
        return None;
    }
    let engine = match base[0] {
        "zlib" => Engine::Zlib,
        "ng" => Engine::Ng,
        _ => return None,
    };
    let mut p = Profile {
        name: "",
        listed_spec: "",
        engine,
        level: canonical_int(base[1], 0, 9)?,
        memlevel: canonical_int(base[2], 1, 9)?,
        wbits: canonical_int(base[3], 9, 15)?,
        strategy: canonical_int(base[4], 0, 4)?,
        tune: None,
        flush: Flush::None,
    };
    let mut next = plus.next();
    if let Some(t) = next.and_then(|x| x.strip_prefix("tune")) {
        let n: Vec<&str> = t.split('.').collect();
        if n.len() != 4 {
            return None;
        }
        // good_length, max_lazy, nice_length, max_chain: within what zlib's
        // own levels use. Beyond that the match search has no early exit
        // and walks the whole window for every byte.
        p.tune = Some([
            canonical_int(n[0], 0, 258)?,
            canonical_int(n[1], 0, 258)?,
            canonical_int(n[2], 1, 258)?,
            canonical_int(n[3], 1, 4096)?,
        ]);
        next = plus.next();
    }
    match next {
        None => {}
        Some("sync") => p.flush = Flush::Sync,
        Some("full") => p.flush = Flush::Full,
        Some(_) => return None,
    }
    if plus.next().is_some() {
        return None;
    }
    Some(p)
}

fn same_compressor(a: &Profile, b: &Profile) -> bool {
    (a.engine, a.level, a.memlevel, a.wbits, a.strategy, a.tune, a.flush)
        == (b.engine, b.level, b.memlevel, b.wbits, b.strategy, b.tune, b.flush)
}

/// The profiles clean tries, built into the binary. Not read from disk at
/// run time: two machines with different tables would write different
/// pointers for the same document.
const TABLE_JSON: &str = include_str!("profiles.json");

fn load_table(text: &str) -> Result<Vec<Profile>> {
    let bad = |what: String| Error(format!("profiles.json: {what}"));
    let doc = crate::json::parse(text)?;
    let list = doc.get("profiles").and_then(|p| p.as_array()).ok_or_else(|| bad("no \"profiles\" list".into()))?;
    let mut out: Vec<Profile> = Vec::new();
    for (n, item) in list.iter().enumerate() {
        let name = item.get("name").and_then(|v| v.as_str()).ok_or_else(|| bad(format!("profile {n} has no name")))?;
        let here = |what: &str| bad(format!("profile {name}: {what}"));
        for k in item.keys() {
            if !["name", "engine", "level", "memlevel", "wbits", "strategy", "tune", "flush", "producers"].contains(&k)
            {
                return Err(here(&format!("unknown key {k}")));
            }
        }
        let int =
            |k: &str| item.get(k).and_then(|v| v.as_int()).ok_or_else(|| here(&format!("{k} must be a whole number")));
        let tune = match item.get("tune") {
            None | Some(crate::json::Json::Null) => String::new(),
            Some(t) => {
                let v: Vec<String> =
                    t.as_array().unwrap_or(&[]).iter().filter_map(|x| x.as_int()).map(|x| x.to_string()).collect();
                if v.len() != 4 {
                    return Err(here("tune must be four whole numbers"));
                }
                format!("+tune{}", v.join("."))
            }
        };
        let flush = match item.get("flush").and_then(|v| v.as_str()) {
            Some("none") => "",
            Some("sync") => "+sync",
            Some("full") => "+full",
            _ => return Err(here("flush must be \"none\", \"sync\" or \"full\"")),
        };
        let engine = item.get("engine").and_then(|v| v.as_str()).ok_or_else(|| here("no engine"))?;
        let text = format!(
            "{engine}-{}-{}-{}-{}{tune}{flush}",
            int("level")?,
            int("memlevel")?,
            int("wbits")?,
            int("strategy")?
        );
        // The same checks a pointer gets, so the table cannot hold what a pointer cannot say.
        let mut p = parse_spec_unlisted(&text).ok_or_else(|| here(&format!("{text} is not a valid profile")))?;
        if out.iter().any(|o| o.name == name) {
            return Err(here("listed twice"));
        }
        if let Some(o) = out.iter().find(|o| same_compressor(o, &p)) {
            return Err(here(&format!("the same compressor as {}", o.name)));
        }
        p.name = Box::leak(name.to_string().into_boxed_str());
        p.listed_spec = Box::leak(text.into_boxed_str());
        out.push(p);
    }
    if out.is_empty() {
        return Err(bad("no profiles".into()));
    }
    Ok(out)
}

/// In this order: it is part of how clean ranks and picks profiles.
pub fn table() -> &'static [Profile] {
    static TABLE: std::sync::OnceLock<Vec<Profile>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| load_table(TABLE_JSON).unwrap_or_else(|e| panic!("{e}")))
}

pub const SYNC_TAIL: &[u8] = b"\x00\x00\xff\xff\x03\x00";

/// Profiles the break fitter may pair with BREAK_BLOCK: plain zlib only.
pub fn fittable(p: &Profile) -> bool {
    p.engine == Engine::Zlib && p.flush == Flush::None && p.tune.is_none() && p.wbits == 15
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Shape {
    Plain,
    Tail,
    Flushes,
}

/// Whether `p` can have produced a stream of this shape.
pub fn accepts(p: &Profile, shape: Shape) -> bool {
    match p.flush {
        Flush::Full => shape != Shape::Plain,
        Flush::Sync => shape == Shape::Tail,
        Flush::None => shape == Shape::Plain,
    }
}

pub fn describe(p: &Profile) -> String {
    if p.name.is_empty() { p.spec() } else { format!("{} ({})", p.spec(), p.name) }
}

// --- generators -------------------------------------------------------------------

/// Runs `step` on a reusable buffer and hands non-empty output to the sink.
struct Emit<'s, 'a> {
    sink: &'s mut Sink<'a>,
    buf: Vec<u8>,
}

impl Emit<'_, '_> {
    fn compress(&mut self, co: &mut Deflater, input: &[u8]) -> Result<bool> {
        self.buf.clear();
        co.compress(input, &mut self.buf)?;
        Ok(self.buf.is_empty() || (self.sink)(&self.buf))
    }
    fn flush(&mut self, co: &mut Deflater, mode: i32) -> Result<bool> {
        self.buf.clear();
        co.flush(mode, &mut self.buf)?;
        Ok(self.buf.is_empty() || (self.sink)(&self.buf))
    }
}

fn deflater(p: &Profile) -> Result<Deflater> {
    let mut co = Deflater::new(p.engine, p.level, p.wbits, p.memlevel, p.strategy)?;
    if let Some(t) = p.tune {
        co.tune(t[0], t[1], t[2], t[3])?;
    }
    Ok(co)
}

fn plain(data: &[u8], p: &Profile, mut sink: Sink) -> Result<bool> {
    let mut co = deflater(p)?;
    let mut e = Emit { sink: &mut sink, buf: Vec::with_capacity(STREAM_CHUNK) };
    for piece in data.chunks(STREAM_CHUNK) {
        if !e.compress(&mut co, piece)? {
            return Ok(false);
        }
    }
    if p.flush == Flush::Sync && !e.flush(&mut co, Z_SYNC_FLUSH)? {
        return Ok(false);
    }
    e.flush(&mut co, Z_FINISH)
}

/// Flush::Full (Word: memLevel 7, deflateTune(8, 4, 258, 32)): a full flush
/// after every piece the part was handed over in, then Z_FINISH.
fn stream_full_flushes(data: &[u8], p: &Profile, flush_offsets: &[u64], mut sink: Sink) -> Result<bool> {
    let mut co = deflater(p)?;
    let mut e = Emit { sink: &mut sink, buf: Vec::with_capacity(STREAM_CHUNK) };
    let n = data.len() as u64;
    let mut prev = 0u64;
    let bounds = flush_offsets.iter().copied().chain(std::iter::once(n));
    for b in bounds {
        let (a, bb) = (prev.min(n) as usize, b.min(n) as usize);
        let piece = if a < bb { &data[a..bb] } else { &[][..] };
        for chunk in piece.chunks(STREAM_CHUNK) {
            if !e.compress(&mut co, chunk)? {
                return Ok(false);
            }
        }
        if !e.flush(&mut co, Z_FULL_FLUSH)? {
            return Ok(false);
        }
        prev = b;
    }
    e.flush(&mut co, Z_FINISH)
}

/// iter_compress_entry: raw deflate for one entry under `p`, replaying `breaks`.
pub fn stream_entry(data: &[u8], p: &Profile, break_kind: u8, brks: &[u64], sink: Sink) -> Result<bool> {
    if p.flush == Flush::Full {
        return stream_full_flushes(data, p, if break_kind == BREAK_FULL { brks } else { &[] }, sink);
    }
    if break_kind == BREAK_FULL && !brks.is_empty() {
        return Err(Error(format!("profile {} has no full flushes to replay", describe(p))));
    }
    if fittable(p) {
        return breaks::stream_with_breaks(
            data,
            if break_kind == BREAK_BLOCK { brks } else { &[] },
            p.level,
            p.memlevel,
            p.strategy,
            sink,
        );
    }
    if !brks.is_empty() && break_kind != BREAK_NONE {
        return Err(Error(format!("profile {} cannot replay block breaks", describe(p))));
    }
    plain(data, p, sink)
}

pub fn compress_entry(data: &[u8], p: &Profile, break_kind: u8, brks: &[u64]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len() / 3 + 64);
    stream_entry(data, p, break_kind, brks, &mut |c| {
        out.extend_from_slice(c);
        true
    })?;
    Ok(out)
}

/// A sink that compares against `target` and stops at the first difference.
pub struct Compare<'t> {
    pub target: &'t [u8],
    pub pos: usize,
    pub diverged: bool,
    /// matching_prefix's answer once the stream stops.
    pub prefix: usize,
}

impl<'t> Compare<'t> {
    pub fn new(target: &'t [u8]) -> Self {
        Compare { target, pos: 0, diverged: false, prefix: 0 }
    }
    pub fn feed(&mut self, c: &[u8]) -> bool {
        let end = (self.pos + c.len()).min(self.target.len());
        let t = &self.target[self.pos.min(end)..end];
        if t != c {
            self.prefix = self.pos + common_prefix(c, t);
            self.diverged = true;
            return false;
        }
        self.pos += c.len();
        self.prefix = self.pos;
        true
    }
    /// stream_matches: every chunk agreed and the stream is exactly target.
    pub fn matches(&self) -> bool {
        !self.diverged && self.pos == self.target.len()
    }
}

/// True when `p` reproduces `target` exactly (stops at the first differing block).
pub fn entry_matches(data: &[u8], target: &[u8], p: &Profile, break_kind: u8, brks: &[u64]) -> Result<bool> {
    let mut cmp = Compare::new(target);
    stream_entry(data, p, break_kind, brks, &mut |c| cmp.feed(c))?;
    Ok(cmp.matches())
}

/// How many leading bytes of `target` the profile reproduces (no breaks).
pub fn matching_prefix(data: &[u8], target: &[u8], p: &Profile) -> Result<usize> {
    let mut cmp = Compare::new(target);
    stream_entry(data, p, BREAK_NONE, &[], &mut |c| cmp.feed(c))?;
    Ok(cmp.prefix)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_loads_and_every_profile_has_one_text() {
        let t = table();
        assert!(t.len() >= 16);
        for p in t {
            assert_eq!(p.spec(), p.listed_spec);
            let back = parse_spec(&p.spec()).unwrap();
            assert_eq!(back, *p, "{}", p.name);
        }
    }

    #[test]
    fn specs_have_one_spelling() {
        for good in [
            "zlib-0-1-9-4",
            "ng-9-9-15-0+sync",
            "zlib-6-7-15-0+tune8.4.258.32+full",
            "zlib-3-5-12-2+tune0.0.1.1",
            "zlib-9-9-15-0+tune258.258.258.4096",
        ] {
            assert_eq!(parse_spec(good).unwrap().spec(), good);
        }
        // tune values past zlib's own (a match search with no early exit)
        for slow in [
            "zlib-9-9-15-0+tune32768.32768.32768.32768",
            "zlib-6-8-15-0+tune8.4.259.32",
            "zlib-6-8-15-0+tune8.4.258.0",
            "zlib-6-8-15-0+tune8.4.258.4097",
            "zlib-6-8-15-0+tune8.259.258.32",
        ] {
            assert!(parse_spec(slow).is_none(), "{slow}");
        }
        for bad in [
            "",
            "zlib",
            "zlib-6-8-15",
            "zlib-6-8-15-0-0",
            "gzip-6-8-15-0",
            "zlib-06-8-15-0",
            "zlib-10-8-15-0",
            "zlib-6-0-15-0",
            "zlib-6-8-16-0",
            "zlib-6-8-8-0",
            "zlib-6-8-15-5",
            "zlib--6-8-15-0",
            "zlib-6-8-15-0+",
            "zlib-6-8-15-0+sync+full",
            "zlib-6-8-15-0+full+tune8.4.258.32",
            "zlib-6-8-15-0+tune8.4.258",
            "zlib-6-8-15-0+tune8.4.258.99999",
            "zlib-6-8-15-0+SYNC",
            "zlib-6-8-15-0 ",
            "python-docx",
            "fallback",
        ] {
            assert!(parse_spec(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_bad_table_is_refused() {
        let one = |body: &str| load_table(&format!("{{\"profiles\": [{body}]}}"));
        let ok = r#"{"name": "a", "engine": "zlib", "level": 6, "memlevel": 8, "wbits": 15, "strategy": 0, "flush": "none"}"#;
        assert!(one(ok).is_ok());
        assert!(one(&format!("{ok}, {ok}")).is_err(), "same name");
        assert!(one(&format!("{ok}, {}", ok.replace("\"a\"", "\"b\""))).is_err(), "same compressor");
        assert!(one(&ok.replace("\"level\": 6", "\"level\": 12")).is_err());
        assert!(one(&ok.replace("\"none\"", "\"sometimes\"")).is_err());
        assert!(one(&ok.replace("\"strategy\"", "\"stratgy\"")).is_err(), "unknown key");
        assert!(one("").is_err());
    }
}
