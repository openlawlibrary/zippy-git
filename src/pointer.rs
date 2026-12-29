//! The pointer file git stores in place of a document: format 1.0, one fact
//! per line. Writer and parser; the specification is
//! docs/reference/pointer-format.md.

use crate::deduce;
use crate::num::{to_u16, to_u32};
use crate::othermethods;
use crate::profiles;
use crate::util::{self, Error, Result, best_effort, decode_zip_name};
use base64::Engine as _;
use base64::alphabet;
use base64::engine::DecodePaddingMode;
use base64::engine::GeneralPurpose;
use base64::engine::GeneralPurposeConfig;
use base64::engine::general_purpose;
use std::array;
use std::collections::HashSet;
use std::fmt::Write as _;
use std::sync::LazyLock;

/// The first word of every pointer: how one is told from a document.
pub const POINTER_MAGIC: &str = "ZIPPY-POINTER";
/// The rest of the first line, for people who find a pointer where they expected a document.
pub const POINTER_NOTICE: &str = "git-zippy document; run 'git zippy install', then 'git zippy checkout'";
/// The version this build writes. It reads every major from `OLDEST_MAJOR` up
/// to this one: a document stored with any earlier pointer still checks out.
pub const VERSION: (u64, u64) = (1, 0);
/// The first major version that was released.
pub const OLDEST_MAJOR: u64 = 1;
/// How a reason starts when the pointer is one this build cannot read as it
/// is written (a profile given by name, as builds before 1.0 was final did).
pub const OTHER_FORMAT: &str = "pointer of another format";
/// What to do about such a pointer; printed once after the reasons.
pub const OTHER_FORMAT_HINT: &str = "A pointer of another format was written by an earlier build. To rewrite it: check the document out with the build that wrote the pointer (or put a copy of the document at its path), then run with this build: git add --renormalize -- <path>";
/// Stands on the PROFILE line when no profile rebuilds the parts.
pub const FALLBACK_PROFILE: &str = "fallback";
/// Stands on the PROFILE line when the document is stored whole, not unpacked.
pub const ORIGINAL_PROFILE: &str = "original";

/// `Policy::break_kind`: the part was compressed in one go.
pub const BREAK_NONE: u8 = 0;
/// `Policy::break_kind`: the offsets are full flushes, as Word makes them.
pub const BREAK_FULL: u8 = 1;
/// `Policy::break_kind`: the offsets are places where a block was cut early.
pub const BREAK_BLOCK: u8 = 2;

/// What an entry's local header says: the one in front of its data.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lfh {
    /// The zip version a reader needs, times ten.
    pub version_needed: u16,
    /// General purpose bits: encryption, data descriptor, UTF-8 name.
    pub flags: u16,
    /// Compression method: 0 stored, 8 deflate.
    pub method: u16,
    /// Time of the last change, in the packed form of DOS.
    pub dos_time: u16,
    /// Date of the last change, in the packed form of DOS.
    pub dos_date: u16,
    /// The extra field, as it stands in the file.
    pub extra: Vec<u8>,
}

/// What the central directory, the list at the end of the zip, says about an entry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cd {
    /// The system and the zip version of the program that wrote the entry.
    pub version_made_by: u16,
    /// The zip version a reader needs; may differ from the local header's.
    pub version_needed: u16,
    /// Time of the last change; may differ from the local header's.
    pub dos_time: u16,
    /// Date of the last change; may differ from the local header's.
    pub dos_date: u16,
    /// Internal attributes: whether the part is text.
    pub internal_attr: u16,
    /// External attributes: file mode and folder bit of the system that made it.
    pub external_attr: u32,
    /// The extra field of the directory, as it stands in the file.
    pub extra: Vec<u8>,
    /// The entry's comment, as it stands in the file.
    pub comment: Vec<u8>,
}

/// How to get an entry's stored bytes back from its plain ones.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[expect(clippy::struct_excessive_bools, reason = "Each is a fact of its own that the ENTRY line states")]
pub struct Policy {
    /// Checksum and sizes stand after the data.
    pub use_data_descriptor: bool,
    /// That descriptor begins with its signature, which zip leaves optional.
    pub dd_has_signature: bool,
    /// Offsets in the plain bytes where the compressor was interrupted.
    pub flush_offsets: Vec<u64>,
    /// What happened at those offsets: one of the `BREAK_` numbers.
    pub break_kind: u8,
    /// Corrections from which preflate-rs rebuilds the stream.
    pub preflate: Option<Vec<u8>>,
    /// The part's own profile, when it is not the PROFILE line's.
    pub profile: Option<String>,
    /// Parameters of the compressor that was deduced for this part.
    pub deflate: Option<String>,
    /// Where that compressor flushed, and how; empty when it did not.
    pub events: String,
    /// The compressor comes close only: a patch in the parts tree does the rest.
    pub residual: bool,
    /// Settings of a bzip2 or LZMA part.
    pub codec: Option<String>,
    /// The entry's position, when its name cannot be a path in the parts tree.
    pub part: Option<usize>,
    /// The entry could not be unpacked; the parts tree has its stored bytes.
    pub opaque: bool,
}

/// One entry of the zip.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    /// The name as text.
    pub name: String,
    /// The name as it stands in the file.
    pub name_raw: Vec<u8>,
    /// A folder: the name ends with a slash.
    pub is_dir: bool,
    /// The header in front of the data.
    pub lfh: Lfh,
    /// The record at the end of the zip.
    pub cd: Cd,
    /// How to rebuild the data.
    pub policy: Policy,
}

/// All that a pointer says.
#[derive(Clone, Debug)]
pub struct Pointer {
    /// Major and minor version of the format it is written in.
    pub version: (u64, u64),
    /// Id of the git tree that holds the unpacked parts.
    pub tree: String,
    /// SHA-256 of the document, in hex.
    pub hash: String,
    /// The profile most parts use, `FALLBACK_PROFILE` or `ORIGINAL_PROFILE`.
    pub profile: String,
    /// The entries, in the order of the zip.
    pub entries: Vec<Entry>,
    /// Name and version of the tool that made the preflate corrections.
    pub fallback: Option<String>,
    /// The comment of the whole zip.
    pub archive_comment: Vec<u8>,
    /// The parts tree has a patch for headers and bytes between the entries.
    pub layout: bool,
}

/// The names of the header fields, in the order in which DEFAULTS lists them.
pub const FIELD_KEYS: [&str; 15] = [
    "ver", "flags", "method", "time", "date", "made", "cdver", "cdtime", "cddate", "iattr", "eattr", "dd", "lextra",
    "cextra", "comment",
];

/// An error with this message.
fn perr<S: Into<String>>(msg: S) -> Error {
    Error(msg.into())
}

/// A version as the VERSION line has it.
pub fn format_version(version: (u64, u64)) -> String {
    format!("{}.{}", version.0, version.1)
}

/// Text from a pointer in quotes, for a message: always one line.
pub fn py_repr(text: &str) -> String {
    let shown = util::quote(text);
    if shown.contains('\'') && !shown.contains('"') {
        format!("\"{shown}\"")
    } else {
        format!("'{}'", shown.replace('\\', "\\\\").replace('\'', "\\'"))
    }
}

/// Whether the byte stands for itself in an entry name; others are escaped.
fn is_safe(byte: u8) -> bool {
    (0x21..0x7F).contains(&byte) && byte != b'%'
}

/// Whether the data is a pointer, judged by its first word.
pub fn is_pointer(data: &[u8]) -> bool {
    data.starts_with(POINTER_MAGIC.as_bytes())
}

/// The TREE line of a pointer, without parsing the rest.
pub fn tree_of_pointer(data: &[u8]) -> Option<String> {
    if data.len() > crate::MAX_POINTER_BYTES || !is_pointer(data) {
        return None;
    }
    let text = String::from_utf8_lossy(data);
    text.lines().take(8).find_map(|line| line.strip_prefix("TREE ")).map(|oid| oid.trim().to_owned())
}

// --- writing: values ---------------------------------------------------------------

/// An entry name for the pointer: spaces, `%` and all but printable ASCII as `%XX`.
pub fn encode_name(raw: &[u8]) -> Result<String> {
    if raw.is_empty() {
        return Err(perr("zip entry with an empty name cannot be recorded"));
    }
    let mut text = String::with_capacity(raw.len());
    for &byte in raw {
        if is_safe(byte) {
            text.push(char::from(byte));
        } else {
            best_effort(write!(text, "%{byte:02X}"));
        }
    }
    Ok(text)
}

/// Lowercase hex; every run of 4+ zero bytes as (N).
pub fn encode_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    let mut rest = bytes;
    while let Some((&byte, after)) = rest.split_first() {
        let zeros = rest.iter().take_while(|&&next| next == 0).count();
        if zeros >= 4 {
            best_effort(write!(out, "({zeros})"));
            rest = rest.split_at(zeros).1;
        } else {
            best_effort(write!(out, "{byte:02x}"));
            rest = after;
        }
    }
    out
}

/// Offsets as the distance from each one to the next, the first from 0.
pub fn encode_gaps(offsets: &[u64]) -> String {
    let mut prev = 0_u64;
    let mut out = Vec::with_capacity(offsets.len());
    for &offset in offsets {
        out.push((offset - prev).to_string());
        prev = offset;
    }
    out.join(",")
}

/// Base64 with padding, for preflate corrections.
pub fn encode_b64(bytes: &[u8]) -> String {
    general_purpose::STANDARD.encode(bytes)
}

// --- writing: lines ----------------------------------------------------------------

/// The entry's header fields as text, in the order of `FIELD_KEYS`.
fn field_values(entry: &Entry) -> [String; 15] {
    let policy = &entry.policy;
    let dd = if policy.use_data_descriptor { if policy.dd_has_signature { 2 } else { 1 } } else { 0 };
    [
        entry.lfh.version_needed.to_string(),
        entry.lfh.flags.to_string(),
        entry.lfh.method.to_string(),
        entry.lfh.dos_time.to_string(),
        entry.lfh.dos_date.to_string(),
        entry.cd.version_made_by.to_string(),
        entry.cd.version_needed.to_string(),
        entry.cd.dos_time.to_string(),
        entry.cd.dos_date.to_string(),
        entry.cd.internal_attr.to_string(),
        entry.cd.external_attr.to_string(),
        dd.to_string(),
        encode_bytes(&entry.lfh.extra),
        encode_bytes(&entry.cd.extra),
        encode_bytes(&entry.cd.comment),
    ]
}

/// The value that occurs most often; of equally frequent ones the first.
fn most_common<'row, I: Iterator<Item = &'row str>>(values: I) -> &'row str {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for value in values {
        if let Some(count) = counts.iter_mut().find(|(known, _)| *known == value) {
            count.1 += 1;
        } else {
            counts.push((value, 1));
        }
    }
    let mut best = ("", 0);
    for count in counts {
        if count.1 > best.1 {
            best = count;
        }
    }
    best.0
}

/// What the DEFAULTS line says: the most common value of each header field.
#[expect(clippy::indexing_slicing, reason = "Every row has the 15 columns counted here")]
fn default_values(rows: &[[String; 15]]) -> [&str; 15] {
    array::from_fn(|column| most_common(rows.iter().map(|row| row[column].as_str())))
}

/// The ARCHIVE line, for a zip that has a comment or a layout patch.
fn archive_line(comment: &[u8], layout: bool) -> String {
    let mut items = Vec::new();
    if !comment.is_empty() {
        items.push(format!("comment={}", encode_bytes(comment)));
    }
    if layout {
        items.push("layout=1".to_owned());
    }
    format!("ARCHIVE {}", items.join(" "))
}

/// The ENTRY line: the name, the header fields that differ from DEFAULTS, and how to rebuild the data.
fn entry_line(entry: &Entry, row: &[String; 15], defaults: &[&str; 15]) -> Result<String> {
    let mut parts = vec![encode_name(&entry.name_raw)?];
    for ((key, value), default) in FIELD_KEYS.iter().zip(row).zip(defaults) {
        if value != default {
            parts.push(format!("{key}={value}"));
        }
    }
    let pol = &entry.policy;
    if let Some(own) = &pol.profile {
        parts.push(format!("profile={own}"));
    }
    if !pol.flush_offsets.is_empty() {
        let key = if pol.break_kind == BREAK_FULL { "flush" } else { "breaks" };
        parts.push(format!("{key}={}", encode_gaps(&pol.flush_offsets)));
    }
    if let Some(pre) = &pol.preflate {
        parts.push(format!("preflate={}", encode_b64(pre)));
    }
    if let Some(deflate) = &pol.deflate {
        parts.push(format!("deflate={deflate}"));
    }
    if !pol.events.is_empty() {
        parts.push(format!("events={}", pol.events));
    }
    if let Some(codec) = &pol.codec {
        parts.push(format!("codec={codec}"));
    }
    if pol.residual {
        parts.push("residual=1".to_owned());
    }
    if pol.opaque {
        parts.push("opaque=1".to_owned());
    }
    if let Some(part) = pol.part {
        parts.push(format!("part={part}"));
    }
    Ok(format!("ENTRY {}", parts.join(" ")))
}

/// The pointer text. `profile` is a profile's description, `FALLBACK_PROFILE` or
/// `ORIGINAL_PROFILE`; `fallback` names the tool that made preflate corrections.
/// What may stand together is `parse`'s to say: clean reads back every pointer
/// it writes.
pub fn write(
    tree_oid: &str,
    doc_hash: &str,
    profile: &str,
    entries: &[Entry],
    fallback: Option<&str>,
    archive_comment: &[u8],
    layout: bool,
) -> Result<String> {
    let mut lines = vec![
        format!("{POINTER_MAGIC} {POINTER_NOTICE}"),
        format!("VERSION {}", format_version(VERSION)),
        format!("TREE {tree_oid}"),
        format!("HASH {doc_hash}"),
        format!("PROFILE {profile}"),
    ];
    if profile != ORIGINAL_PROFILE {
        if let Some(tool) = fallback {
            lines.push(format!("FALLBACK {tool}"));
        }
        if !archive_comment.is_empty() || layout {
            lines.push(archive_line(archive_comment, layout));
        }
        let rows: Vec<[String; 15]> = entries.iter().map(field_values).collect();
        let defaults = default_values(&rows);
        let fields: Vec<String> =
            FIELD_KEYS.iter().zip(defaults).map(|(key, value)| format!("{key}={value}")).collect();
        lines.push(format!("DEFAULTS {}", fields.join(" ")));
        for (entry, row) in entries.iter().zip(&rows) {
            lines.push(entry_line(entry, row, &defaults)?);
        }
    }
    let mut text = lines.join("\n");
    text.push('\n');
    Ok(text)
}

// --- parsing: versions -------------------------------------------------------------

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
    let bad = || perr(format!("malformed pointer version {}", py_repr(text)));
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

// --- parsing: values ---------------------------------------------------------------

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
                return Err(perr(format!("bad escape in entry name {}", py_repr(text))));
            };
            out.push(value);
            rest = next;
        } else if is_safe(byte) {
            out.push(byte);
            rest = after;
        } else {
            return Err(perr(format!("unescaped character in entry name {}", py_repr(text))));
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
    let bad = || perr(format!("bad byte string {}", py_repr(text)));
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
    let bad = || perr(format!("bad break list {}", py_repr(text)));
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
    number.ok_or_else(|| perr(format!("bad {bits}-bit value {}", py_repr(text))))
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

/// A profile as a pointer writes it: a description of the compressor.
fn valid_profile(text: &str) -> bool {
    profiles::parse_spec(text).is_some()
}

/// The reason for a PROFILE or profile= that is not a description this build
/// can run: a name (pointers from before 1.0 was final) or a newer build's.
pub fn unknown_profile(text: &str) -> Error {
    perr(format!("{OTHER_FORMAT}: its compression profile {} is not a description this build can read", py_repr(text)))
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
fn valid_tree(text: &str) -> bool {
    text.len() == 40 && text.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// A SHA-256 as 64 lowercase hex digits.
fn valid_hash(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

// --- parsing: header fields ----------------------------------------------------------

/// The header fields of one entry, or of the DEFAULTS line. Each has the name
/// the pointer gives it; `Lfh` and `Cd` say what it is.
#[derive(Clone, Default)]
struct Vals {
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
    /// The data descriptor: 0 none, 1 without signature, 2 with it.
    dd: u16,
    /// `Lfh::extra`
    lextra: Vec<u8>,
    /// `Cd::extra`
    cextra: Vec<u8>,
    /// `Cd::comment`
    comment: Vec<u8>,
}

/// Puts one header field into `vals`; false when `key` is no header field.
fn decode_field(vals: &mut Vals, key: &str, value: &str) -> Result<bool> {
    match key {
        "ver" => vals.ver = to_u16(parse_uint(value, 16)?),
        "flags" => vals.flags = to_u16(parse_uint(value, 16)?),
        "method" => vals.method = to_u16(parse_uint(value, 16)?),
        "time" => vals.time = to_u16(parse_uint(value, 16)?),
        "date" => vals.date = to_u16(parse_uint(value, 16)?),
        "made" => vals.made = to_u16(parse_uint(value, 16)?),
        "cdver" => vals.cdver = to_u16(parse_uint(value, 16)?),
        "cdtime" => vals.cdtime = to_u16(parse_uint(value, 16)?),
        "cddate" => vals.cddate = to_u16(parse_uint(value, 16)?),
        "iattr" => vals.iattr = to_u16(parse_uint(value, 16)?),
        "eattr" => vals.eattr = to_u32(parse_uint(value, 32)?),
        "dd" => {
            let number = parse_uint(value, 16)?;
            if number > 2 {
                return Err(perr(format!("bad dd value {number}")));
            }
            vals.dd = to_u16(number);
        }
        "lextra" => vals.lextra = decode_bytes(value)?,
        "cextra" => vals.cextra = decode_bytes(value)?,
        "comment" => vals.comment = decode_bytes(value)?,
        _ => return Ok(false),
    }
    Ok(true)
}

/// The entry these header fields and this way of rebuilding describe.
fn entry_from_values(name_raw: Vec<u8>, vals: Vals, policy: Policy) -> Entry {
    Entry {
        name: decode_zip_name(&name_raw, vals.flags),
        is_dir: name_raw.ends_with(b"/"),
        name_raw,
        lfh: Lfh {
            version_needed: vals.ver,
            flags: vals.flags,
            method: vals.method,
            dos_time: vals.time,
            dos_date: vals.date,
            extra: vals.lextra,
        },
        cd: Cd {
            version_made_by: vals.made,
            version_needed: vals.cdver,
            dos_time: vals.cdtime,
            dos_date: vals.cddate,
            internal_attr: vals.iattr,
            external_attr: vals.eattr,
            extra: vals.cextra,
            comment: vals.comment,
        },
        policy: Policy { use_data_descriptor: vals.dd > 0, dd_has_signature: vals.dd == 2, ..policy },
    }
}

// --- parsing: lines ------------------------------------------------------------------

/// The error for an item that is not `key=value`, or whose key came before.
fn bad_item(line: &str, n: usize, item: &str) -> Error {
    perr(format!("line {n}: bad {line} item {}", py_repr(item)))
}

/// Refuses an entry whose fields contradict each other.
fn check_policy(n: usize, policy: &Policy) -> Result<()> {
    let (pre, dfl) = (policy.preflate.is_some(), policy.deflate.is_some());
    let (codec, opaque) = (policy.codec.is_some(), policy.opaque);
    let ways = [pre, !policy.flush_offsets.is_empty(), dfl, codec, opaque];
    if ways.into_iter().filter(|&given| given).count() > 1 {
        return Err(perr(format!("line {n}: more than one of flush/breaks, preflate, deflate, codec, opaque")));
    }
    if policy.profile.is_some() && (pre || dfl || codec || opaque) {
        return Err(perr(format!("line {n}: profile with preflate, deflate, codec or opaque")));
    }
    if (!dfl && !policy.events.is_empty()) || (!dfl && !codec && policy.residual) {
        return Err(perr(format!("line {n}: events or residual without a model")));
    }
    if opaque && policy.part.is_some() {
        return Err(perr(format!("line {n}: opaque with part")));
    }
    Ok(())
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
    defaults: Option<Vals>,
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
            _ => self.unknown(&format!("line {}", py_repr(key))),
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
                        return Err(perr(format!("bad flag value {}", py_repr(value))));
                    }
                    layout = true;
                }
                _ => self.unknown(&format!("ARCHIVE key {}", py_repr(key)))?,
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
                self.unknown(&format!("DEFAULTS key {}", py_repr(key)))?;
            }
        }
        // in the order of FIELD_KEYS, whatever the line's: it decides which error comes first
        let (mut fields, mut missing) = (Vec::new(), Vec::new());
        for key in FIELD_KEYS {
            match given.iter().find(|(known, _)| *known == key) {
                Some(&field) => fields.push(field),
                None => missing.push(key),
            }
        }
        if !missing.is_empty() {
            return Err(perr(format!("line {n}: DEFAULTS lacks {}", missing.join(", "))));
        }
        let mut vals = Vals::default();
        for (key, value) in fields {
            decode_field(&mut vals, key, value)?;
        }
        self.defaults = Some(vals);
        Ok(())
    }

    /// ENTRY: one entry of the zip.
    fn entry_line(&mut self, n: usize, rest: &str) -> Result<()> {
        let Some(defaults) = &self.defaults else {
            return Err(perr(format!("line {n}: ENTRY before DEFAULTS")));
        };
        if self.entries.len() >= util::MAX_ENTRIES {
            return Err(perr(format!("more than {} entries", util::MAX_ENTRIES)));
        }
        let mut items = rest.split(' ');
        let name = items.next().unwrap_or("");
        let mut vals = defaults.clone();
        let mut policy = Policy::default();
        let mut seen: HashSet<&str> = HashSet::new();
        for item in items {
            let pair = item.split_once('=').filter(|&(key, _)| seen.insert(key));
            let (key, value) = pair.ok_or_else(|| bad_item("ENTRY", n, item))?;
            if !decode_field(&mut vals, key, value)? {
                self.policy_item(n, key, value, &mut policy)?;
            }
        }
        check_policy(n, &policy)?;
        // every entry carries its own copy of these, defaults included
        self.field_bytes += vals.lextra.len() + vals.cextra.len() + vals.comment.len();
        if self.field_bytes > util::MAX_POINTER_FIELD_BYTES {
            return Err(perr(format!(
                "the entries' extra fields and comments add up to more than {} MiB",
                util::MAX_POINTER_FIELD_BYTES >> 20
            )));
        }
        let name_raw = decode_name(name)?;
        if name_raw.len() > 0xFFFF {
            return Err(perr(format!("line {n}: an entry name is longer than 65535 bytes")));
        }
        self.entries.push(entry_from_values(name_raw, vals, policy));
        Ok(())
    }

    /// One item of an ENTRY line that says how to rebuild the data.
    fn policy_item(&self, n: usize, key: &str, value: &str, policy: &mut Policy) -> Result<()> {
        let bad = |what: &str| Err(perr(format!("line {n}: bad {what} {}", py_repr(value))));
        match key {
            "flush" | "breaks" => {
                if !policy.flush_offsets.is_empty() {
                    return Err(perr(format!("line {n}: both flush and breaks")));
                }
                policy.break_kind = if key == "flush" { BREAK_FULL } else { BREAK_BLOCK };
                policy.flush_offsets = decode_gaps(value)?;
            }
            "preflate" => policy.preflate = Some(decode_b64(value)?),
            "profile" => {
                if value == FALLBACK_PROFILE || value == ORIGINAL_PROFILE {
                    return bad("profile");
                }
                if !valid_profile(value) {
                    return Err(unknown_profile(value));
                }
                policy.profile = Some(value.to_owned());
            }
            "deflate" => {
                if deduce::parse_params(value).is_none() {
                    return bad("deflate model");
                }
                policy.deflate = Some(value.to_owned());
            }
            "events" => {
                if deduce::parse_events(value).is_none() {
                    return bad("events");
                }
                value.clone_into(&mut policy.events);
            }
            "residual" => {
                if value != "1" {
                    return bad("residual value");
                }
                policy.residual = true;
            }
            "codec" => {
                if !othermethods::valid_codec(value) {
                    return bad("codec");
                }
                policy.codec = Some(value.to_owned());
            }
            "part" => {
                if value != self.entries.len().to_string() {
                    return Err(perr(format!("line {n}: part={value} is not this entry's position")));
                }
                policy.part = Some(self.entries.len());
            }
            "opaque" => {
                if value != "1" {
                    return bad("opaque value");
                }
                policy.opaque = true;
            }
            _ => self.unknown(&format!("ENTRY key {}", py_repr(key)))?,
        }
        Ok(())
    }

    /// The pointer, once all lines are read and what they say together is right.
    fn finish(self) -> Result<Pointer> {
        let value = |key: &str| self.head.iter().find(|(known, _)| *known == key).map(|(_, value)| (*value).to_owned());
        let required = |key: &str| value(key).ok_or_else(|| perr(format!("pointer has no {key} line")));
        let (tree, hash, profile) = (required("TREE")?, required("HASH")?, required("PROFILE")?);
        let fallback = value("FALLBACK");
        if !valid_tree(&tree) {
            return Err(perr(format!("bad TREE {}", py_repr(&tree))));
        }
        if !valid_hash(&hash) {
            return Err(perr(format!("bad HASH {}", py_repr(&hash))));
        }
        if profile == ORIGINAL_PROFILE {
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
    fn check_unpacked(&self, profile: &str, fallback: Option<&str>) -> Result<()> {
        if profile != FALLBACK_PROFILE && !valid_profile(profile) {
            return Err(unknown_profile(profile));
        }
        if self.entries.is_empty() {
            return Err(perr("pointer has no entries"));
        }
        if self.entries.iter().any(|entry| entry.policy.profile.as_deref() == Some(profile)) {
            return Err(perr("an entry repeats the PROFILE line's profile"));
        }
        match fallback {
            Some(tool) if !valid_fallback(tool) => {
                Err(perr(format!("bad FALLBACK {} for PROFILE {}", py_repr(tool), py_repr(profile))))
            }
            None if self.entries.iter().any(|entry| entry.policy.preflate.is_some()) => {
                Err(perr("preflate corrections without a FALLBACK line"))
            }
            _ => Ok(()),
        }
    }
}

/// The pointer this text is, or the first thing that is wrong with it.
pub fn parse(text: &str) -> Result<Pointer> {
    if text.len() > crate::MAX_POINTER_BYTES {
        return Err(perr(format!("pointer is larger than {} bytes", crate::MAX_POINTER_BYTES)));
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

#[cfg(test)]
mod tests;
