//! Compression profiles and Word's tuned zlib: the one place a profile becomes deflate bytes.
//! Clean verifies with it and smudge rebuilds with it.

use std::fmt;
use std::sync::OnceLock;

use crate::compression::breaks::Breaks;
use crate::compression::settings::{Engine, Event, FlushMode, Settings, canonical_int};
use crate::compression::stream::{Compare, Sink, stream, stream_to_vec};
use crate::compression::zlib::Deflater;
use crate::json::{self, Json};
use crate::num::to_u64;
use crate::util::{Error, Result};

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
/// data; `Display` gives its text in a pointer, `name` only a label for
/// people (profiles.json, logs, `git zippy profiles`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Profile {
    /// From profiles.json; "" for a profile read from a pointer that the
    /// table does not list.
    pub name: &'static str,
    /// What its compressor is started with.
    pub settings: Settings,
    /// The four numbers of deflateTune, which replace those of the level:
    /// `good_length`, `max_lazy`, `nice_length`, `max_chain`.
    pub tune: Option<[i32; 4]>,
    /// The flushes it adds.
    pub flush: Flush,
}

/// The profile as pointer text: `zlib-6-8-15-0`, `zlib-6-9-15-0+sync`,
/// `zlib-6-7-15-0+tune8.4.258.32+full`, `ng-6-8-15-0`. One text per
/// profile: `parse_spec` of the text gives the profile, and the reverse.
impl fmt::Display for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.settings.fmt(f)?;
        if let Some([good, lazy, nice, chain]) = self.tune {
            write!(f, "+tune{good}.{lazy}.{nice}.{chain}")?;
        }
        f.write_str(match self.flush {
            Flush::None => "",
            Flush::Sync => "+sync",
            Flush::Full => "+full",
        })
    }
}

/// A profile from its pointer text. Strict: anything `Display` would not
/// write is refused, so equal profiles always have equal text. A profile the
/// table lists comes back with its name.
pub fn parse_spec(text: &str) -> Option<Profile> {
    let profile = parse_spec_unlisted(text)?;
    Some(table().iter().find(|listed| same_compressor(listed, &profile)).copied().unwrap_or(profile))
}

/// `parse_spec` without a look at the table: the profile has no name.
fn parse_spec_unlisted(text: &str) -> Option<Profile> {
    let mut plus = text.split('+');
    let settings = Settings::parse(plus.next()?)?;
    let mut profile = Profile { name: "", settings, tune: None, flush: Flush::None };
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
    (one.settings, one.tune, one.flush) == (other.settings, other.tune, other.flush)
}

/// The profiles clean tries, built into the binary. Not read from disk at
/// run time: two machines with different tables would write different
/// pointers for the same document.
const TABLE_JSON: &str = include_str!("profiles.json");

/// The profiles of a profiles.json, or what is wrong with it.
fn load_table(text: &str) -> Result<Vec<Profile>> {
    let bad = |what: String| Error::new(format!("profiles.json: {what}"));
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

/// How a stream ends that had a sync flush right before its end.
pub const SYNC_TAIL: &[u8] = b"\x00\x00\xff\xff\x03\x00";

/// Profiles the break fitter may pair with `Breaks::BlockEnds`: plain zlib only.
pub fn fittable(profile: &Profile) -> bool {
    profile.settings.engine == Engine::Zlib
        && profile.settings.wbits == 15
        && profile.flush == Flush::None
        && profile.tune.is_none()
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
    if profile.name.is_empty() { profile.to_string() } else { format!("{profile} ({})", profile.name) }
}

/// A fresh compressor with the profile's settings.
fn deflater(profile: &Profile) -> Result<Deflater> {
    let mut deflater = Deflater::new(&profile.settings)?;
    if let Some(tune) = profile.tune {
        deflater.tune(tune)?;
    }
    Ok(deflater)
}

/// The flushes that `profile` makes in a part of `unpacked` bytes that was
/// interrupted at `breaks`. An error when it cannot have been.
fn events(profile: &Profile, breaks: &Breaks, unpacked: u64) -> Result<Vec<Event>> {
    let each = |offsets: &[u64], mode| offsets.iter().map(|&at| Event { at, modes: vec![mode] }).collect::<Vec<_>>();
    match (profile.flush, breaks) {
        (Flush::None, Breaks::None) => Ok(Vec::new()),
        // a block that ends with the data needs no cut
        (Flush::None, Breaks::BlockEnds(offsets)) if fittable(profile) => {
            let mut cuts = each(offsets, FlushMode::Block);
            cuts.retain(|cut| cut.at != unpacked);
            Ok(cuts)
        }
        (Flush::Sync, Breaks::None) => Ok(each(&[unpacked], FlushMode::Sync)),
        // Word flushes after every piece the part was handed over in, the last one too
        (Flush::Full, Breaks::None) => Ok(each(&[unpacked], FlushMode::Full)),
        (Flush::Full, Breaks::FullFlushes(offsets)) => {
            let mut all = each(offsets, FlushMode::Full);
            all.extend(each(&[unpacked], FlushMode::Full));
            Ok(all)
        }
        (_, Breaks::FullFlushes(_)) => {
            Err(Error::new(format!("profile {} has no full flushes to replay", describe(profile))))
        }
        (_, Breaks::BlockEnds(_)) => {
            Err(Error::new(format!("profile {} cannot replay block breaks", describe(profile))))
        }
    }
}

/// Raw deflate for one entry under `profile`, replaying `breaks`. False when
/// the sink stopped it.
fn stream_entry(data: &[u8], profile: &Profile, breaks: &Breaks, sink: Sink) -> Result<bool> {
    stream(deflater(profile)?, data, &events(profile, breaks, to_u64(data.len()))?, sink)
}

/// The whole stream in memory.
pub fn compress_entry(data: &[u8], profile: &Profile, breaks: &Breaks) -> Result<Vec<u8>> {
    stream_to_vec(deflater(profile)?, data, &events(profile, breaks, to_u64(data.len()))?)
}

/// True when `profile` reproduces `target` exactly (stops at the first differing block).
pub fn entry_matches(data: &[u8], target: &[u8], profile: &Profile, breaks: &Breaks) -> Result<bool> {
    let mut cmp = Compare::new(target);
    stream_entry(data, profile, breaks, &mut |bytes| cmp.feed(bytes))?;
    Ok(cmp.matches())
}

/// How many leading bytes of `target` the profile reproduces (no breaks).
pub fn matching_prefix(data: &[u8], target: &[u8], profile: &Profile) -> Result<usize> {
    let mut cmp = Compare::new(target);
    stream_entry(data, profile, &Breaks::None, &mut |bytes| cmp.feed(bytes))?;
    Ok(cmp.prefix)
}

#[cfg(test)]
mod tests;
