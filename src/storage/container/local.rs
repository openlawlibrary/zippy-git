//! The versions nobody else has yet: `refs/zippy/staged` holds what was added,
//! `refs/zippy/local` what was committed and not pushed.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::Path;

use git2::{Commit, Oid, Repository, Tree};

use crate::git::MODE_TREE;
use crate::storage::container::refs::{cas, logged, retry, signature, worktree_repos};
use crate::storage::container::tracking::tracking_commits;
use crate::storage::container::trees::{
    commit_at, contains, exists, folders_of, is_oid, is_tree, key_path, leaves, sub, tree_at, tree_of, with_trees,
};
use crate::storage::container::{LOCAL, REF, STAGED};
use crate::util::Result;

/// The parts trees in refs/zippy/local.
pub fn local_trees(repo: &Repository) -> Result<Vec<String>> {
    Ok(leaves(repo, tree_of(commit_at(repo, LOCAL).as_ref())?.as_ref()))
}

/// The trees of refs/zippy/parts and the fetched remote containers: what
/// verify counts as present somewhere.
pub struct Published<'repo> {
    /// the containers that count
    trees: Vec<Tree<'repo>>,
}

impl<'repo> Published<'repo> {
    /// refs/zippy/parts and every container fetched from a remote.
    pub fn load(repo: &'repo Repository) -> Result<Self> {
        let mut trees = Vec::new();
        if let Some(commit) = commit_at(repo, REF) {
            trees.push(commit.tree()?);
        }
        for commit in tracking_commits(repo)? {
            trees.push(commit.tree()?);
        }
        Ok(Published { trees })
    }
    /// Only refs/zippy/parts: the hold this clone owns. A remote can replace
    /// its container, and the ref that tracks it, at any fetch; a tree leaves
    /// refs/zippy/local and refs/zippy/staged only for a ref no remote moves.
    fn held(repo: &'repo Repository) -> Self {
        Published { trees: tree_at(repo, REF).into_iter().collect() }
    }
    /// Whether one of the containers holds the parts tree `oid`.
    pub fn has(&self, oid: &str) -> bool {
        self.trees.iter().any(|tree| contains(Some(tree), oid))
    }
}

/// refs/zippy/local := (its trees + add) minus published, minus what `keep` rejects.
pub fn update_local(
    repo: &Repository,
    add: &[String],
    keep: Option<&dyn Fn(&str) -> bool>,
    message: &str,
) -> Result<usize> {
    // a tree, not merely an object: the entry is written with a tree's mode
    let sound: Vec<String> = add.iter().filter(|oid| is_oid(oid) && is_tree(repo, oid)).cloned().collect();
    retry(LOCAL, || {
        let cur = commit_at(repo, LOCAL);
        let have: BTreeSet<String> = leaves(repo, tree_of(cur.as_ref())?.as_ref()).into_iter().collect();
        let published = Published::held(repo);
        let want: BTreeSet<String> = have
            .iter()
            .chain(&sound)
            .filter(|oid| !published.has(oid) && keep.is_none_or(|wanted| wanted(oid)))
            .cloned()
            .collect();
        if want == have && cur.is_some() {
            return Ok(Some(want.len()));
        }
        let old = cur.as_ref().map(|commit| commit.id().to_string());
        let list: Vec<String> = want.iter().cloned().collect();
        let Some(new_tree) = with_trees(repo, None, &list)? else {
            // nothing is left to keep: the ref goes
            if cur.is_none() || cas(repo, LOCAL, None, old.as_deref()) {
                return Ok(Some(0));
            }
            return Ok(None);
        };
        let tree = repo.find_tree(new_tree)?;
        let sig = signature(repo)?;
        let commit = repo.commit(None, &sig, &sig, &format!("{message}\n"), &tree, &[])?;
        if cas(repo, LOCAL, Some(&commit.to_string()), old.as_deref()) {
            return Ok(Some(want.len()));
        }
        Ok(None)
    })
}

/// refs/zippy/staged as {pointer blob oid: parts tree oid}. An entry whose
/// name is no object id is not zippy's, and is left out.
pub fn staged_entries(repo: &Repository) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    let Some(commit) = commit_at(repo, STAGED) else { return Ok(out) };
    let tree = commit.tree()?;
    for outer in &tree {
        for inner in &repo.find_tree(outer.id())? {
            for leaf in &repo.find_tree(inner.id())? {
                if let Some(blob) = leaf.name().filter(|name| is_oid(name)) {
                    out.insert(blob.to_owned(), leaf.id().to_string());
                }
            }
        }
    }
    Ok(out)
}

/// (pointer blob, parts tree) pairs by the first two pairs of hex digits.
type FanOut<'ids> = BTreeMap<&'ids str, BTreeMap<&'ids str, Vec<(&'ids String, &'ids String)>>>;

/// `base` plus these entries, each a parts tree under the id of its pointer blob.
fn staged_tree(repo: &Repository, entries: &BTreeMap<String, String>, base: Option<&Tree>) -> Result<Oid> {
    let mut groups: FanOut = BTreeMap::new();
    for (blob, tree_id) in entries {
        let (outer, inner) = folders_of(blob);
        groups.entry(outer).or_default().entry(inner).or_default().push((blob, tree_id));
    }
    let mut root = repo.treebuilder(base)?;
    for (outer, inners) in groups {
        let outer_tree = sub(repo, base, outer);
        let mut outer_builder = repo.treebuilder(outer_tree.as_ref())?;
        for (inner, items) in inners {
            let inner_tree = sub(repo, outer_tree.as_ref(), inner);
            let mut inner_builder = repo.treebuilder(inner_tree.as_ref())?;
            for (blob, tree_id) in items {
                inner_builder.insert(blob, Oid::from_str(tree_id)?, MODE_TREE)?;
            }
            outer_builder.insert(inner, inner_builder.write()?, MODE_TREE)?;
        }
        root.insert(outer, outer_builder.write()?, MODE_TREE)?;
    }
    Ok(root.write()?)
}

/// Add (pointer blob oid, parts tree oid) pairs clean just wrote.
pub fn record_staged(repo: &Repository, pairs: &[(String, String)]) -> Result<usize> {
    let cleaned: BTreeMap<String, String> = pairs.iter().cloned().collect();
    retry(STAGED, || {
        let cur = commit_at(repo, STAGED);
        let base = tree_of(cur.as_ref())?;
        let entry = |blob: &str| base.as_ref()?.get_path(Path::new(&key_path(blob))).ok();
        let staged = |blob: &str, tree_id: &str| entry(blob).is_some_and(|known| known.id().to_string() == tree_id);
        let new: BTreeMap<String, String> = cleaned
            .iter()
            .filter(|(blob, tree_id)| exists(repo, tree_id) && !staged(blob, tree_id))
            .map(|(blob, tree_id)| (blob.clone(), tree_id.clone()))
            .collect();
        if new.is_empty() {
            return Ok(Some(0));
        }
        let sig = signature(repo)?;
        let tree = repo.find_tree(staged_tree(repo, &new, base.as_ref())?)?;
        let commit = repo.commit(None, &sig, &sig, "zippy staged: clean\n", &tree, &[])?;
        let old = cur.as_ref().map(|before| before.id().to_string());
        if cas(repo, STAGED, Some(&commit.to_string()), old.as_deref()) {
            return Ok(Some(new.len()));
        }
        Ok(None)
    })
}

/// Blob oids of the pointers the index (every stage) and the stashes hold.
fn uncommitted_pointers(repo: &Repository) -> Result<HashSet<String>> {
    let mut found = HashSet::new();
    let mut commits: Vec<Commit> =
        logged(repo, repo, "refs/stash").into_iter().filter_map(|id| repo.find_commit(id).ok()).collect();
    // refs/zippy/staged is shared by every worktree of the repository: what
    // another worktree has staged, or a rebase/merge/pull has put aside with
    // --autostash (a stash commit named only by a file), is uncommitted too.
    for worktree in worktree_repos(repo) {
        found.extend(worktree.index()?.iter().map(|entry| entry.id.to_string()));
        for file in ["rebase-merge/autostash", "rebase-apply/autostash", "MERGE_AUTOSTASH"] {
            if let Ok(text) = fs::read_to_string(worktree.path().join(file))
                && let Ok(oid) = Oid::from_str(text.trim())
                && let Ok(commit) = repo.find_commit(oid)
            {
                commits.push(commit);
            }
        }
    }
    for stash in commits {
        let Ok(base) = stash.parent(0) else { continue };
        let base_tree = base.tree()?;
        let mut commits_of_stash = vec![stash.clone()];
        commits_of_stash.extend(stash.parents().skip(1));
        for commit in commits_of_stash {
            let diff = repo.diff_tree_to_tree(Some(&base_tree), Some(&commit.tree()?), None)?;
            for delta in diff.deltas() {
                found.insert(delta.new_file().id().to_string());
            }
        }
    }
    Ok(found)
}

/// Rebuild refs/zippy/staged with the entries still uncommitted.
pub fn tidy_staged(repo: &Repository) -> Result<usize> {
    retry(STAGED, || {
        let Some(cur) = commit_at(repo, STAGED) else { return Ok(Some(0)) };
        let entries = staged_entries(repo)?;
        let local = commit_at(repo, LOCAL);
        let local_tree = tree_of(local.as_ref())?;
        let published = Published::held(repo);
        let mut keep: BTreeMap<String, String> = entries
            .iter()
            .filter(|(_, tree_id)| !contains(local_tree.as_ref(), tree_id) && !published.has(tree_id))
            .map(|(blob, tree_id)| (blob.clone(), tree_id.clone()))
            .collect();
        if !keep.is_empty() {
            let held = uncommitted_pointers(repo)?;
            keep.retain(|blob, _| held.contains(blob));
        }
        if keep == entries {
            return Ok(Some(keep.len()));
        }
        let old = cur.id().to_string();
        if keep.is_empty() {
            if cas(repo, STAGED, None, Some(&old)) {
                return Ok(Some(0));
            }
            return Ok(None);
        }
        let sig = signature(repo)?;
        let tree = repo.find_tree(staged_tree(repo, &keep, None)?)?;
        let commit = repo.commit(None, &sig, &sig, "zippy staged: after commit\n", &tree, &[])?;
        if cas(repo, STAGED, Some(&commit.to_string()), Some(&old)) {
            return Ok(Some(keep.len()));
        }
        Ok(None)
    })
}
