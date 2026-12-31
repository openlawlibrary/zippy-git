//! The container as git trees: parts trees sorted into folders by the first
//! digits of their ids, read, compared and merged.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use git2::{Commit, ObjectType, Oid, Repository, Tree};

use crate::git::MODE_TREE;
use crate::util::Result;

/// The names of the two folder levels an id is kept under: its first two
/// pairs of hex digits.
pub fn folders_of(oid: &str) -> (&str, &str) {
    let (outer, rest) = oid.split_at(2);
    let (inner, _) = rest.split_at(2);
    (outer, inner)
}

/// The place of an id in a container.
pub fn key_path(oid: &str) -> String {
    let (outer, inner) = folders_of(oid);
    format!("{outer}/{inner}/{oid}")
}

/// The commit a ref points at, directly or through a tag.
pub fn commit_at<'repo>(repo: &'repo Repository, name: &str) -> Option<Commit<'repo>> {
    repo.find_reference(name).ok()?.peel_to_commit().ok()
}

/// The tree of the commit a ref points at.
pub fn tree_at<'repo>(repo: &'repo Repository, name: &str) -> Option<Tree<'repo>> {
    commit_at(repo, name)?.tree().ok()
}

/// Whether the container holds the parts tree `oid`: an entry at its place
/// that is that very tree. A container comes from a remote, and an entry
/// with the right name and another object behind it proves nothing.
pub fn contains(tree: Option<&Tree>, oid: &str) -> bool {
    let (Some(container), true, Ok(want)) = (tree, is_oid(oid), Oid::from_str(oid)) else { return false };
    container.get_path(Path::new(&key_path(oid))).is_ok_and(|entry| entry.filemode() == MODE_TREE && entry.id() == want)
}

/// Whether this repository has an object with this id.
pub fn exists(repo: &Repository, oid: &str) -> bool {
    Oid::from_str(oid).is_ok_and(|id| repo.odb().is_ok_and(|odb| odb.exists(id)))
}

/// The folder `name` of a tree, if it has one.
pub fn sub<'repo>(repo: &'repo Repository, tree: Option<&Tree>, name: &str) -> Option<Tree<'repo>> {
    let entry = tree?.get_name(name)?;
    repo.find_tree(entry.id()).ok()
}

/// `base` plus every tree in `oids`; None when all are there already.
pub fn with_trees(repo: &Repository, base: Option<&Tree>, oids: &[String]) -> Result<Option<Oid>> {
    let mut groups: BTreeMap<String, BTreeMap<String, Vec<String>>> = BTreeMap::new();
    let set: BTreeSet<&String> = oids.iter().filter(|oid| is_oid(oid)).collect();
    for oid in set {
        if !contains(base, oid) {
            let (outer, inner) = folders_of(oid);
            groups.entry(outer.to_owned()).or_default().entry(inner.to_owned()).or_default().push(oid.clone());
        }
    }
    if groups.is_empty() {
        return Ok(None);
    }
    let mut root = repo.treebuilder(base)?;
    for (outer, inners) in groups {
        let outer_tree = sub(repo, base, &outer);
        let mut outer_builder = repo.treebuilder(outer_tree.as_ref())?;
        for (inner, leaves) in inners {
            let inner_tree = sub(repo, outer_tree.as_ref(), &inner);
            let mut inner_builder = repo.treebuilder(inner_tree.as_ref())?;
            for oid in leaves {
                inner_builder.insert(&oid, Oid::from_str(&oid)?, MODE_TREE)?;
            }
            outer_builder.insert(&inner, inner_builder.write()?, MODE_TREE)?;
        }
        root.insert(&outer, outer_builder.write()?, MODE_TREE)?;
    }
    Ok(Some(root.write()?))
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
struct Leaves(HashMap<Oid, HashMap<String, Vec<String>>>);

impl Leaves {
    /// The sound leaves of the folder `inner`, as it is listed at `outer`/`inner_name`.
    fn at(&mut self, repo: &Repository, inner: Oid, outer: &str, inner_name: &str) -> &[String] {
        let by_place = self.0.entry(inner).or_insert_with(|| {
            let mut places: HashMap<String, Vec<String>> = HashMap::new();
            let folder = repo.find_tree(inner).ok();
            for leaf in folder.iter().flat_map(|tree| tree.iter()) {
                if let Some(n) = leaf.name().filter(|n| sound_leaf(n, &leaf)) {
                    let (place, _) = n.split_at(4);
                    places.entry(place.to_owned()).or_default().push(n.to_owned());
                }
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
    let mut add: Vec<String> = Vec::new();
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
            for n in read.at(repo, inner.id(), outer_name, inner_name) {
                if contains(my_inner_tree.as_ref().and(mine), n) || !is_tree(repo, n) {
                    continue;
                }
                add.push(n.clone());
            }
        }
    }
    with_trees(repo, mine, &add)
}

/// Whether an entry is what a container holds: a tree named by its own id.
fn sound_leaf(name: &str, leaf: &git2::TreeEntry) -> bool {
    is_oid(name) && leaf.filemode() == MODE_TREE && Oid::from_str(name).is_ok_and(|oid| oid == leaf.id())
}

/// The tree of a container's commit, if there is one.
pub fn tree_of<'repo>(commit: Option<&Commit<'repo>>) -> Result<Option<Tree<'repo>>> {
    Ok(commit.map(git2::Commit::tree).transpose()?)
}

/// The ids of the parts trees a container holds.
pub fn leaves(repo: &Repository, container: Option<&Tree>) -> Vec<String> {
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

/// Whether `text` is a full object id in hex digits.
pub fn is_oid(text: &str) -> bool {
    text.len() == 40 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Whether `oid` is a tree in the object store (not merely an object).
pub fn is_tree(repo: &Repository, oid: &str) -> bool {
    let header = Oid::from_str(oid).and_then(|id| repo.odb()?.read_header(id));
    header.is_ok_and(|(_, kind)| kind == ObjectType::Tree)
}
