//! The pointer file git stores in place of a document: format 1.0, one fact
//! per line. Writer and parser; the specification is
//! docs/reference/pointer-format.md.

mod parse;
mod write;

pub use parse::{parse, parse_main_profile};
pub use write::write;

use std::fmt;

use git2::Oid;

use crate::compression::breaks::Breaks;
use crate::compression::profiles::Profile;
use crate::compression::settings::Model;
use crate::git;
use crate::limits;
use crate::util::Error;

/// The first word of every pointer: how one is told from a document.
pub const POINTER_MAGIC: &str = "ZIPPY-POINTER";

/// The rest of the first line, for people who find a pointer where they expected a document.
pub const POINTER_NOTICE: &str = "git-zippy document; run 'git zippy install', then 'git zippy checkout'";

/// The version this build writes. It reads every major from `OLDEST_MAJOR` up
/// to this one: a document stored with any earlier pointer still checks out.
pub const VERSION: (u64, u64) = (1, 0);

/// The first major version that was released.
pub const OLDEST_MAJOR: u64 = 1;

/// What to do about an `ErrorKind::OtherFormat`; printed once after the reasons.
pub const OTHER_FORMAT_HINT: &str = "A pointer of another format was written by an earlier build. To rewrite it: check the document out with the build that wrote the pointer (or put a copy of the document at its path), then run with this build: git add --renormalize -- <path>";

/// What the PROFILE line says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MainProfile {
    /// `original`: the document is stored whole, not unpacked.
    Original,
    /// `fallback`: no profile rebuilds the parts, each entry says itself how it was compressed.
    Fallback,
    /// The compressor of every part whose entry says nothing else.
    Known(Profile),
}

impl fmt::Display for MainProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MainProfile::Original => f.write_str("original"),
            MainProfile::Fallback => f.write_str("fallback"),
            MainProfile::Known(profile) => profile.fmt(f),
        }
    }
}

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

/// What stands after an entry's data: its checksum and sizes, for programs
/// that did not know them when they wrote the header.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DataDescriptor {
    /// Nothing; the header has them.
    #[default]
    None,
    /// The numbers alone.
    Bare,
    /// The numbers after a signature, which zip leaves optional.
    Signed,
}

/// How to get an entry's stored bytes back from its plain ones.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Recipe {
    /// Compress them with a profile.
    Profile {
        /// the part's own profile, when it is not the PROFILE line's
        own: Option<Profile>,
        /// where the compressor was interrupted
        breaks: Breaks,
    },
    /// Compress them with a compressor that was deduced for this part.
    Model {
        /// that compressor
        model: Model,
        /// it comes close only: a patch in the parts tree does the rest
        residual: bool,
    },
    /// Let preflate-rs rebuild the stream from these corrections.
    Preflate(Vec<u8>),
    /// Take them from the parts tree: the entry could not be unpacked.
    Opaque,
}

impl Default for Recipe {
    /// The PROFILE line's compressor, never interrupted; also for a part that is not compressed.
    fn default() -> Self {
        Recipe::Profile { own: None, breaks: Breaks::None }
    }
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
    /// What follows the data.
    pub descriptor: DataDescriptor,
    /// How to rebuild the data.
    pub recipe: Recipe,
    /// The entry's position, when its name cannot be a path in the parts tree.
    pub part: Option<usize>,
}

/// All that a pointer says.
#[derive(Clone, Debug)]
pub struct Pointer {
    /// Major and minor version of the format it is written in.
    pub version: (u64, u64),
    /// Id of the git tree that holds the unpacked parts.
    pub tree: Oid,
    /// SHA-256 of the document, in hex.
    pub hash: String,
    /// The PROFILE line.
    pub profile: MainProfile,
    /// The entries, in the order of the zip.
    pub entries: Vec<Entry>,
    /// Name and version of the tool that made the preflate corrections.
    pub fallback: Option<String>,
    /// The comment of the whole zip.
    pub archive_comment: Vec<u8>,
    /// The parts tree has a patch for headers and bytes between the entries.
    pub layout: bool,
}

impl Pointer {
    /// The pointer of a document that is stored whole in `tree`.
    pub fn original(tree: Oid, hash: String) -> Pointer {
        Pointer {
            version: VERSION,
            tree,
            hash,
            profile: MainProfile::Original,
            entries: Vec::new(),
            fallback: None,
            archive_comment: Vec::new(),
            layout: false,
        }
    }
}

/// The names of the header fields, in the order in which DEFAULTS lists them.
pub const FIELD_KEYS: [&str; 15] = [
    "ver", "flags", "method", "time", "date", "made", "cdver", "cdtime", "cddate", "iattr", "eattr", "dd", "lextra",
    "cextra", "comment",
];

/// An error with this message.
pub fn perr<S: Into<String>>(msg: S) -> Error {
    Error::new(msg.into())
}

/// A version as the VERSION line has it.
pub fn format_version(version: (u64, u64)) -> String {
    format!("{}.{}", version.0, version.1)
}

/// Whether the byte stands for itself in an entry name; others are escaped.
pub fn is_safe(byte: u8) -> bool {
    (0x21..0x7F).contains(&byte) && byte != b'%'
}

/// Whether the data is a pointer, judged by its first word.
pub fn is_pointer(data: &[u8]) -> bool {
    data.starts_with(POINTER_MAGIC.as_bytes())
}

/// The text of a pointer's TREE line, without parsing the rest.
pub fn tree_line(data: &[u8]) -> Option<String> {
    if data.len() > limits::MAX_POINTER_BYTES || !is_pointer(data) {
        return None;
    }
    let text = String::from_utf8_lossy(data);
    text.lines().take(8).find_map(|line| line.strip_prefix("TREE ")).map(|oid| oid.trim().to_owned())
}

/// The parts tree a pointer names, without parsing the rest.
pub fn tree_of_pointer(data: &[u8]) -> Option<Oid> {
    git::full_oid(&tree_line(data)?)
}

#[cfg(test)]
mod tests;
