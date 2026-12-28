//! The pointer file git stores in place of a document: format 1.0, one fact
//! per line. Writer and parser; the specification is
//! docs/reference/pointer-format.md.

use crate::util::{Error, Result, decode_zip_name};
use base64::Engine as _;
use std::sync::LazyLock;

pub const POINTER_MAGIC: &str = "ZIPPY-POINTER";
pub const POINTER_NOTICE: &str = "git-zippy document; run 'git zippy install', then 'git zippy checkout'";
/// The version this build writes. It reads every major from OLDEST_MAJOR up
/// to this one: a document stored with any earlier pointer still checks out.
pub const VERSION: (u64, u64) = (1, 0);
pub const OLDEST_MAJOR: u64 = 1;
/// How a reason starts when the pointer is one this build cannot read as it
/// is written (a profile given by name, as builds before 1.0 was final did).
pub const OTHER_FORMAT: &str = "pointer of another format";
/// What to do about such a pointer; printed once after the reasons.
pub const OTHER_FORMAT_HINT: &str = "A pointer of another format was written by an earlier build. To rewrite it: check the document out with the build that wrote the pointer (or put a copy of the document at its path), then run with this build: git add --renormalize -- <path>";
pub const FALLBACK_PROFILE: &str = "fallback";
pub const ORIGINAL_PROFILE: &str = "original";

pub const BREAK_NONE: u8 = 0;
pub const BREAK_FULL: u8 = 1;
pub const BREAK_BLOCK: u8 = 2;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lfh {
    pub version_needed: u16,
    pub flags: u16,
    pub method: u16,
    pub dos_time: u16,
    pub dos_date: u16,
    pub extra: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cd {
    pub version_made_by: u16,
    pub version_needed: u16,
    pub dos_time: u16,
    pub dos_date: u16,
    pub internal_attr: u16,
    pub external_attr: u32,
    pub extra: Vec<u8>,
    pub comment: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Policy {
    pub use_data_descriptor: bool,
    pub dd_has_signature: bool,
    pub flush_offsets: Vec<u64>,
    pub break_kind: u8,
    pub preflate: Option<Vec<u8>>,
    pub raw: bool,
    pub profile: Option<String>,
    pub deflate: Option<String>,
    pub events: String,
    pub residual: bool,
    pub codec: Option<String>,
    pub part: Option<usize>,
    pub opaque: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub name_raw: Vec<u8>,
    pub is_dir: bool,
    pub lfh: Lfh,
    pub cd: Cd,
    pub policy: Policy,
}

#[derive(Clone, Debug)]
pub struct Pointer {
    pub version: (u64, u64),
    pub tree: String,
    pub hash: String,
    pub profile: String,
    pub entries: Vec<Entry>,
    pub fallback: Option<String>,
    pub archive_comment: Vec<u8>,
    pub layout: bool,
}

fn perr(msg: impl Into<String>) -> Error {
    Error(msg.into())
}

// --- versions -------------------------------------------------------------------

pub fn format_version(v: (u64, u64)) -> String {
    format!("{}.{}", v.0, v.1)
}

fn parse_uint_str(t: &str) -> Option<u64> {
    // (0|[1-9][0-9]*), saturating: a huge number is simply "newer".
    if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) || (t.len() > 1 && t.starts_with('0')) {
        return None;
    }
    Some(t.parse::<u64>().unwrap_or(u64::MAX))
}

pub fn parse_version(text: &str) -> Result<(u64, u64)> {
    let bad = || perr(format!("malformed pointer version {}", py_repr(text)));
    let (a, b) = text.split_once('.').ok_or_else(bad)?;
    Ok((parse_uint_str(a).ok_or_else(bad)?, parse_uint_str(b).ok_or_else(bad)?))
}

pub fn check_version(v: (u64, u64)) -> Result<()> {
    if v.0 > VERSION.0 {
        return Err(perr(format!(
            "pointer format {} is newer than this extension understands ({}); update the extension",
            format_version(v),
            format_version(VERSION)
        )));
    }
    if v.0 < OLDEST_MAJOR {
        return Err(perr(format!(
            "pointer format {} was never released; re-add the document with this extension (git add --renormalize)",
            format_version(v)
        )));
    }
    Ok(())
}

/// Python's repr() of a str, close enough for error messages.
pub fn py_repr(s: &str) -> String {
    let s = &*crate::util::q(s);
    if s.contains('\'') && !s.contains('"') {
        format!("\"{s}\"")
    } else {
        format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
    }
}

// --- field encodings ----------------------------------------------------------------

fn is_safe(b: u8) -> bool {
    (0x21..0x7F).contains(&b) && b != b'%'
}

pub fn encode_name(raw: &[u8]) -> Result<String> {
    if raw.is_empty() {
        return Err(perr("zip entry with an empty name cannot be recorded"));
    }
    let mut s = String::with_capacity(raw.len());
    for &b in raw {
        if is_safe(b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    Ok(s)
}

pub fn decode_name(text: &str) -> Result<Vec<u8>> {
    let bytes = text.as_bytes();
    if !bytes.is_empty() && bytes.iter().all(|&b| is_safe(b)) {
        return Ok(bytes.to_vec());
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let chars: Vec<char> = text.chars().collect();
    while i < chars.len() {
        let c = chars[i];
        if c == '%' {
            let h: String = chars[i + 1..(i + 3).min(chars.len())].iter().collect();
            if h.len() != 2 || !h.bytes().all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b)) {
                return Err(perr(format!("bad escape in entry name {}", py_repr(text))));
            }
            out.push(u8::from_str_radix(&h, 16).unwrap());
            i += 3;
        } else if (c as u32) < 0x80 && is_safe(c as u8) {
            out.push(c as u8);
            i += 1;
        } else {
            return Err(perr(format!("unescaped character in entry name {}", py_repr(text))));
        }
    }
    if out.is_empty() {
        return Err(perr("empty entry name"));
    }
    Ok(out)
}

/// Lowercase hex; every run of 4+ zero bytes as (N).
pub fn encode_bytes(b: &[u8]) -> String {
    let mut out = String::with_capacity(b.len() * 2);
    let n = b.len();
    let mut i = 0;
    while i < n {
        if b[i] == 0 {
            let mut j = i;
            while j < n && b[j] == 0 {
                j += 1;
            }
            if j - i >= 4 {
                out.push_str(&format!("({})", j - i));
                i = j;
                continue;
            }
        }
        out.push_str(&format!("{:02x}", b[i]));
        i += 1;
    }
    out
}

/// The longest byte field a zip header can hold (extra fields and comments
/// have 16-bit lengths). Also what keeps a few characters of `(N)` in a
/// hostile pointer from asking for gigabytes.
pub const MAX_FIELD_BYTES: usize = 0xFFFF;

pub fn decode_bytes(text: &str) -> Result<Vec<u8>> {
    let t = text.as_bytes();
    let mut out = Vec::new();
    let mut pos = 0;
    let bad = || perr(format!("bad byte string {}", py_repr(text)));
    let hexv = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    while pos < t.len() {
        if t[pos] == b'(' {
            let close = t[pos..].iter().position(|&c| c == b')').ok_or_else(bad)? + pos;
            let num = std::str::from_utf8(&t[pos + 1..close]).map_err(|_| bad())?;
            if num.is_empty() || num.starts_with('0') || !num.bytes().all(|c| c.is_ascii_digit()) {
                return Err(bad());
            }
            let n: usize = num.parse().map_err(|_| bad())?;
            if n > MAX_FIELD_BYTES - out.len() {
                return Err(perr(format!("byte string longer than {MAX_FIELD_BYTES} bytes")));
            }
            out.resize(out.len() + n, 0);
            pos = close + 1;
        } else {
            if pos + 2 > t.len() {
                return Err(bad());
            }
            let (Some(h), Some(l)) = (hexv(t[pos]), hexv(t[pos + 1])) else {
                return Err(bad());
            };
            if out.len() >= MAX_FIELD_BYTES {
                return Err(perr(format!("byte string longer than {MAX_FIELD_BYTES} bytes")));
            }
            out.push(h << 4 | l);
            pos += 2;
        }
    }
    Ok(out)
}

pub fn encode_gaps(offsets: &[u64]) -> Result<String> {
    let mut prev = 0u64;
    let mut out = Vec::with_capacity(offsets.len());
    for &o in offsets {
        if o <= prev {
            return Err(perr(format!("break offsets must increase: {offsets:?}")));
        }
        out.push((o - prev).to_string());
        prev = o;
    }
    Ok(out.join(","))
}

pub fn decode_gaps(text: &str) -> Result<Vec<u64>> {
    let bad = || perr(format!("bad break list {}", py_repr(text)));
    let mut total = 0u64;
    let mut out = Vec::new();
    for g in text.split(',') {
        if g.is_empty() || g.starts_with('0') || !g.bytes().all(|c| c.is_ascii_digit()) {
            return Err(bad());
        }
        total = total.checked_add(g.parse::<u64>().map_err(|_| bad())?).ok_or_else(bad)?;
        out.push(total);
    }
    Ok(out)
}

fn parse_uint(text: &str, bits: u32) -> Result<u64> {
    let v = parse_uint_str(text).filter(|&v| v < (1u64 << bits));
    v.ok_or_else(|| perr(format!("bad {bits}-bit value {}", py_repr(text))))
}

pub fn encode_b64(b: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(b)
}

static B64_LENIENT: LazyLock<base64::engine::GeneralPurpose> = LazyLock::new(|| {
    base64::engine::GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        base64::engine::GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(base64::engine::DecodePaddingMode::RequireCanonical),
    )
});

pub fn decode_b64(text: &str) -> Result<Vec<u8>> {
    B64_LENIENT.decode(text.as_bytes()).map_err(|e| perr(format!("bad base64 value: {e}")))
}

// --- fields ------------------------------------------------------------------------

pub const FIELD_KEYS: [&str; 15] = [
    "ver", "flags", "method", "time", "date", "made", "cdver", "cdtime", "cddate", "iattr", "eattr", "dd", "lextra",
    "cextra", "comment",
];

fn field_values(e: &Entry) -> [String; 15] {
    let p = &e.policy;
    let dd = if p.use_data_descriptor { if p.dd_has_signature { 2 } else { 1 } } else { 0 };
    [
        e.lfh.version_needed.to_string(),
        e.lfh.flags.to_string(),
        e.lfh.method.to_string(),
        e.lfh.dos_time.to_string(),
        e.lfh.dos_date.to_string(),
        e.cd.version_made_by.to_string(),
        e.cd.version_needed.to_string(),
        e.cd.dos_time.to_string(),
        e.cd.dos_date.to_string(),
        e.cd.internal_attr.to_string(),
        e.cd.external_attr.to_string(),
        dd.to_string(),
        encode_bytes(&e.lfh.extra),
        encode_bytes(&e.cd.extra),
        encode_bytes(&e.cd.comment),
    ]
}

/// The decoded values of one entry's fields.
#[derive(Clone)]
struct Vals {
    ver: u16,
    flags: u16,
    method: u16,
    time: u16,
    date: u16,
    made: u16,
    cdver: u16,
    cdtime: u16,
    cddate: u16,
    iattr: u16,
    eattr: u32,
    dd: u16,
    lextra: Vec<u8>,
    cextra: Vec<u8>,
    comment: Vec<u8>,
}

fn decode_field(vals: &mut Vals, key: &str, v: &str) -> Result<bool> {
    match key {
        "ver" => vals.ver = parse_uint(v, 16)? as u16,
        "flags" => vals.flags = parse_uint(v, 16)? as u16,
        "method" => vals.method = parse_uint(v, 16)? as u16,
        "time" => vals.time = parse_uint(v, 16)? as u16,
        "date" => vals.date = parse_uint(v, 16)? as u16,
        "made" => vals.made = parse_uint(v, 16)? as u16,
        "cdver" => vals.cdver = parse_uint(v, 16)? as u16,
        "cdtime" => vals.cdtime = parse_uint(v, 16)? as u16,
        "cddate" => vals.cddate = parse_uint(v, 16)? as u16,
        "iattr" => vals.iattr = parse_uint(v, 16)? as u16,
        "eattr" => vals.eattr = parse_uint(v, 32)? as u32,
        "dd" => {
            let d = parse_uint(v, 16)?;
            if d > 2 {
                return Err(perr(format!("bad dd value {d}")));
            }
            vals.dd = d as u16
        }
        "lextra" => vals.lextra = decode_bytes(v)?,
        "cextra" => vals.cextra = decode_bytes(v)?,
        "comment" => vals.comment = decode_bytes(v)?,
        _ => return Ok(false),
    }
    Ok(true)
}

fn most_common(values: &[&str]) -> String {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for v in values {
        if let Some(c) = counts.iter_mut().find(|(k, _)| k == v) {
            c.1 += 1;
        } else {
            counts.push((v, 1));
        }
    }
    let mut best = 0;
    for (i, c) in counts.iter().enumerate() {
        if c.1 > counts[best].1 {
            best = i;
        }
    }
    counts[best].0.to_string()
}

/// A profile as a pointer writes it: a description of the compressor.
fn valid_profile(s: &str) -> bool {
    crate::profiles::parse_spec(s).is_some()
}

/// The reason for a PROFILE or profile= that is not a description this build
/// can run: a name (pointers from before 1.0 was final) or a newer build's.
pub fn unknown_profile(text: &str) -> Error {
    perr(format!("{OTHER_FORMAT}: its compression profile {} is not a description this build can read", py_repr(text)))
}

fn valid_fallback(s: &str) -> bool {
    // [a-z0-9][a-z0-9.+-]*/[0-9A-Za-z][0-9A-Za-z.+-]*
    let Some((a, b)) = s.split_once('/') else { return false };
    let a = a.as_bytes();
    let b = b.as_bytes();
    !a.is_empty()
        && (a[0].is_ascii_lowercase() || a[0].is_ascii_digit())
        && a[1..].iter().all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || b".+-".contains(&c))
        && !b.is_empty()
        && b[0].is_ascii_alphanumeric()
        && b[1..].iter().all(|&c| c.is_ascii_alphanumeric() || b".+-".contains(&c))
}

pub fn valid_deflate(s: &str) -> bool {
    // (zlib|ng)-[0-9]-[1-9]-(9|1[0-5])-[0-4]
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 5
        && (parts[0] == "zlib" || parts[0] == "ng")
        && parts[1].len() == 1
        && parts[1].as_bytes()[0].is_ascii_digit()
        && parts[2].len() == 1
        && (b'1'..=b'9').contains(&parts[2].as_bytes()[0])
        && matches!(parts[3], "9" | "10" | "11" | "12" | "13" | "14" | "15")
        && parts[4].len() == 1
        && (b'0'..=b'4').contains(&parts[4].as_bytes()[0])
}

pub fn valid_events(s: &str) -> bool {
    // (0|[1-9][0-9]*)[BPSF]+(,[1-9][0-9]*[BPSF]+)*
    for (n, item) in s.split(',').enumerate() {
        let digits = item.bytes().take_while(|c| c.is_ascii_digit()).count();
        let (num, modes) = item.split_at(digits);
        if num.is_empty() || modes.is_empty() || !modes.bytes().all(|c| b"BPSF".contains(&c)) {
            return false;
        }
        if num.starts_with('0') && (n > 0 || num.len() > 1) {
            return false;
        }
    }
    true
}

pub fn valid_codec(s: &str) -> bool {
    // bzip2-[1-9]|lzma-[0-9]e?-[0-9a-f]{8,64}
    if let Some(l) = s.strip_prefix("bzip2-") {
        return l.len() == 1 && (b'1'..=b'9').contains(&l.as_bytes()[0]);
    }
    if let Some(rest) = s.strip_prefix("lzma-") {
        let b = rest.as_bytes();
        if b.is_empty() || !b[0].is_ascii_digit() {
            return false;
        }
        let mut i = 1;
        if b.get(i) == Some(&b'e') {
            i += 1;
        }
        if b.get(i) != Some(&b'-') {
            return false;
        }
        let h = &b[i + 1..];
        return (8..=64).contains(&h.len()) && h.iter().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c));
    }
    false
}

fn valid_tree(s: &str) -> bool {
    // SHA-1 repositories only: the container and libgit2 here know no other
    s.len() == 40 && s.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn valid_hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

// --- whole pointer ---------------------------------------------------------------

/// The pointer text. `profile` is a profile name, FALLBACK_PROFILE or
/// ORIGINAL_PROFILE; `fallback` names the tool that made preflate corrections.
pub fn write(
    tree_oid: &str,
    doc_hash: &str,
    profile: &str,
    entries: &[Entry],
    fallback: Option<&str>,
    archive_comment: &[u8],
    layout: bool,
) -> Result<String> {
    if let Some(f) = fallback
        && (profile == ORIGINAL_PROFILE || !valid_fallback(f))
    {
        return Err(perr(format!("bad FALLBACK {} for PROFILE {}", py_repr(f), py_repr(profile))));
    }
    let head = [
        format!("{POINTER_MAGIC} {POINTER_NOTICE}"),
        format!("VERSION {}", format_version(VERSION)),
        format!("TREE {tree_oid}"),
        format!("HASH {doc_hash}"),
        format!("PROFILE {profile}"),
    ];
    if profile == ORIGINAL_PROFILE {
        return Ok(head.join("\n") + "\n");
    }
    if entries.is_empty() {
        return Err(perr("a document without zip entries cannot be recorded"));
    }
    let rows: Vec<[String; 15]> = entries.iter().map(field_values).collect();
    let defaults: Vec<String> =
        (0..15).map(|k| most_common(&rows.iter().map(|r| r[k].as_str()).collect::<Vec<_>>())).collect();
    let mut lines: Vec<String> = head.to_vec();
    if let Some(f) = fallback.filter(|f| !f.is_empty()) {
        lines.push(format!("FALLBACK {f}"));
    }
    if !archive_comment.is_empty() || layout {
        let mut items = Vec::new();
        if !archive_comment.is_empty() {
            items.push(format!("comment={}", encode_bytes(archive_comment)));
        }
        if layout {
            items.push("layout=1".to_string());
        }
        lines.push(format!("ARCHIVE {}", items.join(" ")));
    }
    lines.push(format!(
        "DEFAULTS {}",
        FIELD_KEYS.iter().zip(&defaults).map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" ")
    ));
    for (n, (e, r)) in entries.iter().zip(&rows).enumerate() {
        let mut parts = vec![encode_name(&e.name_raw)?];
        for k in 0..15 {
            if r[k] != defaults[k] {
                parts.push(format!("{}={}", FIELD_KEYS[k], r[k]));
            }
        }
        let pol = &e.policy;
        let bad_entry = |what: &str| perr(format!("{what} {}", py_repr(&e.name)));
        if let Some(own) = pol.profile.as_deref().filter(|p| !p.is_empty()) {
            if own == profile
                || own == FALLBACK_PROFILE
                || own == ORIGINAL_PROFILE
                || !valid_profile(own)
                || pol.preflate.is_some()
                || pol.raw
            {
                return Err(perr(format!("bad profile {} for entry {}", py_repr(own), py_repr(&e.name))));
            }
            parts.push(format!("profile={own}"));
        }
        if !pol.flush_offsets.is_empty() {
            let key = if pol.break_kind == BREAK_FULL { "flush" } else { "breaks" };
            parts.push(format!("{key}={}", encode_gaps(&pol.flush_offsets)?));
        }
        if let Some(pre) = &pol.preflate {
            if fallback.is_none_or(|f| f.is_empty()) {
                return Err(perr("preflate corrections without a FALLBACK line"));
            }
            parts.push(format!("preflate={}", encode_b64(pre)));
        }
        if pol.raw {
            if !pol.flush_offsets.is_empty() || pol.preflate.is_some() {
                return Err(bad_entry("raw entry also has breaks or preflate data:"));
            }
            parts.push("raw=1".to_string());
        }
        if let Some(d) = pol.deflate.as_deref().filter(|d| !d.is_empty()) {
            if !valid_deflate(d)
                || !pol.flush_offsets.is_empty()
                || pol.preflate.is_some()
                || pol.raw
                || pol.profile.as_deref().is_some_and(|p| !p.is_empty())
            {
                return Err(bad_entry("bad deflate model for entry"));
            }
            parts.push(format!("deflate={d}"));
            if !pol.events.is_empty() {
                if !valid_events(&pol.events) {
                    return Err(bad_entry("bad events for entry"));
                }
                parts.push(format!("events={}", pol.events));
            }
            if pol.residual {
                parts.push("residual=1".to_string());
            }
        } else if let Some(c) = pol.codec.as_deref().filter(|c| !c.is_empty()) {
            if !valid_codec(c)
                || !pol.flush_offsets.is_empty()
                || !pol.events.is_empty()
                || pol.preflate.is_some()
                || pol.raw
                || pol.profile.as_deref().is_some_and(|p| !p.is_empty())
            {
                return Err(bad_entry("bad codec for entry"));
            }
            parts.push(format!("codec={c}"));
            if pol.residual {
                parts.push("residual=1".to_string());
            }
        } else if !pol.events.is_empty() || pol.residual {
            return Err(bad_entry("events or residual without a model for"));
        }
        if pol.opaque {
            if !pol.flush_offsets.is_empty()
                || pol.preflate.is_some()
                || pol.raw
                || pol.profile.as_deref().is_some_and(|p| !p.is_empty())
                || pol.deflate.as_deref().is_some_and(|p| !p.is_empty())
                || pol.codec.as_deref().is_some_and(|p| !p.is_empty())
                || pol.part.is_some()
            {
                return Err(bad_entry("opaque entry has other attributes:"));
            }
            parts.push("opaque=1".to_string());
        }
        if let Some(p) = pol.part {
            if p != n {
                return Err(perr(format!("part={p} on entry {n}")));
            }
            parts.push(format!("part={n}"));
        }
        lines.push(format!("ENTRY {}", parts.join(" ")));
    }
    Ok(lines.join("\n") + "\n")
}

pub fn is_pointer(data: &[u8]) -> bool {
    data.starts_with(POINTER_MAGIC.as_bytes())
}

fn entry_from_values(name_raw: Vec<u8>, p: &Vals, kind: u8, offs: Vec<u64>) -> Entry {
    let name = decode_zip_name(&name_raw, p.flags);
    let is_dir = name_raw.ends_with(b"/");
    let break_kind = if offs.is_empty() { BREAK_NONE } else { kind };
    Entry {
        name,
        name_raw,
        is_dir,
        lfh: Lfh {
            version_needed: p.ver,
            flags: p.flags,
            method: p.method,
            dos_time: p.time,
            dos_date: p.date,
            extra: p.lextra.clone(),
        },
        cd: Cd {
            version_made_by: p.made,
            version_needed: p.cdver,
            dos_time: p.cdtime,
            dos_date: p.cddate,
            internal_attr: p.iattr,
            external_attr: p.eattr,
            extra: p.cextra.clone(),
            comment: p.comment.clone(),
        },
        policy: Policy {
            use_data_descriptor: p.dd > 0,
            dd_has_signature: p.dd == 2,
            flush_offsets: offs,
            break_kind,
            ..Default::default()
        },
    }
}

pub fn parse(text: &str) -> Result<Pointer> {
    if text.len() > crate::MAX_POINTER_BYTES {
        return Err(perr(format!("pointer is larger than {} bytes", crate::MAX_POINTER_BYTES)));
    }
    let mut field_bytes = 0usize;
    let mut lines: Vec<&str> = text.split('\n').map(|l| l.trim_end_matches('\r')).collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    if lines.is_empty() || !lines[0].starts_with(POINTER_MAGIC) {
        return Err(perr("not a zippy pointer"));
    }
    if lines.len() < 2 || !lines[1].starts_with("VERSION ") {
        return Err(perr("pointer has no VERSION line"));
    }
    let version = parse_version(&lines[1]["VERSION ".len()..])?;
    check_version(version)?;
    // A minor this build does not know may add lines and keys it can ignore.
    let known_minor = if version.0 == VERSION.0 { VERSION.1 } else { 0 };
    let newer_minor = version.1 > known_minor;
    let unknown = |what: String| -> Result<()> {
        if !newer_minor {
            return Err(perr(format!("unknown {what} in a {} pointer", format_version(version))));
        }
        Ok(())
    };

    let mut head: Vec<(&str, &str)> = Vec::new();
    let get = |head: &Vec<(&str, &str)>, k: &str| head.iter().find(|(h, _)| *h == k).map(|(_, v)| v.to_string());
    let mut defaults: Option<Vals> = None;
    let mut archive: Option<(Vec<u8>, bool)> = None;
    let mut entries: Vec<Entry> = Vec::new();
    for (idx, line) in lines[2..].iter().enumerate() {
        let n = idx + 3;
        let (key, sep, rest) = match line.split_once(' ') {
            Some((k, r)) => (k, true, r),
            None => (*line, false, ""),
        };
        match key {
            "TREE" | "HASH" | "PROFILE" | "FALLBACK" => {
                if head.iter().any(|(h, _)| *h == key) || !sep || rest.is_empty() {
                    return Err(perr(format!("line {n}: duplicate or empty {key}")));
                }
                head.push((key, rest));
            }
            "ARCHIVE" => {
                if archive.is_some() || defaults.is_some() {
                    return Err(perr(format!("line {n}: ARCHIVE must come once, before DEFAULTS")));
                }
                let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
                let mut a = (Vec::new(), false);
                for kv in rest.split(' ') {
                    let Some((k, v)) = kv.split_once('=') else {
                        return Err(perr(format!("line {n}: bad ARCHIVE item {}", py_repr(kv))));
                    };
                    if !seen.insert(k) {
                        return Err(perr(format!("line {n}: bad ARCHIVE item {}", py_repr(kv))));
                    }
                    match k {
                        "comment" => a.0 = decode_bytes(v)?,
                        "layout" => {
                            if v != "1" {
                                return Err(perr(format!("bad flag value {}", py_repr(v))));
                            }
                            a.1 = true
                        }
                        _ => unknown(format!("ARCHIVE key {}", py_repr(k)))?,
                    }
                }
                archive = Some(a);
            }
            "DEFAULTS" => {
                if defaults.is_some() || !entries.is_empty() {
                    return Err(perr(format!("line {n}: DEFAULTS must come once, before the entries")));
                }
                let mut raw: Vec<(&str, &str)> = Vec::new();
                for kv in rest.split(' ') {
                    let Some((k, v)) = kv.split_once('=') else {
                        return Err(perr(format!("line {n}: bad DEFAULTS item {}", py_repr(kv))));
                    };
                    if raw.iter().any(|(r, _)| *r == k) {
                        return Err(perr(format!("line {n}: bad DEFAULTS item {}", py_repr(kv))));
                    }
                    if FIELD_KEYS.contains(&k) {
                        raw.push((k, v));
                    } else {
                        unknown(format!("DEFAULTS key {}", py_repr(k)))?;
                    }
                }
                let missing: Vec<&str> =
                    FIELD_KEYS.iter().copied().filter(|k| !raw.iter().any(|(r, _)| r == k)).collect();
                if !missing.is_empty() {
                    return Err(perr(format!("line {n}: DEFAULTS lacks {}", missing.join(", "))));
                }
                let mut vals = Vals {
                    ver: 0,
                    flags: 0,
                    method: 0,
                    time: 0,
                    date: 0,
                    made: 0,
                    cdver: 0,
                    cdtime: 0,
                    cddate: 0,
                    iattr: 0,
                    eattr: 0,
                    dd: 0,
                    lextra: vec![],
                    cextra: vec![],
                    comment: vec![],
                };
                for k in FIELD_KEYS {
                    let v = raw.iter().find(|(r, _)| *r == k).unwrap().1;
                    decode_field(&mut vals, k, v)?;
                }
                defaults = Some(vals);
            }
            "ENTRY" => {
                let Some(defs) = &defaults else {
                    return Err(perr(format!("line {n}: ENTRY before DEFAULTS")));
                };
                if entries.len() >= crate::util::MAX_ENTRIES {
                    return Err(perr(format!("more than {} entries", crate::util::MAX_ENTRIES)));
                }
                let mut items = rest.split(' ');
                let name = items.next().unwrap_or("");
                let mut vals = defs.clone();
                let (mut kind, mut offs) = (BREAK_NONE, Vec::new());
                let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
                let (mut pre, mut raw, mut prof) = (None, false, None);
                let (mut dfl, mut evs, mut resid) = (None, String::new(), false);
                let (mut codec, mut part, mut opaque) = (None, None, false);
                for kv in items {
                    let Some((k, v)) = kv.split_once('=') else {
                        return Err(perr(format!("line {n}: bad ENTRY item {}", py_repr(kv))));
                    };
                    if !seen.insert(k) {
                        return Err(perr(format!("line {n}: bad ENTRY item {}", py_repr(kv))));
                    }
                    if decode_field(&mut vals, k, v)? {
                        continue;
                    }
                    match k {
                        "flush" | "breaks" => {
                            if !offs.is_empty() {
                                return Err(perr(format!("line {n}: both flush and breaks")));
                            }
                            kind = if k == "flush" { BREAK_FULL } else { BREAK_BLOCK };
                            offs = decode_gaps(v)?;
                        }
                        "preflate" => pre = Some(decode_b64(v)?),
                        "raw" => {
                            if v != "1" {
                                return Err(perr(format!("line {n}: bad raw value {}", py_repr(v))));
                            }
                            raw = true;
                        }
                        "profile" => {
                            if !valid_profile(v)
                                || v == FALLBACK_PROFILE
                                || v == ORIGINAL_PROFILE
                                || get(&head, "PROFILE").as_deref() == Some(v)
                            {
                                return Err(if valid_profile(v) || v == FALLBACK_PROFILE || v == ORIGINAL_PROFILE {
                                    perr(format!("line {n}: bad profile {}", py_repr(v)))
                                } else {
                                    unknown_profile(v)
                                });
                            }
                            prof = Some(v.to_string());
                        }
                        "deflate" => {
                            if !valid_deflate(v) {
                                return Err(perr(format!("line {n}: bad deflate model {}", py_repr(v))));
                            }
                            dfl = Some(v.to_string());
                        }
                        "events" => {
                            if !valid_events(v) {
                                return Err(perr(format!("line {n}: bad events {}", py_repr(v))));
                            }
                            evs = v.to_string();
                        }
                        "residual" => {
                            if v != "1" {
                                return Err(perr(format!("line {n}: bad residual value {}", py_repr(v))));
                            }
                            resid = true;
                        }
                        "codec" => {
                            if !valid_codec(v) {
                                return Err(perr(format!("line {n}: bad codec {}", py_repr(v))));
                            }
                            codec = Some(v.to_string());
                        }
                        "part" => {
                            if v != entries.len().to_string() {
                                return Err(perr(format!("line {n}: part={v} is not this entry's position")));
                            }
                            part = Some(entries.len());
                        }
                        "opaque" => {
                            if v != "1" {
                                return Err(perr(format!("line {n}: bad opaque value {}", py_repr(v))));
                            }
                            opaque = true;
                        }
                        _ => unknown(format!("ENTRY key {}", py_repr(k)))?,
                    }
                }
                let count = [pre.is_some(), !offs.is_empty(), raw, dfl.is_some(), codec.is_some(), opaque]
                    .iter()
                    .filter(|b| **b)
                    .count();
                if count > 1 {
                    return Err(perr(format!(
                        "line {n}: more than one of flush/breaks, preflate, deflate, codec, opaque, raw"
                    )));
                }
                if prof.is_some() && (pre.is_some() || raw || dfl.is_some() || codec.is_some() || opaque) {
                    return Err(perr(format!("line {n}: profile with preflate, deflate, codec, opaque or raw")));
                }
                if (dfl.is_none() && !evs.is_empty()) || (dfl.is_none() && codec.is_none() && resid) {
                    return Err(perr(format!("line {n}: events or residual without a model")));
                }
                if opaque && part.is_some() {
                    return Err(perr(format!("line {n}: opaque with part")));
                }
                // every entry carries its own copy of these, defaults included
                field_bytes += vals.lextra.len() + vals.cextra.len() + vals.comment.len();
                if field_bytes > crate::util::MAX_POINTER_FIELD_BYTES {
                    return Err(perr(format!(
                        "the entries' extra fields and comments add up to more than {} MiB",
                        crate::util::MAX_POINTER_FIELD_BYTES >> 20
                    )));
                }
                let name = decode_name(name)?;
                if name.len() > 0xFFFF {
                    return Err(perr(format!("line {n}: an entry name is longer than 65535 bytes")));
                }
                let mut ent = entry_from_values(name, &vals, kind, offs);
                ent.policy.preflate = pre;
                ent.policy.raw = raw;
                ent.policy.profile = prof;
                ent.policy.deflate = dfl;
                ent.policy.events = evs;
                ent.policy.residual = resid;
                ent.policy.codec = codec;
                ent.policy.part = part;
                ent.policy.opaque = opaque;
                entries.push(ent);
            }
            _ => unknown(format!("line {}", py_repr(key)))?,
        }
    }
    for key in ["TREE", "HASH", "PROFILE"] {
        if get(&head, key).is_none() {
            return Err(perr(format!("pointer has no {key} line")));
        }
    }
    let tree = get(&head, "TREE").unwrap();
    let hash = get(&head, "HASH").unwrap();
    let profile = get(&head, "PROFILE").unwrap();
    if !valid_tree(&tree) {
        return Err(perr(format!("bad TREE {}", py_repr(&tree))));
    }
    if !valid_hash(&hash) {
        return Err(perr(format!("bad HASH {}", py_repr(&hash))));
    }
    if profile != ORIGINAL_PROFILE && profile != FALLBACK_PROFILE && !valid_profile(&profile) {
        return Err(unknown_profile(&profile));
    }
    let fallback = get(&head, "FALLBACK");
    if profile == ORIGINAL_PROFILE {
        if !entries.is_empty() || defaults.is_some() || archive.is_some() || fallback.is_some() {
            return Err(perr("PROFILE original takes no DEFAULTS, ENTRY, ARCHIVE or FALLBACK lines"));
        }
        return Ok(Pointer {
            version,
            tree,
            hash,
            profile,
            entries,
            fallback: None,
            archive_comment: vec![],
            layout: false,
        });
    }
    if entries.is_empty() {
        return Err(perr("pointer has no entries"));
    }
    if entries.iter().any(|e| e.policy.profile.as_deref() == Some(profile.as_str())) {
        return Err(perr("an entry repeats the PROFILE line's profile"));
    }
    if let Some(f) = &fallback {
        if !valid_fallback(f) {
            return Err(perr(format!("bad FALLBACK {} for PROFILE {}", py_repr(f), py_repr(&profile))));
        }
    } else if entries.iter().any(|e| e.policy.preflate.is_some()) {
        return Err(perr("preflate corrections without a FALLBACK line"));
    }
    let (archive_comment, layout) = archive.unwrap_or_default();
    Ok(Pointer { version, tree, hash, profile, entries, fallback, archive_comment, layout })
}

/// The TREE line of a pointer, without parsing the rest.
pub fn tree_of_pointer(data: &[u8]) -> Option<String> {
    if data.len() > crate::MAX_POINTER_BYTES || !is_pointer(data) {
        return None;
    }
    let text = String::from_utf8_lossy(data);
    for line in text.lines().take(8) {
        if let Some(t) = line.strip_prefix("TREE ") {
            return Some(t.trim().to_string());
        }
    }
    None
}
