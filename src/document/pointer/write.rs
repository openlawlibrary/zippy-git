//! Writing a pointer.

use std::array;
use std::fmt::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose;

use crate::compression::breaks::Breaks;
use crate::document::pointer::{
    Entry, FIELD_KEYS, ORIGINAL_PROFILE, POINTER_MAGIC, POINTER_NOTICE, VERSION, format_version, is_safe, perr,
};
use crate::util::{Result, best_effort};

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
    let policy = &entry.policy;
    if let Some(own) = &policy.profile {
        parts.push(format!("profile={own}"));
    }
    match &policy.breaks {
        Breaks::None => {}
        Breaks::FullFlushes(offsets) => parts.push(format!("flush={}", encode_gaps(offsets))),
        Breaks::BlockEnds(offsets) => parts.push(format!("breaks={}", encode_gaps(offsets))),
    }
    if let Some(corrections) = &policy.preflate {
        parts.push(format!("preflate={}", encode_b64(corrections)));
    }
    if let Some(deflate) = &policy.deflate {
        parts.push(format!("deflate={deflate}"));
    }
    if !policy.events.is_empty() {
        parts.push(format!("events={}", policy.events));
    }
    if policy.residual {
        parts.push("residual=1".to_owned());
    }
    if policy.opaque {
        parts.push("opaque=1".to_owned());
    }
    if let Some(part) = policy.part {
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
