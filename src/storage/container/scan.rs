//! Finding the pointers in commits and trees.

use std::collections::HashSet;
use std::path::Path;

use git2::{Commit, ObjectType, Oid, Repository, Tree};

use crate::compression::profiles;
use crate::document::pointer::{self, tree_of_pointer};
use crate::git::{MODE_FILE, MODE_LINK, MODE_PROGRAM};
use crate::limits;
use crate::storage::container::trees::is_oid;
use crate::text;
use crate::util::{Error, Result};

/// What a blob is to zippy.
pub enum BlobKind {
    /// A pointer, with its parts tree oid.
    Pointer(String),
    /// Starts like a pointer, but names no usable parts tree; the reason.
    Unreadable(String),
    /// Any other content.
    Other,
}

/// What the blob `id` is. `maybe_big` is asked only about a blob too large for a
/// pointer: whether to open it all the same.
pub fn blob_kind<F: FnOnce() -> bool>(repo: &Repository, id: Oid, maybe_big: F) -> BlobKind {
    let Ok(odb) = repo.odb() else { return BlobKind::Other };
    let Ok((size, ObjectType::Blob)) = odb.read_header(id) else { return BlobKind::Other };
    if size > limits::MAX_POINTER_BYTES {
        // Too large to be a pointer this extension reads. Only a file zippy
        // filters is opened to see whether it was meant as one.
        return if maybe_big() && repo.find_blob(id).is_ok_and(|blob| pointer::is_pointer(blob.content())) {
            BlobKind::Unreadable(format!("larger than {} bytes", limits::MAX_POINTER_BYTES))
        } else {
            BlobKind::Other
        };
    }
    let Ok(obj) = odb.read(id) else { return BlobKind::Other };
    if !pointer::is_pointer(obj.data()) {
        return BlobKind::Other;
    }
    match tree_of_pointer(obj.data()) {
        Some(tree_id) if is_oid(&tree_id) => BlobKind::Pointer(tree_id.to_ascii_lowercase()),
        Some(tree_id) => BlobKind::Unreadable(format!("bad TREE {}", text::quoted(&tree_id))),
        None => BlobKind::Unreadable("no TREE line".into()),
    }
}

/// Why this build cannot read the pointer's PROFILE line, if it cannot: a
/// name instead of a description (a pointer from before format 1.0 was
/// final). For verify; the full parse happens at checkout.
fn profile_problem(repo: &Repository, id: Oid) -> Option<String> {
    let blob = repo.find_blob(id).ok()?;
    let line = blob.content().split(|&byte| byte == b'\n').take(8).find_map(|bytes| bytes.strip_prefix(b"PROFILE "))?;
    let value = String::from_utf8_lossy(line);
    let text = value.trim_end_matches('\r');
    if text == pointer::FALLBACK_PROFILE || text == pointer::ORIGINAL_PROFILE || profiles::parse_spec(text).is_some() {
        return None;
    }
    Some(pointer::unknown_profile(text).0)
}

/// Whether `path` has filter=zippy (working tree, index, then HEAD's
/// .gitattributes, so a bare repository answers too).
pub fn zippy_filtered(repo: &Repository, path: &str) -> bool {
    // GIT_ATTR_CHECK_INCLUDE_HEAD (1 << 3), not named by git2's flags
    let flags = git2::AttrCheckFlags::from_bits_retain(git2::AttrCheckFlags::FILE_THEN_INDEX.bits() | (1 << 3));
    matches!(repo.get_attr(Path::new(path), "filter", flags), Ok(Some("zippy")))
}

/// (path, parts tree oid) for each pointer the commit adds or changes.
pub fn pointers_in_commit(repo: &Repository, commit: &Commit) -> Result<Vec<(String, String)>> {
    Ok(scan_commit(repo, commit)?.0)
}

/// The pointers the commit adds or changes: (path, parts tree) for the usable
/// ones, (path, reason) for those that name no usable parts tree.
#[expect(clippy::type_complexity, reason = "Two plain lists; a type for them would only be used here")]
pub fn scan_commit(repo: &Repository, commit: &Commit) -> Result<(Vec<(String, String)>, Vec<(String, String)>)> {
    let tree = commit.tree()?;
    let parent = commit.parent(0).ok().map(|before| before.tree()).transpose()?;
    let mut changed: Vec<(String, Oid)> = Vec::new();
    let mut left = VERIFY_ENTRIES;
    changed_blobs(repo, parent.as_ref(), &tree, "", &mut changed, 0, &mut left, &mut HashSet::new())
        .map_err(|err| Error(format!("commit {}: {}", commit.id(), err.0)))?;
    let (mut found, mut bad) = (Vec::new(), Vec::new());
    for (path, id) in changed {
        match blob_kind(repo, id, || zippy_filtered(repo, &path)) {
            BlobKind::Pointer(tree_id) => match profile_problem(repo, id) {
                Some(why) => bad.push((path, why)),
                None => found.push((path, tree_id)),
            },
            BlobKind::Unreadable(why) => bad.push((path, why)),
            BlobKind::Other => {}
        }
    }
    Ok((found, bad))
}

/// The blobs `new` has that `old` has not at the same path (added or
/// changed files), by a walk of the two trees. Not git's diff: a commit can
/// list one subtree at every level, which is a few objects and billions of
/// paths. Entries and depth are limited as in verify, and a pair of
/// subtrees compared once is not compared again wherever else it is listed
/// (it holds the same blobs there).
#[expect(clippy::too_many_arguments, reason = "A recursive walk: what it carries along")]
fn changed_blobs(
    repo: &Repository,
    old: Option<&Tree>,
    new: &Tree,
    prefix: &str,
    out: &mut Vec<(String, Oid)>,
    depth: usize,
    left: &mut usize,
    seen: &mut HashSet<(Oid, Oid)>,
) -> Result<()> {
    for entry in new {
        if *left == 0 || depth > VERIFY_DEPTH {
            return Err(Error(format!(
                "it changes more than {VERIFY_ENTRIES} files or has more than {VERIFY_DEPTH} folder levels; not read"
            )));
        }
        let was = old.and_then(|tree| tree.get_name_bytes(entry.name_bytes()));
        if was
            .as_ref()
            .is_some_and(|before_entry| before_entry.id() == entry.id() && before_entry.filemode() == entry.filemode())
        {
            continue;
        }
        let path = format!("{prefix}{}", String::from_utf8_lossy(entry.name_bytes()));
        *left = left.saturating_sub(1 + path.len() / 64);
        match entry.kind() {
            Some(ObjectType::Tree) => {
                let before = was
                    .filter(|before_entry| before_entry.kind() == Some(ObjectType::Tree))
                    .and_then(|before_entry| repo.find_tree(before_entry.id()).ok());
                if !seen.insert((before.as_ref().map_or_else(Oid::zero, git2::Tree::id), entry.id())) {
                    continue;
                }
                changed_blobs(
                    repo,
                    before.as_ref(),
                    &repo.find_tree(entry.id())?,
                    &format!("{path}/"),
                    out,
                    depth + 1,
                    left,
                    seen,
                )?;
            }
            Some(ObjectType::Blob) if matches!(entry.filemode(), MODE_FILE | MODE_PROGRAM) => {
                out.push((path, entry.id()));
            }
            _ => {}
        }
    }
    Ok(())
}

/// What verify finds in a whole tree.
#[derive(Default)]
pub struct Found {
    /// (path, parts tree) of each usable pointer
    pub pointers: Vec<(String, String)>,
    /// (path, reason) of each pointer that names no usable parts tree
    pub unreadable: Vec<(String, String)>,
    /// filter=zippy files whose blob is not a pointer (committed without zippy)
    pub plain: Vec<String>,
}

/// verify reads a commit somebody else may have written: more entries or
/// folder levels than this is not a tree to walk to its end.
const VERIFY_ENTRIES: usize = 5_000_000;

/// The folder levels that go with `VERIFY_ENTRIES`.
const VERIFY_DEPTH: usize = 512;

/// Add to `out` what a whole tree holds; `prefix` is put before each path.
pub fn pointers_at(repo: &Repository, tree: &Tree, prefix: &str, out: &mut Found) -> Result<()> {
    let mut left = VERIFY_ENTRIES;
    pointers_in(repo, tree, prefix, out, 0, &mut left, &mut HashSet::new())
}

/// `nothing`: subtrees walked that hold nothing to report. One listed again
/// (a tree can list the same subtree at every level: a few objects, billions
/// of files) is not walked again. It holds no pointer wherever it is; only
/// the note about a plain document could differ there, by .gitattributes.
fn pointers_in(
    repo: &Repository,
    tree: &Tree,
    prefix: &str,
    out: &mut Found,
    depth: usize,
    left: &mut usize,
    nothing: &mut HashSet<Oid>,
) -> Result<()> {
    for entry in tree {
        if *left == 0 || depth > VERIFY_DEPTH {
            return Err(Error(format!(
                "the revision has more than {VERIFY_ENTRIES} files or more than {VERIFY_DEPTH} folder levels; not verified"
            )));
        }
        // a long path costs what it takes to build and keep
        let path = format!("{prefix}{}", String::from_utf8_lossy(entry.name_bytes()));
        *left = left.saturating_sub(1 + path.len() / 64);
        match entry.kind() {
            Some(ObjectType::Tree) => {
                if nothing.contains(&entry.id()) {
                    continue;
                }
                let before = out.pointers.len() + out.unreadable.len() + out.plain.len();
                pointers_in(repo, &repo.find_tree(entry.id())?, &format!("{path}/"), out, depth + 1, left, nothing)?;
                if before == out.pointers.len() + out.unreadable.len() + out.plain.len() {
                    nothing.insert(entry.id());
                }
            }
            Some(ObjectType::Blob) if entry.filemode() != MODE_LINK => match blob_kind(repo, entry.id(), || false) {
                BlobKind::Pointer(tree_id) => match profile_problem(repo, entry.id()) {
                    Some(why) => out.unreadable.push((path, why)),
                    None => out.pointers.push((path, tree_id)),
                },
                BlobKind::Unreadable(why) => out.unreadable.push((path, why)),
                BlobKind::Other => {
                    if zippy_filtered(repo, &path) {
                        // too large to be read as a pointer, but written as one
                        let big_pointer =
                            repo.find_blob(entry.id()).is_ok_and(|blob| pointer::is_pointer(blob.content()));
                        if big_pointer {
                            out.unreadable.push((path, format!("larger than {} bytes", limits::MAX_POINTER_BYTES)));
                        } else {
                            out.plain.push(path);
                        }
                    }
                }
            },
            _ => {}
        }
    }
    Ok(())
}
