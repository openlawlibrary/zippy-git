//! The container as git trees: parts trees sorted into folders by the first
//! digits of their ids, read, compared and merged.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use git2::{Commit, ObjectType, Oid, Repository, Tree};

use crate::util::Result;

/// The mode git gives a folder in its parent tree.
pub const MODE_TREE: i32 = 0o040_000;

/// The names of the two folder levels an id is kept under: its first two
/// pairs of hex digits.
pub fn folders_of(oid: &str) -> (&str, &str) {
    let (ab, rest) = oid.split_at(2);
    let (cd, _) = rest.split_at(2);
    (ab, cd)
}

/// The place of an id in a container.
pub fn key_path(oid: &str) -> String {
    let (ab, cd) = folders_of(oid);
    format!("{ab}/{cd}/{oid}")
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
            let (ab, cd) = folders_of(oid);
            groups.entry(ab.to_owned()).or_default().entry(cd.to_owned()).or_default().push(oid.clone());
        }
    }
    if groups.is_empty() {
        return Ok(None);
    }
    let mut root = repo.treebuilder(base)?;
    for (ab, cds) in groups {
        let ab_tree = sub(repo, base, &ab);
        let mut ab_b = repo.treebuilder(ab_tree.as_ref())?;
        for (cd, leaves) in cds {
            let cd_tree = sub(repo, ab_tree.as_ref(), &cd);
            let mut cd_b = repo.treebuilder(cd_tree.as_ref())?;
            for oid in leaves {
                cd_b.insert(&oid, Oid::from_str(&oid)?, MODE_TREE)?;
            }
            ab_b.insert(&cd, cd_b.write()?, MODE_TREE)?;
        }
        root.insert(&ab, ab_b.write()?, MODE_TREE)?;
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
    /// The sound leaves of the folder `cd`, as it is listed at `ab`/`cdn`.
    fn at(&mut self, repo: &Repository, cd: Oid, ab: &str, cdn: &str) -> &[String] {
        let by_place = self.0.entry(cd).or_insert_with(|| {
            let mut places: HashMap<String, Vec<String>> = HashMap::new();
            let folder = repo.find_tree(cd).ok();
            for leaf in folder.iter().flat_map(|tree| tree.iter()) {
                if let Some(n) = leaf.name().filter(|n| sound_leaf(n, &leaf)) {
                    let (ab_cd, _) = n.split_at(4);
                    places.entry(ab_cd.to_owned()).or_default().push(n.to_owned());
                }
            }
            places
        });
        by_place.get(&format!("{ab}{cdn}")).map_or(&[], Vec::as_slice)
    }
}

/// `a` plus every sound entry of `b` that it lacks; None when there is none.
pub fn merged(repo: &Repository, mine: Option<&Tree>, theirs: &Tree) -> Result<Option<Oid>> {
    if mine.is_some_and(|tree| tree.id() == theirs.id()) {
        return Ok(None);
    }
    let mut add: Vec<String> = Vec::new();
    let mut read = Leaves::default();
    for ab in theirs {
        let Some(abn) = ab.name().filter(|n| hex2(n)) else { continue };
        let mine_ab = mine.and_then(|tree| tree.get_name(abn));
        if ab.filemode() != MODE_TREE || mine_ab.as_ref().is_some_and(|entry| entry.id() == ab.id()) {
            continue;
        }
        let Ok(ab_t) = repo.find_tree(ab.id()) else { continue };
        let mine_ab_t = mine_ab.and_then(|entry| repo.find_tree(entry.id()).ok());
        for cd in &ab_t {
            let Some(cdn) = cd.name().filter(|n| hex2(n)) else { continue };
            let mine_cd = mine_ab_t.as_ref().and_then(|tree| tree.get_name(cdn));
            if cd.filemode() != MODE_TREE || mine_cd.as_ref().is_some_and(|entry| entry.id() == cd.id()) {
                continue;
            }
            let mine_cd_t = mine_cd.and_then(|entry| repo.find_tree(entry.id()).ok());
            for n in read.at(repo, cd.id(), abn, cdn) {
                if contains(mine_cd_t.as_ref().and(mine), n) || !is_tree(repo, n) {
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
    for ab in tree {
        let (Some(abn), Ok(ab_t)) = (ab.name().filter(|n| hex2(n)), repo.find_tree(ab.id())) else { continue };
        for cd in &ab_t {
            let Some(cdn) = cd.name().filter(|n| hex2(n) && cd.filemode() == MODE_TREE) else { continue };
            out.extend_from_slice(read.at(repo, cd.id(), abn, cdn));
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
