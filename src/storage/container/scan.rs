//! Finding the pointers in commits and trees.

use std::collections::HashSet;
use std::path::Path;

use git2::{Commit, ObjectType, Oid, Repository, Tree};

use crate::git::{self, MODE_FILE, MODE_LINK, MODE_PROGRAM};
use crate::limits;
use crate::pointer;
use crate::text;
use crate::util::{Error, Result};

/// What a blob is to zippy.
pub enum BlobKind {
    /// A pointer, with its parts tree.
    Pointer(Oid),
    /// Starts like a pointer, but names no usable parts tree; the reason.
    Unreadable(Error),
    /// Any other content.
    Other,
}

/// The reason why a blob of this size is no pointer.
fn too_large() -> Error {
    Error::new(format!("larger than {} bytes", limits::MAX_POINTER_BYTES))
}

/// What the blob `id` is. `maybe_big` is asked only about a blob too large for a
/// pointer: whether to open it all the same.
pub fn blob_kind<F: FnOnce() -> bool>(repo: &Repository, id: Oid, maybe_big: F) -> BlobKind {
    let Ok(odb) = repo.odb() else { return BlobKind::Other };
    let Ok((size, ObjectType::Blob)) = odb.read_header(id) else { return BlobKind::Other };
    if size > limits::MAX_POINTER_BYTES {
        // Too large to be a pointer this extension reads. Only a file zippy
        // filters is opened to see whether it was meant as one.
        return if maybe_big() && is_big_pointer(repo, id) {
            BlobKind::Unreadable(too_large())
        } else {
            BlobKind::Other
        };
    }
    let Ok(blob) = odb.read(id) else { return BlobKind::Other };
    if !pointer::is_pointer(blob.data()) {
        return BlobKind::Other;
    }
    match named_tree(blob.data()) {
        Ok(tree) => BlobKind::Pointer(tree),
        Err(why) => BlobKind::Unreadable(why),
    }
}

/// The parts tree a pointer names, or why it names none this build can use.
fn named_tree(data: &[u8]) -> Result<Oid> {
    let text = pointer::tree_line(data).ok_or_else(|| Error::new("no TREE line".into()))?;
    let tree = git::full_oid(&text).ok_or_else(|| Error::new(format!("bad TREE {}", text::quoted(&text))))?;
    check_profile(data)?;
    Ok(tree)
}

/// Whether the content of a blob starts like a pointer, whatever its size.
fn is_big_pointer(repo: &Repository, id: Oid) -> bool {
    repo.find_blob(id).is_ok_and(|blob| pointer::is_pointer(blob.content()))
}

/// Whether this build can read the pointer's PROFILE line; it cannot when that
/// is a name instead of a description (a pointer from before format 1.0 was
/// final). Without the line the full parse, at checkout, says what is wrong.
fn check_profile(data: &[u8]) -> Result<()> {
    let line = data.split(|&byte| byte == b'\n').take(8).find_map(|bytes| bytes.strip_prefix(b"PROFILE "));
    let Some(bytes) = line else { return Ok(()) };
    pointer::parse_main_profile(String::from_utf8_lossy(bytes).trim_end_matches('\r')).map(|_| ())
}

/// Whether `path` has filter=zippy (working tree, index, then HEAD's
/// .gitattributes, so a bare repository answers too).
pub fn zippy_filtered(repo: &Repository, path: &str) -> bool {
    // GIT_ATTR_CHECK_INCLUDE_HEAD (1 << 3), not named by git2's flags
    let flags = git2::AttrCheckFlags::from_bits_retain(git2::AttrCheckFlags::FILE_THEN_INDEX.bits() | (1 << 3));
    matches!(repo.get_attr(Path::new(path), "filter", flags), Ok(Some("zippy")))
}

/// A usable pointer.
pub struct PointerAt {
    /// the document's path
    pub path: String,
    /// its parts tree
    pub tree: Oid,
}

/// A pointer that names no usable parts tree.
pub struct UnreadableAt {
    /// the document's path
    pub path: String,
    /// what is wrong with it
    pub why: Error,
}

/// The documents found in a commit or a tree.
#[derive(Default)]
pub struct Found {
    /// the usable pointers
    pub pointers: Vec<PointerAt>,
    /// the others
    pub unreadable: Vec<UnreadableAt>,
    /// paths of filter=zippy files whose blob is not a pointer (committed
    /// without zippy); only a whole tree is searched for them
    pub plain: Vec<String>,
}

impl Found {
    /// How many there are.
    fn len(&self) -> usize {
        self.pointers.len() + self.unreadable.len() + self.plain.len()
    }

    /// Add what the blob at `path` is; false when it is no pointer.
    fn add(&mut self, path: &str, kind: BlobKind) -> bool {
        match kind {
            BlobKind::Pointer(tree) => self.pointers.push(PointerAt { path: path.to_owned(), tree }),
            BlobKind::Unreadable(why) => self.unreadable.push(UnreadableAt { path: path.to_owned(), why }),
            BlobKind::Other => return false,
        }
        true
    }
}

/// The pointers the commit adds or changes.
pub fn scan_commit(repo: &Repository, commit: &Commit) -> Result<Found> {
    let tree = commit.tree()?;
    let parent = commit.parent(0).ok().map(|before| before.tree()).transpose()?;
    let mut changes = Changes { repo, blobs: Vec::new(), left: VERIFY_ENTRIES, seen: HashSet::new() };
    changes.walk(parent.as_ref(), &tree, "", 0).map_err(|err| Error::new(format!("commit {}: {err}", commit.id())))?;
    let mut found = Found::default();
    for (path, id) in changes.blobs {
        found.add(&path, blob_kind(repo, id, || zippy_filtered(repo, &path)));
    }
    Ok(found)
}

/// The blobs a tree has that another has not at the same path (added or
/// changed files), by a walk of the two trees. Not git's diff: a commit can
/// list one subtree at every level, which is a few objects and billions of
/// paths. Entries and depth are limited as in verify, and a pair of
/// subtrees compared once is not compared again wherever else it is listed
/// (it holds the same blobs there).
struct Changes<'repo> {
    /// where the trees are
    repo: &'repo Repository,
    /// what was found: path and blob
    blobs: Vec<(String, Oid)>,
    /// entries it may still look at
    left: usize,
    /// the pairs of subtrees compared
    seen: HashSet<(Oid, Oid)>,
}

impl Changes<'_> {
    /// Compares two trees whose path is `prefix`, `depth` folders down.
    fn walk(&mut self, old: Option<&Tree>, new: &Tree, prefix: &str, depth: usize) -> Result<()> {
        for entry in new {
            if self.left == 0 || depth > VERIFY_DEPTH {
                return Err(Error::new(format!(
                    "it changes more than {VERIFY_ENTRIES} files or has more than {VERIFY_DEPTH} folder levels; not read"
                )));
            }
            let was = old.and_then(|tree| tree.get_name_bytes(entry.name_bytes()));
            if was.as_ref().is_some_and(|before| before.id() == entry.id() && before.filemode() == entry.filemode()) {
                continue;
            }
            let path = format!("{prefix}{}", String::from_utf8_lossy(entry.name_bytes()));
            self.left = self.left.saturating_sub(1 + path.len() / 64);
            match entry.kind() {
                Some(ObjectType::Tree) => {
                    let before = was
                        .filter(|known| known.kind() == Some(ObjectType::Tree))
                        .and_then(|known| self.repo.find_tree(known.id()).ok());
                    if self.seen.insert((before.as_ref().map_or_else(Oid::zero, Tree::id), entry.id())) {
                        let tree = self.repo.find_tree(entry.id())?;
                        self.walk(before.as_ref(), &tree, &format!("{path}/"), depth + 1)?;
                    }
                }
                Some(ObjectType::Blob) if matches!(entry.filemode(), MODE_FILE | MODE_PROGRAM) => {
                    self.blobs.push((path, entry.id()));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// verify reads a commit somebody else may have written: more entries or
/// folder levels than this is not a tree to walk to its end.
const VERIFY_ENTRIES: usize = 5_000_000;

/// The folder levels that go with `VERIFY_ENTRIES`.
const VERIFY_DEPTH: usize = 512;

/// The documents of a whole tree.
pub fn documents_in(repo: &Repository, tree: &Tree) -> Result<Found> {
    let mut search = Search { repo, found: Found::default(), left: VERIFY_ENTRIES, nothing: HashSet::new() };
    search.walk(tree, "", 0)?;
    Ok(search.found)
}

/// `documents_in` at work.
struct Search<'repo> {
    /// where the tree is
    repo: &'repo Repository,
    /// what was found so far
    found: Found,
    /// entries it may still look at
    left: usize,
    /// Subtrees walked that hold nothing to report. One listed again (a tree can
    /// list the same subtree at every level: a few objects, billions of files) is
    /// not walked again. It holds no pointer wherever it is; only the note about
    /// a plain document could differ there, by .gitattributes.
    nothing: HashSet<Oid>,
}

impl Search<'_> {
    /// Looks through a tree whose path is `prefix`, `depth` folders down.
    fn walk(&mut self, tree: &Tree, prefix: &str, depth: usize) -> Result<()> {
        for entry in tree {
            if self.left == 0 || depth > VERIFY_DEPTH {
                return Err(Error::new(format!(
                    "the revision has more than {VERIFY_ENTRIES} files or more than {VERIFY_DEPTH} folder levels; not verified"
                )));
            }
            // a long path costs what it takes to build and keep
            let path = format!("{prefix}{}", String::from_utf8_lossy(entry.name_bytes()));
            self.left = self.left.saturating_sub(1 + path.len() / 64);
            match entry.kind() {
                Some(ObjectType::Tree) if !self.nothing.contains(&entry.id()) => {
                    let before = self.found.len();
                    self.walk(&self.repo.find_tree(entry.id())?, &format!("{path}/"), depth + 1)?;
                    if before == self.found.len() {
                        self.nothing.insert(entry.id());
                    }
                }
                Some(ObjectType::Blob) if entry.filemode() != MODE_LINK => {
                    let kind = blob_kind(self.repo, entry.id(), || false);
                    if !self.found.add(&path, kind) && zippy_filtered(self.repo, &path) {
                        // too large to be read as a pointer, but written as one
                        if is_big_pointer(self.repo, entry.id()) {
                            self.found.unreadable.push(UnreadableAt { path, why: too_large() });
                        } else {
                            self.found.plain.push(path);
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}
