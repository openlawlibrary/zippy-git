//! `git zippy prune`: versions in `refs/zippy/local` that nothing names any more.

use std::collections::BTreeSet;

use git2::{Oid, Repository};

use crate::storage::container::local::{local_trees, update_local};
use crate::storage::container::refs::{logged, ref_names, worktree_repos};
use crate::storage::container::scan::{BlobKind, blob_kind};
use crate::storage::container::sync::named_trees;
use crate::util::Result;

/// Drop from refs/zippy/local the trees nothing names any more.
pub fn prune(repo: &Repository) -> Result<(usize, usize)> {
    let pending: BTreeSet<String> = local_trees(repo)?.into_iter().collect();
    if pending.is_empty() {
        return Ok((0, 0));
    }
    let mut tips: BTreeSet<Oid> = BTreeSet::new();
    let mut names = ref_names(repo)?;
    names.push("HEAD".into());
    for name in names {
        if name.starts_with("refs/zippy") {
            continue;
        }
        let Ok(reference) = repo.find_reference(&name) else { continue };
        if let Ok(commit) = reference.peel_to_commit() {
            tips.insert(commit.id());
        }
        tips.extend(logged(repo, repo, &name));
    }
    let mut in_use: BTreeSet<String> = BTreeSet::new();
    for worktree in worktree_repos(repo) {
        // other worktrees' HEADs (branches are shared refs, detached HEADs are not)
        if let Ok(commit) = worktree.head().and_then(|reference| reference.peel_to_commit()) {
            tips.insert(commit.id());
        }
        tips.extend(logged(repo, &worktree, "HEAD"));
        // a pointer that is staged (or left in the index by reset --soft) names its tree
        for entry in worktree.index()?.iter() {
            if let BlobKind::Pointer(tree_id) = blob_kind(repo, entry.id, || false)
                && pending.contains(&tree_id)
            {
                in_use.insert(tree_id);
            }
        }
    }
    let starts: Vec<Oid> = tips.into_iter().collect();
    let rest: BTreeSet<String> = pending.difference(&in_use).cloned().collect();
    in_use.extend(named_trees(repo, &starts, &rest)?);
    // A tree that was not in the snapshot came from a commit made meanwhile: keep it.
    let keep = |oid: &str| in_use.contains(oid) || !pending.contains(oid);
    let kept = update_local(repo, &[], Some(&keep), "zippy local: prune")?;
    Ok((kept, pending.iter().filter(|tree_id| !in_use.contains(*tree_id)).count()))
}
