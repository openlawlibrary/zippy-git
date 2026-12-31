//! Writing a parts tree, and comparing one with today's LFS settings.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use git2::{Oid, Repository};

use crate::document::part_paths;
use crate::git::{MODE_FILE, MODE_TREE};
use crate::limits;
use crate::storage::lfs;
use crate::util::{Error, Result};

/// A git tree while it is put together in memory.
enum Node<'doc> {
    /// A folder and what is in it, by name.
    Dir(BTreeMap<String, Node<'doc>>),
    /// The content of a file.
    File(Cow<'doc, [u8]>),
}

/// The content of `folder` inside `root`, made when it is not there yet;
/// `full` is the path to name in an error.
fn folder_node<'tree, 'doc>(
    root: &'tree mut BTreeMap<String, Node<'doc>>,
    folder: Option<&str>,
    full: &str,
) -> Result<&'tree mut BTreeMap<String, Node<'doc>>> {
    let mut node = root;
    for component in folder.into_iter().flat_map(|path| path.split('/')) {
        let next = node.entry(component.to_owned()).or_insert_with(|| Node::Dir(BTreeMap::new()));
        node = match next {
            Node::Dir(children) => children,
            Node::File(_) => return Err(Error::new(format!("{full}: a part and a folder share a name"))),
        };
    }
    Ok(node)
}

/// Writes a folder and all below it to the repository.
fn write_node(repo: &Repository, folder: &BTreeMap<String, Node>) -> Result<Oid> {
    let mut builder = repo.treebuilder(None)?;
    for (name, node) in folder {
        match node {
            Node::Dir(children) => {
                let oid = write_node(repo, children)?;
                builder.insert(name, oid, MODE_TREE)?;
            }
            Node::File(bytes) => {
                let oid = repo.blob(bytes)?;
                builder.insert(name, oid, MODE_FILE)?;
            }
        }
    }
    Ok(builder.write()?)
}

/// A git tree from {path: bytes} (+ directories that must exist), parts in
/// `lfs_exts` to the local LFS store.
pub fn write_tree(
    repo: &Repository,
    files: Vec<(String, Cow<[u8]>)>,
    dirs: &[String],
    lfs_exts: &BTreeSet<String>,
) -> Result<Oid> {
    let mut root: BTreeMap<String, Node> = BTreeMap::new();
    for folder in dirs {
        folder_node(&mut root, Some(folder), folder)?;
    }
    for (path, data) in files {
        let (folder, leaf) = path.rsplit_once('/').map_or((None, path.as_str()), |(folder, leaf)| (Some(folder), leaf));
        let node = folder_node(&mut root, folder, &path)?;
        if matches!(node.get(leaf), Some(Node::Dir(_))) {
            return Err(Error::new(format!("{path}: a part and a folder share a name")));
        }
        let blob = if path == part_paths::ORIGINAL && !lfs_exts.is_empty() && !data.is_empty() {
            Cow::Owned(lfs::store(repo, &data)?)
        } else {
            match lfs::blob_for_part(repo, leaf, &data, lfs_exts)? {
                Some(bytes) => Cow::Owned(bytes),
                None => data,
            }
        };
        node.insert(leaf.to_owned(), Node::File(blob));
    }
    write_node(repo, &root)
}

/// Whether the parts tree has in LFS exactly the parts that `exts` sends
/// there today: after `git zippy track --lfs` it may not.
pub fn split_matches(repo: &Repository, tree: &git2::Tree, exts: &BTreeSet<String>, prefix: &str) -> Result<bool> {
    // The tree is named by a pointer in the index, so by whoever wrote the
    // commit: no parts tree clean writes is deeper or larger than this, and a
    // tree that is is not one to keep a pointer for.
    let mut left = limits::MAX_PARTS;
    let mut passed = HashSet::new();
    split_matches_at(repo, tree, exts, prefix, 0, &mut left, &mut passed)
}

/// `passed`: subtrees already found to match. A subtree's answer depends on
/// the names inside it, and on where it is only for .zippy/original.
pub fn split_matches_at(
    repo: &Repository,
    tree: &git2::Tree,
    exts: &BTreeSet<String>,
    prefix: &str,
    depth: usize,
    left: &mut usize,
    passed: &mut HashSet<git2::Oid>,
) -> Result<bool> {
    let odb = repo.odb()?;
    for entry in tree {
        if *left == 0 {
            return Ok(false);
        }
        *left -= 1;
        let name = entry.name().ok_or_else(|| Error::new("tree entry name is not UTF-8".into()))?;
        let path = format!("{prefix}{name}");
        if entry.filemode() == MODE_TREE {
            if depth >= limits::MAX_NAME_DEPTH + 4 {
                return Ok(false);
            }
            let anywhere = path != part_paths::RESERVED;
            if anywhere && passed.contains(&entry.id()) {
                continue;
            }
            let sub = repo.find_tree(entry.id())?;
            if !split_matches_at(repo, &sub, exts, &format!("{path}/"), depth + 1, left, passed)? {
                return Ok(false);
            }
            if anywhere {
                passed.insert(entry.id());
            }
            continue;
        }
        let (size, _) = odb.read_header(entry.id())?;
        if size == 0 {
            continue;
        }
        let want = if path == part_paths::ORIGINAL { !exts.is_empty() } else { exts.contains(&lfs::ext_of(name)) };
        let is_lfs =
            size <= lfs::MAX_POINTER_SIZE && lfs::parse_pointer(repo.find_blob(entry.id())?.content()).is_some();
        if want != is_lfs {
            return Ok(false);
        }
    }
    Ok(true)
}
