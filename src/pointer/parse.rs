//! Reading a pointer. Everything in it is checked, because anybody can write one.

use std::collections::HashSet;
use std::sync::LazyLock;

use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use base64::{Engine as _, alphabet};
use git2::Oid;

use crate::compression::breaks::Breaks;
use crate::compression::profiles::{self, Profile};
use crate::compression::settings::{self, Event, Model, Settings};
use crate::git;
use crate::limits;
use crate::num::{to_u16, to_u32};
use crate::pointer::{
    Cd, DataDescriptor, Entry, FIELD_KEYS, Lfh, MainProfile, OLDEST_MAJOR, POINTER_MAGIC, Pointer, Recipe, VERSION,
    format_version, is_safe, perr,
};
use crate::text;
use crate::util::{Error, ErrorKind, Result};

/// A number as the format writes it, digits without a leading zero. One too
/// large for 64 bits becomes the largest: as a version it is simply "newer".
fn parse_uint_str(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) || (text.len() > 1 && text.starts_with('0')) {
        return None;
    }
    Some(text.parse::<u64>().unwrap_or(u64::MAX))
}

/// Major and minor version from the VERSION line.
pub fn parse_version(text: &str) -> Result<(u64, u64)> {
    let bad = || perr(format!("malformed pointer version {}", text::quoted(text)));
    let (major, minor) = text.split_once('.').ok_or_else(bad)?;
    Ok((parse_uint_str(major).ok_or_else(bad)?, parse_uint_str(minor).ok_or_else(bad)?))
}

/// An error that says what to do, unless this build reads the version.
pub fn check_version(version: (u64, u64)) -> Result<()> {
    if version.0 > VERSION.0 {
        return Err(perr(format!(
            "pointer format {} is newer than this extension understands ({}); update the extension",
            format_version(version),
            format_version(VERSION)
        )));
    }
    if version.0 < OLDEST_MAJOR {
        return Err(perr(format!(
            "pointer format {} was never released; re-add the document with this extension (git add --renormalize)",
            format_version(version)
        )));
    }
    Ok(())
}

/// The byte two hex digits stand for; `ten` is the digit for 10, `a` or `A`.
fn hex_pair(digits: [u8; 2], ten: u8) -> Option<u8> {
    let [high, low] = digits.map(|digit| match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        _ if (ten..ten + 6).contains(&digit) => Some(digit - ten + 10),
        _ => None,
    });
    Some((high? << 4) | low?)
}

/// The inverse of `encode_name`.
pub fn decode_name(text: &str) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        if byte == b'%' {
            let escaped = after.split_first_chunk().and_then(|(digits, next)| Some((hex_pair(*digits, b'A')?, next)));
            let Some((value, next)) = escaped else {
                return Err(perr(format!("bad escape in entry name {}", text::quoted(text))));
            };
            out.push(value);
            rest = next;
        } else if is_safe(byte) {
            out.push(byte);
            rest = after;
        } else {
            return Err(perr(format!("unescaped character in entry name {}", text::quoted(text))));
        }
    }
    if out.is_empty() {
        return Err(perr("empty entry name"));
    }
    Ok(out)
}

/// The longest byte field a zip header can hold (extra fields and comments
/// have 16-bit lengths). Also what keeps a few characters of `(N)` in a
/// hostile pointer from asking for gigabytes.
pub const MAX_FIELD_BYTES: usize = 0xFFFF;

/// The inverse of `encode_bytes`.
pub fn decode_bytes(text: &str) -> Result<Vec<u8>> {
    let bad = || perr(format!("bad byte string {}", text::quoted(text)));
    let too_long = || perr(format!("byte string longer than {MAX_FIELD_BYTES} bytes"));
    let mut out = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(run) = rest.strip_prefix('(') {
            let (digits, after) = run.split_once(')').ok_or_else(bad)?;
            if digits.is_empty() || digits.starts_with('0') || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(bad());
            }
            let zeros: usize = digits.parse().map_err(|_err| bad())?;
            if zeros > MAX_FIELD_BYTES - out.len() {
                return Err(too_long());
            }
            out.resize(out.len() + zeros, 0);
            rest = after;
        } else {
            let pair = rest.as_bytes().first_chunk().and_then(|digits| hex_pair(*digits, b'a'));
            let (Some(byte), Some(after)) = (pair, rest.get(2..)) else {
                return Err(bad());
            };
            if out.len() >= MAX_FIELD_BYTES {
                return Err(too_long());
            }
            out.push(byte);
            rest = after;
        }
    }
    Ok(out)
}

/// The inverse of `encode_gaps`: offsets, each larger than the one before.
pub fn decode_gaps(text: &str) -> Result<Vec<u64>> {
    let bad = || perr(format!("bad break list {}", text::quoted(text)));
    let mut total = 0_u64;
    let mut out = Vec::new();
    for gap in text.split(',') {
        if gap.is_empty() || gap.starts_with('0') || !gap.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(bad());
        }
        total = total.checked_add(gap.parse::<u64>().map_err(|_err| bad())?).ok_or_else(bad)?;
        out.push(total);
    }
    Ok(out)
}

/// A header value of 16 or 32 bits.
fn parse_uint(text: &str, bits: u32) -> Result<u64> {
    let number = parse_uint_str(text).filter(|&value| value < (1_u64 << bits));
    number.ok_or_else(|| perr(format!("bad {bits}-bit value {}", text::quoted(text))))
}

/// Base64 that must have its padding, but whose unused last bits may be set.
static B64_LENIENT: LazyLock<GeneralPurpose> = LazyLock::new(|| {
    GeneralPurpose::new(
        &alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(DecodePaddingMode::RequireCanonical),
    )
});

/// The inverse of `encode_b64`.
pub fn decode_b64(text: &str) -> Result<Vec<u8>> {
    B64_LENIENT.decode(text.as_bytes()).map_err(|err| perr(format!("bad base64 value: {err}")))
}

/// The profile a PROFILE line or profile= describes. The error is for what is
/// not a description this build can run: a name (pointers from before 1.0 was
/// final) or a newer build's.
fn known_profile(text: &str) -> Result<Profile> {
    profiles::parse_spec(text).ok_or_else(|| Error {
        message: format!(
            "pointer of another format: its compression profile {} is not a description this build can read",
            text::quoted(text)
        ),
        kind: ErrorKind::OtherFormat,
    })
}

/// What the PROFILE line says.
pub fn parse_main_profile(text: &str) -> Result<MainProfile> {
    match text {
        "original" => Ok(MainProfile::Original),
        "fallback" => Ok(MainProfile::Fallback),
        _ => known_profile(text).map(MainProfile::Known),
    }
}

/// A tool and its version: `[a-z0-9][a-z0-9.+-]*/[0-9A-Za-z][0-9A-Za-z.+-]*`.
fn valid_fallback(text: &str) -> bool {
    let word = |part: &str, first: fn(u8) -> bool| {
        part.bytes().next().is_some_and(first) && part.bytes().all(|byte| first(byte) || b".+-".contains(&byte))
    };
    text.split_once('/').is_some_and(|(name, version)| {
        word(name, |byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
            && word(version, |byte| byte.is_ascii_alphanumeric())
    })
}

/// The id of a git tree, 40 hex digits: SHA-1 repositories only, since the
/// container and libgit2 here know no other.
fn parse_tree(text: &str) -> Option<Oid> {
    git::full_oid(text).filter(|_| !text.bytes().any(|byte| byte.is_ascii_uppercase()))
}

/// A SHA-256 as 64 lowercase hex digits.
fn valid_hash(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The header fields of one entry, or of the DEFAULTS line. Each has the name
/// the pointer gives it; `Lfh` and `Cd` say what it is.
#[derive(Clone, Default)]
struct Fields {
    /// `Lfh::version_needed`
    ver: u16,
    /// `Lfh::flags`
    flags: u16,
    /// `Lfh::method`
    method: u16,
    /// `Lfh::dos_time`
    time: u16,
    /// `Lfh::dos_date`
    date: u16,
    /// `Cd::version_made_by`
    made: u16,
    /// `Cd::version_needed`
    cdver: u16,
    /// `Cd::dos_time`
    cdtime: u16,
    /// `Cd::dos_date`
    cddate: u16,
    /// `Cd::internal_attr`
    iattr: u16,
    /// `Cd::external_attr`
    eattr: u32,
    /// `Entry::descriptor`: 0 none, 1 without signature, 2 with it
    dd: DataDescriptor,
    /// `Lfh::extra`
    lextra: Vec<u8>,
    /// `Cd::extra`
    cextra: Vec<u8>,
    /// `Cd::comment`
    comment: Vec<u8>,
}

/// Puts one header field into `fields`; false when `key` is no header field.
fn decode_field(fields: &mut Fields, key: &str, value: &str) -> Result<bool> {
    match key {
        "ver" => fields.ver = to_u16(parse_uint(value, 16)?),
        "flags" => fields.flags = to_u16(parse_uint(value, 16)?),
        "method" => fields.method = to_u16(parse_uint(value, 16)?),
        "time" => fields.time = to_u16(parse_uint(value, 16)?),
        "date" => fields.date = to_u16(parse_uint(value, 16)?),
        "made" => fields.made = to_u16(parse_uint(value, 16)?),
        "cdver" => fields.cdver = to_u16(parse_uint(value, 16)?),
        "cdtime" => fields.cdtime = to_u16(parse_uint(value, 16)?),
        "cddate" => fields.cddate = to_u16(parse_uint(value, 16)?),
        "iattr" => fields.iattr = to_u16(parse_uint(value, 16)?),
        "eattr" => fields.eattr = to_u32(parse_uint(value, 32)?),
        "dd" => {
            fields.dd = match parse_uint(value, 16)? {
                0 => DataDescriptor::None,
                1 => DataDescriptor::Bare,
                2 => DataDescriptor::Signed,
                number => return Err(perr(format!("bad dd value {number}"))),
            };
        }
        "lextra" => fields.lextra = decode_bytes(value)?,
        "cextra" => fields.cextra = decode_bytes(value)?,
        "comment" => fields.comment = decode_bytes(value)?,
        _ => return Ok(false),
    }
    Ok(true)
}

/// The entry these header fields and this way of rebuilding describe.
fn new_entry(name_raw: Vec<u8>, fields: Fields, recipe: Recipe, part: Option<usize>) -> Entry {
    Entry {
        name: text::decode_zip_name(&name_raw, fields.flags),
        is_dir: name_raw.ends_with(b"/"),
        name_raw,
        lfh: Lfh {
            version_needed: fields.ver,
            flags: fields.flags,
            method: fields.method,
            dos_time: fields.time,
            dos_date: fields.date,
            extra: fields.lextra,
        },
        cd: Cd {
            version_made_by: fields.made,
            version_needed: fields.cdver,
            dos_time: fields.cdtime,
            dos_date: fields.cddate,
            internal_attr: fields.iattr,
            external_attr: fields.eattr,
            extra: fields.cextra,
            comment: fields.comment,
        },
        descriptor: fields.dd,
        recipe,
        part,
    }
}

/// The error for an item that is not `key=value`, or whose key came before.
fn bad_item(line: &str, n: usize, item: &str) -> Error {
    perr(format!("line {n}: bad {line} item {}", text::quoted(item)))
}

/// The items of an ENTRY line that say how to rebuild the data, as they come.
/// `recipe` checks what they say together.
#[derive(Default)]
struct RecipeItems {
    /// `flush=` or `breaks=`
    breaks: Option<Breaks>,
    /// `preflate=`
    preflate: Option<Vec<u8>>,
    /// `profile=`
    profile: Option<Profile>,
    /// `deflate=`
    deflate: Option<Settings>,
    /// `events=`
    events: Option<Vec<Event>>,
    /// `residual=1`
    residual: bool,
    /// `part=`
    part: Option<usize>,
    /// `opaque=1`
    opaque: bool,
}

impl RecipeItems {
    /// The recipe on line `n`, or an error when its items contradict each other.
    fn recipe(self, n: usize) -> Result<Recipe> {
        let (preflate, deflate, opaque) = (self.preflate.is_some(), self.deflate.is_some(), self.opaque);
        let ways = [preflate, self.breaks.is_some(), deflate, opaque];
        if ways.into_iter().filter(|&given| given).count() > 1 {
            return Err(perr(format!("line {n}: more than one of flush/breaks, preflate, deflate, opaque")));
        }
        if self.profile.is_some() && (preflate || deflate || opaque) {
            return Err(perr(format!("line {n}: profile with preflate, deflate or opaque")));
        }
        if !deflate && (self.events.is_some() || self.residual) {
            return Err(perr(format!("line {n}: events or residual without a model")));
        }
        if opaque && self.part.is_some() {
            return Err(perr(format!("line {n}: opaque with part")));
        }
        Ok(if opaque {
            Recipe::Opaque
        } else if let Some(corrections) = self.preflate {
            Recipe::Preflate(corrections)
        } else if let Some(settings) = self.deflate {
            let model = Model { settings, events: self.events.unwrap_or_default() };
            Recipe::Model { model, residual: self.residual }
        } else {
            Recipe::Profile { own: self.profile, breaks: self.breaks.unwrap_or_default() }
        })
    }
}

/// What the lines read so far have said.
struct Parser<'text> {
    /// The version on the second line.
    version: (u64, u64),
    /// The TREE, HASH, PROFILE and FALLBACK lines, as key and value.
    head: Vec<(&'text str, &'text str)>,
    /// The ARCHIVE line: the zip's comment, and whether there is a layout patch.
    archive: Option<(Vec<u8>, bool)>,
    /// The DEFAULTS line.
    defaults: Option<Fields>,
    /// The ENTRY lines.
    entries: Vec<Entry>,
    /// Bytes in the extra fields and comments of all entries.
    field_bytes: usize,
}

impl<'text> Parser<'text> {
    /// A parser that has read the VERSION line only.
    fn new(version: (u64, u64)) -> Self {
        Parser { version, head: Vec::new(), archive: None, defaults: None, entries: Vec::new(), field_bytes: 0 }
    }

    /// Something this build has no name for. A minor version it does not know
    /// may add lines and keys that it can ignore; else it is an error.
    fn unknown(&self, what: &str) -> Result<()> {
        let known_minor = if self.version.0 == VERSION.0 { VERSION.1 } else { 0 };
        if self.version.1 > known_minor {
            return Ok(());
        }
        Err(perr(format!("unknown {what} in a {} pointer", format_version(self.version))))
    }

    /// Line `n` of the pointer, any after the VERSION line.
    fn line(&mut self, n: usize, line: &'text str) -> Result<()> {
        let (key, rest) = line.split_once(' ').unwrap_or((line, ""));
        match key {
            "TREE" | "HASH" | "PROFILE" | "FALLBACK" => self.head_line(n, key, rest),
            "ARCHIVE" => self.archive_line(n, rest),
            "DEFAULTS" => self.defaults_line(n, rest),
            "ENTRY" => self.entry_line(n, rest),
            _ => self.unknown(&format!("line {}", text::quoted(key))),
        }
    }

    /// TREE, HASH, PROFILE or FALLBACK: one value each. `finish` checks them.
    fn head_line(&mut self, n: usize, key: &'text str, value: &'text str) -> Result<()> {
        if self.head.iter().any(|(known, _)| *known == key) || value.is_empty() {
            return Err(perr(format!("line {n}: duplicate or empty {key}")));
        }
        self.head.push((key, value));
        Ok(())
    }

    /// ARCHIVE: what concerns the zip as a whole.
    fn archive_line(&mut self, n: usize, rest: &str) -> Result<()> {
        if self.archive.is_some() || self.defaults.is_some() {
            return Err(perr(format!("line {n}: ARCHIVE must come once, before DEFAULTS")));
        }
        let mut seen: HashSet<&str> = HashSet::new();
        let (mut comment, mut layout) = (Vec::new(), false);
        for item in rest.split(' ') {
            let pair = item.split_once('=').filter(|&(key, _)| seen.insert(key));
            let (key, value) = pair.ok_or_else(|| bad_item("ARCHIVE", n, item))?;
            match key {
                "comment" => comment = decode_bytes(value)?,
                "layout" => {
                    if value != "1" {
                        return Err(perr(format!("bad flag value {}", text::quoted(value))));
                    }
                    layout = true;
                }
                _ => self.unknown(&format!("ARCHIVE key {}", text::quoted(key)))?,
            }
        }
        self.archive = Some((comment, layout));
        Ok(())
    }

    /// DEFAULTS: every header field, for the entries that do not give their own.
    fn defaults_line(&mut self, n: usize, rest: &str) -> Result<()> {
        if self.defaults.is_some() || !self.entries.is_empty() {
            return Err(perr(format!("line {n}: DEFAULTS must come once, before the entries")));
        }
        let mut given: Vec<(&str, &str)> = Vec::new();
        for item in rest.split(' ') {
            let pair = item.split_once('=').filter(|(key, _)| !given.iter().any(|(known, _)| known == key));
            let (key, value) = pair.ok_or_else(|| bad_item("DEFAULTS", n, item))?;
            if FIELD_KEYS.contains(&key) {
                given.push((key, value));
            } else {
                self.unknown(&format!("DEFAULTS key {}", text::quoted(key)))?;
            }
        }
        // in the order of FIELD_KEYS, whatever the line's: it decides which error comes first
        let value_of = |key: &str| given.iter().find(|(known, _)| *known == key).map(|(_, value)| *value);
        let missing: Vec<&str> = FIELD_KEYS.into_iter().filter(|key| value_of(key).is_none()).collect();
        if !missing.is_empty() {
            return Err(perr(format!("line {n}: DEFAULTS lacks {}", missing.join(", "))));
        }
        let mut fields = Fields::default();
        for (key, value) in FIELD_KEYS.into_iter().filter_map(|key| Some((key, value_of(key)?))) {
            decode_field(&mut fields, key, value)?;
        }
        self.defaults = Some(fields);
        Ok(())
    }

    /// ENTRY: one entry of the zip.
    fn entry_line(&mut self, n: usize, rest: &str) -> Result<()> {
        let Some(defaults) = &self.defaults else {
            return Err(perr(format!("line {n}: ENTRY before DEFAULTS")));
        };
        if self.entries.len() >= limits::MAX_ENTRIES {
            return Err(perr(format!("more than {} entries", limits::MAX_ENTRIES)));
        }
        let mut items = rest.split(' ');
        let name = items.next().unwrap_or("");
        let mut fields = defaults.clone();
        let mut recipe_items = RecipeItems::default();
        let mut seen: HashSet<&str> = HashSet::new();
        for item in items {
            let pair = item.split_once('=').filter(|&(key, _)| seen.insert(key));
            let (key, value) = pair.ok_or_else(|| bad_item("ENTRY", n, item))?;
            if !decode_field(&mut fields, key, value)? {
                self.recipe_item(n, key, value, &mut recipe_items)?;
            }
        }
        let part = recipe_items.part;
        let recipe = recipe_items.recipe(n)?;
        // every entry carries its own copy of these, defaults included
        self.field_bytes += fields.lextra.len() + fields.cextra.len() + fields.comment.len();
        if self.field_bytes > limits::MAX_POINTER_FIELD_BYTES {
            return Err(perr(format!(
                "the entries' extra fields and comments add up to more than {} MiB",
                limits::MAX_POINTER_FIELD_BYTES >> 20
            )));
        }
        let name_raw = decode_name(name)?;
        if name_raw.len() > 0xFFFF {
            return Err(perr(format!("line {n}: an entry name is longer than 65535 bytes")));
        }
        self.entries.push(new_entry(name_raw, fields, recipe, part));
        Ok(())
    }

    /// One item of an ENTRY line that says how to rebuild the data.
    fn recipe_item(&self, n: usize, key: &str, value: &str, items: &mut RecipeItems) -> Result<()> {
        let bad = |what: &str| Err(perr(format!("line {n}: bad {what} {}", text::quoted(value))));
        match key {
            "flush" | "breaks" => {
                if items.breaks.is_some() {
                    return Err(perr(format!("line {n}: both flush and breaks")));
                }
                let offsets = decode_gaps(value)?;
                let breaks = if key == "flush" { Breaks::full_flushes(offsets) } else { Breaks::block_ends(offsets) };
                items.breaks = Some(breaks);
            }
            "preflate" => items.preflate = Some(decode_b64(value)?),
            "profile" => {
                let MainProfile::Known(own) = parse_main_profile(value)? else { return bad("profile") };
                items.profile = Some(own);
            }
            "deflate" => {
                items.deflate = Settings::parse(value);
                if items.deflate.is_none() {
                    return bad("deflate model");
                }
            }
            "events" => {
                items.events = settings::parse_events(value);
                if items.events.is_none() {
                    return bad("events");
                }
            }
            "residual" => {
                if value != "1" {
                    return bad("residual value");
                }
                items.residual = true;
            }
            "part" => {
                if value != self.entries.len().to_string() {
                    return Err(perr(format!("line {n}: part={value} is not this entry's position")));
                }
                items.part = Some(self.entries.len());
            }
            "opaque" => {
                if value != "1" {
                    return bad("opaque value");
                }
                items.opaque = true;
            }
            _ => self.unknown(&format!("ENTRY key {}", text::quoted(key)))?,
        }
        Ok(())
    }

    /// The pointer, once all lines are read and what they say together is right.
    fn finish(self) -> Result<Pointer> {
        let value = |key: &str| self.head.iter().find(|(known, _)| *known == key).map(|(_, value)| (*value).to_owned());
        let required = |key: &str| value(key).ok_or_else(|| perr(format!("pointer has no {key} line")));
        let (tree_text, hash, profile_text) = (required("TREE")?, required("HASH")?, required("PROFILE")?);
        let fallback = value("FALLBACK");
        let Some(tree) = parse_tree(&tree_text) else {
            return Err(perr(format!("bad TREE {}", text::quoted(&tree_text))));
        };
        if !valid_hash(&hash) {
            return Err(perr(format!("bad HASH {}", text::quoted(&hash))));
        }
        let profile = parse_main_profile(&profile_text)?;
        if profile == MainProfile::Original {
            if !self.entries.is_empty() || self.defaults.is_some() || self.archive.is_some() || fallback.is_some() {
                return Err(perr("PROFILE original takes no DEFAULTS, ENTRY, ARCHIVE or FALLBACK lines"));
            }
        } else {
            self.check_unpacked(&profile, fallback.as_deref())?;
        }
        let (archive_comment, layout) = self.archive.unwrap_or_default();
        Ok(Pointer {
            version: self.version,
            tree,
            hash,
            profile,
            entries: self.entries,
            fallback,
            archive_comment,
            layout,
        })
    }

    /// What must hold when the document is stored as parts, not whole.
    fn check_unpacked(&self, profile: &MainProfile, fallback: Option<&str>) -> Result<()> {
        if self.entries.is_empty() {
            return Err(perr("pointer has no entries"));
        }
        let repeats = |recipe: &Recipe| match (recipe, profile) {
            (Recipe::Profile { own: Some(own), breaks: _ }, MainProfile::Known(main)) => own == main,
            _ => false,
        };
        if self.entries.iter().any(|entry| repeats(&entry.recipe)) {
            return Err(perr("an entry repeats the PROFILE line's profile"));
        }
        match fallback {
            Some(tool) if !valid_fallback(tool) => Err(perr(format!(
                "bad FALLBACK {} for PROFILE {}",
                text::quoted(tool),
                text::quoted(&profile.to_string())
            ))),
            None if self.entries.iter().any(|entry| matches!(entry.recipe, Recipe::Preflate(_))) => {
                Err(perr("preflate corrections without a FALLBACK line"))
            }
            _ => Ok(()),
        }
    }
}

/// The pointer this text is, or the first thing that is wrong with it.
pub fn parse(text: &str) -> Result<Pointer> {
    if text.len() > limits::MAX_POINTER_BYTES {
        return Err(perr(format!("pointer is larger than {} bytes", limits::MAX_POINTER_BYTES)));
    }
    let body = text.trim_end_matches('\r');
    let mut lines = body.strip_suffix('\n').unwrap_or(body).split('\n').map(|line| line.trim_end_matches('\r'));
    if !lines.next().is_some_and(|line| line.starts_with(POINTER_MAGIC)) {
        return Err(perr("not a zippy pointer"));
    }
    let Some(version_text) = lines.next().and_then(|line| line.strip_prefix("VERSION ")) else {
        return Err(perr("pointer has no VERSION line"));
    };
    let version = parse_version(version_text)?;
    check_version(version)?;
    let mut parser = Parser::new(version);
    for (n, line) in (3..).zip(lines) {
        parser.line(n, line)?;
    }
    parser.finish()
}
