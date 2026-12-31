//! The versions nobody else has yet: `refs/zippy/staged` holds what was added,
//! `refs/zippy/local` what was committed and not pushed.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;

use git2::{Commit, Oid, Repository, Tree};

use crate::git;
use crate::storage::container::refs::{Next, logged, move_ref, worktree_repos};
use crate::storage::container::tracking::tracking_commits;
use crate::storage::container::trees::{
    commit_at, contains, entry_at, exists, is_tree, leaves, tree_at, tree_of, with_entries, with_trees,
};
use crate::storage::container::{LOCAL, REF, STAGED};
use crate::util::Result;

/// The parts trees in refs/zippy/local.
pub fn local_trees(repo: &Repository) -> Vec<Oid> {
    leaves(repo, tree_at(repo, LOCAL).as_ref())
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
    pub fn has(&self, oid: Oid) -> bool {
        self.trees.iter().any(|tree| contains(Some(tree), oid))
    }
}

/// refs/zippy/local := (its trees + add) minus published, minus what `keep` rejects.
pub fn update_local(
    repo: &Repository,
    add: &[Oid],
    keep: Option<&dyn Fn(Oid) -> bool>,
    message: &str,
) -> Result<usize> {
    // a tree, not merely an object: the entry is written with a tree's mode
    let sound: Vec<Oid> = add.iter().copied().filter(|&oid| is_tree(repo, oid)).collect();
    move_ref(repo, LOCAL, message, |current| {
        let have: BTreeSet<Oid> = leaves(repo, tree_of(current)?.as_ref()).into_iter().collect();
        let published = Published::held(repo);
        let want: Vec<Oid> = have
            .iter()
            .chain(&sound)
            .copied()
            .filter(|&oid| !published.has(oid) && keep.is_none_or(|wanted| wanted(oid)))
            .collect::<BTreeSet<Oid>>()
            .into_iter()
            .collect();
        if current.is_some() && want.iter().eq(&have) {
            return Ok((Next::Same, want.len()));
        }
        // without a tree nothing is left to keep, and the ref goes
        let next = with_trees(repo, None, &want)?.map_or(Next::Gone, Next::Alone);
        Ok((next, want.len()))
    })
}

/// A version that was cleaned and may not be committed yet.
#[derive(Clone, Copy, Debug)]
pub struct StagedVersion {
    /// the blob of its pointer
    pub pointer: Oid,
    /// its parts tree
    pub tree: Oid,
}

/// refs/zippy/staged: the parts tree of each pointer blob. An entry whose name
/// is no object id is not zippy's, and is left out.
pub fn staged_entries(repo: &Repository) -> Result<BTreeMap<Oid, Oid>> {
    let mut out = BTreeMap::new();
    let Some(tree) = tree_at(repo, STAGED) else { return Ok(out) };
    for outer in &tree {
        for inner in &repo.find_tree(outer.id())? {
            for leaf in &repo.find_tree(inner.id())? {
                if let Some(pointer) = leaf.name().and_then(git::full_oid) {
                    out.insert(pointer, leaf.id());
                }
            }
        }
    }
    Ok(out)
}

/// Add the versions clean just wrote; how many were new.
pub fn record_staged(repo: &Repository, versions: &[StagedVersion]) -> Result<usize> {
    move_ref(repo, STAGED, "zippy staged: clean", |current| {
        let base = tree_of(current)?;
        let staged = |pointer| entry_at(base.as_ref()?, pointer);
        let new: BTreeMap<Oid, Oid> = versions
            .iter()
            .filter(|version| exists(repo, version.tree) && staged(version.pointer) != Some(version.tree))
            .map(|version| (version.pointer, version.tree))
            .collect();
        if new.is_empty() {
            return Ok((Next::Same, 0));
        }
        Ok((Next::Alone(with_entries(repo, base.as_ref(), &new)?), new.len()))
    })
}

/// Blob oids of the pointers the index (every stage) and the stashes hold.
fn uncommitted_pointers(repo: &Repository) -> Result<HashSet<Oid>> {
    let mut found = HashSet::new();
    let mut commits: Vec<Commit> =
        logged(repo, repo, "refs/stash").into_iter().filter_map(|id| repo.find_commit(id).ok()).collect();
    // refs/zippy/staged is shared by every worktree of the repository: what
    // another worktree has staged, or a rebase/merge/pull has put aside with
    // --autostash (a stash commit named only by a file), is uncommitted too.
    for worktree in worktree_repos(repo) {
        found.extend(worktree.index()?.iter().map(|entry| entry.id));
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
                found.insert(delta.new_file().id());
            }
        }
    }
    Ok(found)
}

/// Rebuild refs/zippy/staged with the entries still uncommitted; how many there are.
pub fn tidy_staged(repo: &Repository) -> Result<usize> {
    move_ref(repo, STAGED, "zippy staged: after commit", |current| {
        if current.is_none() {
            return Ok((Next::Same, 0));
        }
        let entries = staged_entries(repo)?;
        let local = tree_at(repo, LOCAL);
        let published = Published::held(repo);
        let mut keep = entries.clone();
        keep.retain(|_, tree| !contains(local.as_ref(), *tree) && !published.has(*tree));
        if !keep.is_empty() {
            let held = uncommitted_pointers(repo)?;
            keep.retain(|pointer, _| held.contains(pointer));
        }
        let next = if keep == entries {
            Next::Same
        } else if keep.is_empty() {
            Next::Gone
        } else {
            Next::Alone(with_entries(repo, None, &keep)?)
        };
        Ok((next, keep.len()))
    })
}
