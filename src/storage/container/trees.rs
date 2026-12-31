//! The container as git trees: parts trees sorted into folders by the first
//! digits of their ids, read, compared and merged.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use git2::{Commit, ObjectType, Oid, Repository, Tree};

use crate::git::{self, MODE_TREE};
use crate::util::Result;

/// Where an id is in a container: under two folders, named by the first two
/// pairs of its hex digits.
struct Place {
    /// the first pair
    outer: String,
    /// the second pair
    inner: String,
    /// the whole id
    leaf: String,
}

impl Place {
    /// The place of `oid`.
    fn of(oid: Oid) -> Place {
        let leaf = oid.to_string();
        let (outer, rest) = leaf.split_at(2);
        let (inner, _) = rest.split_at(2);
        Place { outer: outer.to_owned(), inner: inner.to_owned(), leaf }
    }

    /// The place as a path.
    fn path(&self) -> PathBuf {
        [&self.outer, &self.inner, &self.leaf].iter().collect()
    }
}

/// The commit a ref points at, directly or through a tag.
pub fn commit_at<'repo>(repo: &'repo Repository, name: &str) -> Option<Commit<'repo>> {
    repo.find_reference(name).ok()?.peel_to_commit().ok()
}

/// The tree of the commit a ref points at.
pub fn tree_at<'repo>(repo: &'repo Repository, name: &str) -> Option<Tree<'repo>> {
    commit_at(repo, name)?.tree().ok()
}

/// What stands at the place of `oid`: in refs/zippy/staged the parts tree of a pointer.
pub fn entry_at(tree: &Tree, oid: Oid) -> Option<Oid> {
    let entry = tree.get_path(&Place::of(oid).path()).ok()?;
    (entry.filemode() == MODE_TREE).then(|| entry.id())
}

/// Whether the container holds the parts tree `oid`: an entry at its place
/// that is that very tree. A container comes from a remote, and an entry
/// with the right name and another object behind it proves nothing.
pub fn contains(tree: Option<&Tree>, oid: Oid) -> bool {
    tree.and_then(|container| entry_at(container, oid)) == Some(oid)
}

/// Whether this repository has an object with this id.
pub fn exists(repo: &Repository, oid: Oid) -> bool {
    repo.odb().is_ok_and(|odb| odb.exists(oid))
}

/// The folder `name` of a tree, if it has one.
fn sub<'repo>(repo: &'repo Repository, tree: Option<&Tree>, name: &str) -> Option<Tree<'repo>> {
    let entry = tree?.get_name(name)?;
    repo.find_tree(entry.id()).ok()
}

/// `base` plus every tree in `oids`; None when all are there already.
pub fn with_trees(repo: &Repository, base: Option<&Tree>, oids: &[Oid]) -> Result<Option<Oid>> {
    let missing: BTreeMap<Oid, Oid> = oids.iter().filter(|&&oid| !contains(base, oid)).map(|&oid| (oid, oid)).collect();
    if missing.is_empty() { Ok(None) } else { with_entries(repo, base, &missing).map(Some) }
}

/// `base` plus these entries: under the place of each key, the tree it is mapped to.
pub fn with_entries(repo: &Repository, base: Option<&Tree>, entries: &BTreeMap<Oid, Oid>) -> Result<Oid> {
    let mut folders: BTreeMap<String, BTreeMap<String, Vec<(String, Oid)>>> = BTreeMap::new();
    for (key, tree) in entries {
        let place = Place::of(*key);
        folders.entry(place.outer).or_default().entry(place.inner).or_default().push((place.leaf, *tree));
    }
    let mut root = repo.treebuilder(base)?;
    for (outer, inners) in folders {
        let outer_tree = sub(repo, base, &outer);
        let mut outer_builder = repo.treebuilder(outer_tree.as_ref())?;
        for (inner, leaves) in inners {
            let inner_tree = sub(repo, outer_tree.as_ref(), &inner);
            let mut inner_builder = repo.treebuilder(inner_tree.as_ref())?;
            for (leaf, tree) in leaves {
                inner_builder.insert(leaf, tree, MODE_TREE)?;
            }
            outer_builder.insert(inner, inner_builder.write()?, MODE_TREE)?;
        }
        root.insert(outer, outer_builder.write()?, MODE_TREE)?;
    }
    Ok(root.write()?)
}

/// Whether `text` can be the name of a container's folder: two hex digits.
fn hex2(text: &str) -> bool {
    text.len() == 2 && text.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The sound leaves of the trees at a container's third level, each tree
/// read once. A container comes from a remote, which can list one small
/// tree at all 65,536 places: read at each, three objects cost billions of
/// entry visits. A leaf is sound at one place only (its own name says
/// which), so one reading serves every place the tree is listed at.
#[derive(Default)]
struct Leaves(HashMap<Oid, HashMap<String, Vec<Oid>>>);

impl Leaves {
    /// The sound leaves of the folder `inner`, as it is listed at `outer`/`inner_name`.
    fn at(&mut self, repo: &Repository, inner: Oid, outer: &str, inner_name: &str) -> &[Oid] {
        let by_place = self.0.entry(inner).or_insert_with(|| {
            let mut places: HashMap<String, Vec<Oid>> = HashMap::new();
            let folder = repo.find_tree(inner).ok();
            for leaf in folder.iter().flat_map(|tree| tree.iter()).filter(sound_leaf) {
                let place = Place::of(leaf.id());
                places.entry(format!("{}{}", place.outer, place.inner)).or_default().push(leaf.id());
            }
            places
        });
        by_place.get(&format!("{outer}{inner_name}")).map_or(&[], Vec::as_slice)
    }
}

/// `mine` plus every sound entry of `theirs` that it lacks; None when there is none.
pub fn merged(repo: &Repository, mine: Option<&Tree>, theirs: &Tree) -> Result<Option<Oid>> {
    if mine.is_some_and(|tree| tree.id() == theirs.id()) {
        return Ok(None);
    }
    let mut add: Vec<Oid> = Vec::new();
    let mut read = Leaves::default();
    for outer in theirs {
        let Some(outer_name) = outer.name().filter(|n| hex2(n)) else { continue };
        let my_outer = mine.and_then(|tree| tree.get_name(outer_name));
        if outer.filemode() != MODE_TREE || my_outer.as_ref().is_some_and(|entry| entry.id() == outer.id()) {
            continue;
        }
        let Ok(outer_tree) = repo.find_tree(outer.id()) else { continue };
        let my_outer_tree = my_outer.and_then(|entry| repo.find_tree(entry.id()).ok());
        for inner in &outer_tree {
            let Some(inner_name) = inner.name().filter(|n| hex2(n)) else { continue };
            let my_inner = my_outer_tree.as_ref().and_then(|tree| tree.get_name(inner_name));
            if inner.filemode() != MODE_TREE || my_inner.as_ref().is_some_and(|entry| entry.id() == inner.id()) {
                continue;
            }
            let my_inner_tree = my_inner.and_then(|entry| repo.find_tree(entry.id()).ok());
            for &tree in read.at(repo, inner.id(), outer_name, inner_name) {
                if !contains(my_inner_tree.as_ref().and(mine), tree) && is_tree(repo, tree) {
                    add.push(tree);
                }
            }
        }
    }
    with_trees(repo, mine, &add)
}

/// Whether an entry is what a container holds: a tree named by its own id.
fn sound_leaf(leaf: &git2::TreeEntry) -> bool {
    leaf.filemode() == MODE_TREE && leaf.name().and_then(git::full_oid) == Some(leaf.id())
}

/// The tree of a container's commit, if there is one.
pub fn tree_of<'repo>(commit: Option<&Commit<'repo>>) -> Result<Option<Tree<'repo>>> {
    Ok(commit.map(git2::Commit::tree).transpose()?)
}

/// The ids of the parts trees a container holds.
pub fn leaves(repo: &Repository, container: Option<&Tree>) -> Vec<Oid> {
    let mut out = Vec::new();
    let Some(tree) = container else { return out };
    let mut read = Leaves::default();
    for outer in tree {
        let (Some(outer_name), Ok(outer_tree)) = (outer.name().filter(|n| hex2(n)), repo.find_tree(outer.id())) else {
            continue;
        };
        for inner in &outer_tree {
            let Some(inner_name) = inner.name().filter(|n| hex2(n) && inner.filemode() == MODE_TREE) else { continue };
            out.extend_from_slice(read.at(repo, inner.id(), outer_name, inner_name));
        }
    }
    out
}

/// Whether `oid` is a tree in the object store (not merely an object).
pub fn is_tree(repo: &Repository, oid: Oid) -> bool {
    let header = repo.odb().and_then(|odb| odb.read_header(oid));
    header.is_ok_and(|(_, kind)| kind == ObjectType::Tree)
}
