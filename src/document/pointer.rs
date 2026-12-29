//! The pointer file git stores in place of a document: format 1.0, one fact
//! per line. Writer and parser; the specification is
//! docs/reference/pointer-format.md.

mod parse;
mod write;

pub use parse::{parse, unknown_profile};
pub use write::write;

use crate::util::{self, Error};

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
pub fn perr<S: Into<String>>(msg: S) -> Error {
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
pub fn is_safe(byte: u8) -> bool {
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

#[cfg(test)]
mod tests;
