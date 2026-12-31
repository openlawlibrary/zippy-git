//! What a compressor is started with and told while it runs, and the text a
//! pointer has for it.

use std::fmt;

/// The library that compresses. The two write different bytes for the same settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Engine {
    /// zlib (libz-sys).
    Zlib,
    /// zlib-ng 2.2 (as in Python's `zlib_ng` module).
    Ng,
}

/// The settings of a compressor. Its text in a pointer is
/// `<engine>-<level>-<memLevel>-<windowBits>-<strategy>`, as in `zlib-6-8-15-0`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Settings {
    /// The library.
    pub engine: Engine,
    /// How hard it searches for repeats: 0 (stores only) to 9.
    pub level: i32,
    /// How much it collects before it writes a block: 1 to 9.
    pub memlevel: i32,
    /// The window it searches, as a power of two: 9 to 15.
    pub wbits: i32,
    /// zlib's number for how it picks repeats and codes: 0 (the default) to 4.
    pub strategy: i32,
}

impl fmt::Display for Settings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let engine = match self.engine {
            Engine::Zlib => "zlib",
            Engine::Ng => "ng",
        };
        write!(f, "{engine}-{}-{}-{}-{}", self.level, self.memlevel, self.wbits, self.strategy)
    }
}

impl Settings {
    /// Settings from their pointer text. Strict: anything `Display` would not
    /// write is refused, so equal settings always have equal text.
    pub fn parse(text: &str) -> Option<Settings> {
        let fields: Vec<&str> = text.split('-').collect();
        let &[library, level, memlevel, wbits, strategy] = fields.as_slice() else { return None };
        let engine = match library {
            "zlib" => Engine::Zlib,
            "ng" => Engine::Ng,
            _ => return None,
        };
        Some(Settings {
            engine,
            level: canonical_int(level, 0, 9)?,
            memlevel: canonical_int(memlevel, 1, 9)?,
            wbits: canonical_int(wbits, 9, 15)?,
            strategy: canonical_int(strategy, 0, 4)?,
        })
    }
}

/// A number from `lo` to `hi`, written without a sign or leading zeros.
pub fn canonical_int(text: &str, lo: i32, hi: i32) -> Option<i32> {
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

/// A flush in the middle of a stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FlushMode {
    /// End the block, add nothing: `B` in a pointer.
    Block,
    /// Write everything out, then an empty block of fixed codes: `P`.
    Partial,
    /// Write everything out, then an empty stored block (00 00 ff ff): `S`.
    Sync,
    /// Like `Sync`, and later data does not refer back past it: `F`.
    Full,
}

impl FlushMode {
    /// The flush a letter in a pointer stands for.
    fn from_letter(letter: u8) -> Option<FlushMode> {
        match letter {
            b'B' => Some(FlushMode::Block),
            b'P' => Some(FlushMode::Partial),
            b'S' => Some(FlushMode::Sync),
            b'F' => Some(FlushMode::Full),
            _ => None,
        }
    }

    /// Its letter in a pointer.
    fn letter(self) -> char {
        match self {
            FlushMode::Block => 'B',
            FlushMode::Partial => 'P',
            FlushMode::Sync => 'S',
            FlushMode::Full => 'F',
        }
    }
}

/// The flushes at one place of the data.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Event {
    /// The place, as an offset in the plain bytes.
    pub at: u64,
    /// The flushes, in the order they are made; never empty.
    pub modes: Vec<FlushMode>,
}

/// A compressor and what it was told while it ran: all it takes to write a stream again.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Model {
    /// The compressor's settings.
    pub settings: Settings,
    /// Its flushes, by offset, each larger than the one before.
    pub events: Vec<Event>,
}

impl Model {
    /// A compressor that never flushes before the end.
    pub fn bare(settings: Settings) -> Model {
        Model { settings, events: Vec::new() }
    }

    /// The flushes as `events=` has them in a pointer: gaps, not offsets.
    pub fn events_text(&self) -> String {
        let mut out = Vec::with_capacity(self.events.len());
        let mut before = 0_u64;
        for event in &self.events {
            let letters: String = event.modes.iter().map(|mode| mode.letter()).collect();
            out.push(format!("{}{letters}", event.at - before));
            before = event.at;
        }
        out.join(",")
    }
}

/// Events from pointer text, (0|[1-9][0-9]*)[BPSF]+(,[1-9][0-9]*[BPSF]+)*:
/// gaps become offsets.
pub fn parse_events(text: &str) -> Option<Vec<Event>> {
    let mut out = Vec::new();
    let mut at = 0_u64;
    for (n, item) in text.split(',').enumerate() {
        let (digits, letters) = item.split_at(item.bytes().take_while(u8::is_ascii_digit).count());
        if letters.is_empty() || (digits.starts_with('0') && digits != "0") {
            return None;
        }
        let modes: Vec<FlushMode> = letters.bytes().map(FlushMode::from_letter).collect::<Option<_>>()?;
        let gap: u64 = digits.parse().ok().filter(|&gap| gap > 0 || n == 0)?;
        at = at.checked_add(gap)?;
        out.push(Event { at, modes });
    }
    Some(out)
}

#[cfg(test)]
mod tests;
