//! `git zippy sync`: parts that commits on a remote name and its container lacks.

use std::collections::BTreeSet;
use std::sync::atomic::{self, AtomicBool};

use git2::{Oid, Repository};

use crate::git;
use crate::storage::container::local::{local_trees, staged_entries};
use crate::storage::container::publish::{fetch_target, publish, push_target, push_url, safe_remote};
use crate::storage::container::refs::{Tips, ref_names};
use crate::storage::container::scan::pointers_in_commit;
use crate::storage::container::tracking::{fold_tracking, tracking_tips};
use crate::storage::container::trees::{commit_at, contains, is_tree, leaves, tree_at};
use crate::storage::container::{REF, log};
use crate::text;
use crate::util::{self, Error, Result};

/// The parts trees of commits that are on `remote`'s branches (as this
/// clone knows them) and that this clone has, but `theirs` lacks.
pub fn lacking_on_remote(repo: &Repository, remote: &str, track: &str) -> Result<Vec<String>> {
    let mut pending: BTreeSet<String> = local_trees(repo)?.into_iter().collect();
    pending.extend(staged_entries(repo)?.into_values());
    pending.extend(leaves(repo, tree_at(repo, REF).as_ref()));
    for (name, tip) in tracking_tips(repo)? {
        if name != track
            && let Ok(tree) = repo.find_commit(tip).and_then(|commit| commit.tree())
        {
            pending.extend(leaves(repo, Some(&tree)));
        }
    }
    let theirs = tree_at(repo, track);
    pending.retain(|tree_id| !contains(theirs.as_ref(), tree_id) && is_tree(repo, tree_id));
    drop(theirs);
    // refs/remotes/<remote>/* are what the fetch URL had at some earlier
    // time: with a pushurl they describe another repository, and after a
    // 'git remote set-url', or once a branch was deleted there, they
    // describe nothing the push place has. Its documents are chosen by what
    // it lists now.
    // A listing is the remote's word, though: it can name commits it was
    // never sent. So a listed tip counts only when this clone also saw it
    // on that remote (fetched from it, or pushed to it): a commit of
    // refs/remotes/<remote>/*.
    let seen = remote_tips(repo, remote)?;
    let (confirmed, unseen): (Tips, Tips) =
        listed_tips(repo, &push_url(remote).unwrap_or_else(|| remote.to_owned())).into_iter().partition(|(_, tip)| {
            seen.iter().any(|oid| oid == tip || repo.graph_descendant_of(*oid, *tip).unwrap_or(false))
        });
    let tips: Vec<Oid> = confirmed.into_iter().map(|(_, oid)| oid).collect();
    let found = named_trees(repo, &tips, &pending)?;
    // 'git zippy sync' says which refs it left alone, so nobody takes the
    // remote for repaired: a tag or branch that lacks parts there, but
    // that this clone never saw on that remote.
    if SYNCING.load(atomic::Ordering::Relaxed) {
        let left: BTreeSet<String> = pending.difference(&found).cloned().collect();
        let mut said = 0;
        for (name, tip) in &unseen {
            if tips.contains(tip) || named_trees(repo, &[*tip], &left)?.is_empty() {
                continue;
            }
            said += 1;
            if said > MAX_SYNC_NOTES {
                log("... and more refs like these");
                break;
            }
            // Pushing the same ref again does nothing (git sends no ref
            // that is up to date, and the hook is told of none): a branch
            // that holds the commit has to be pushed.
            let local_branch = repo.branches(Some(git2::BranchType::Local)).ok().and_then(|bs| {
                bs.flatten().find_map(|(branch, _)| {
                    let at = branch.get().peel_to_commit().ok()?.id();
                    (at == *tip || repo.graph_descendant_of(at, *tip).unwrap_or(false))
                        .then(|| branch.name().ok().flatten().map(str::to_owned))?
                })
            });
            let refname = text::command_word(remote);
            let steps = match local_branch {
                Some(holder) => format!(
                    "    1. git push {refname} {}      (a branch that holds the commit; this sends its parts)\n    \
                     2. git zippy sync {refname}      (checks again; this note is gone when it worked)",
                    text::command_word(&holder)
                ),
                None => format!(
                    "    1. git branch zippy-repair {tip}      (no local branch holds the commit: make one)\n    \
                     2. git push {refname} zippy-repair      (this sends its parts)\n    \
                     3. git zippy sync {refname}      (checks again; this note is gone when it worked)\n    \
                     4. git push {refname} --delete zippy-repair && git branch -D zippy-repair      (optional: the parts stay)"
                ),
            };
            log(&format!(
                "note: {name} on {place} lacks document parts and was NOT repaired.\n  \
                 Why: this clone has not seen that commit on a branch of {place}, and a remote's own listing is not taken as proof.\n  \
                 To repair it:\n{steps}\n  \
                 Pushing {name} itself again does nothing: git skips a ref that is up to date.",
                name = text::one_line(name),
                place = safe_remote(remote),
            ));
        }
    }
    Ok(found.into_iter().collect())
}

/// Refs 'git zippy sync' names one by one as not repaired.
const MAX_SYNC_NOTES: usize = 10;

/// The branches and tags of the repository at `url` whose commit this
/// clone has: (ref name, commit).
fn listed_tips(repo: &Repository, url: &str) -> Tips {
    let listed = match git::run_in_english(&["ls-remote", "--heads", "--tags", url], &[]) {
        Ok(output) if output.status.success() => git::text(&output.stdout),
        _ => {
            log(&format!("could not list the branches of {}; nothing is published for them", safe_remote(url)));
            return Vec::new();
        }
    };
    let mut tips: Tips = listed
        .lines()
        .filter_map(|line| {
            let (oid, name) = line.split_once('\t')?;
            let commit = repo.find_object(Oid::from_str(oid).ok()?, None).ok()?.peel_to_commit().ok()?;
            // "<tag>^{}" is the same tag, peeled
            Some((name.trim_end_matches("^{}").to_owned(), commit.id()))
        })
        .collect();
    tips.sort();
    tips.dedup();
    tips
}

/// Set by `git zippy sync`: no branch push depends on the container push.
pub static SYNCING: AtomicBool = AtomicBool::new(false);

/// The commits of `remote`'s branches, as this clone last saw them.
pub fn remote_tips(repo: &Repository, remote: &str) -> Result<Vec<Oid>> {
    let prefix = format!("refs/remotes/{remote}/");
    let mut tips = Vec::new();
    for name in ref_names(repo)? {
        if name.starts_with(&prefix)
            && !name.ends_with("/HEAD")
            && let Some(commit) = commit_at(repo, &name)
        {
            tips.push(commit.id());
        }
    }
    Ok(tips)
}

/// Those of the `wanted` parts trees that commits reachable from `tips` name.
pub fn named_trees(repo: &Repository, tips: &[Oid], wanted: &BTreeSet<String>) -> Result<BTreeSet<String>> {
    let mut found = BTreeSet::new();
    if tips.is_empty() || wanted.is_empty() {
        return Ok(found);
    }
    let mut walk = repo.revwalk()?;
    for oid in tips {
        walk.push(*oid)?;
    }
    for oid in walk {
        let commit = repo.find_commit(oid?)?;
        for (_, tree_id) in pointers_in_commit(repo, &commit)? {
            if wanted.contains(&tree_id) {
                found.insert(tree_id);
            }
        }
        if &found == wanted {
            break;
        }
    }
    Ok(found)
}

/// 'git zippy sync': repair the container of `remote`.
pub fn sync_command(repo: &Repository, remote: &str) -> Result<()> {
    // Look at the remote's container as it is now, then
    // send every parts tree this clone keeps (committed, staged, held, or in
    // another remote's container) that commits on `remote` name and it lacks.
    let (source, track) = push_target(remote);
    fetch_target(repo, &source, &track)
        .map_err(|err| Error(format!("cannot read the parts container of {}: {}", safe_remote(remote), err.0)))?;
    let fresh = Repository::open(repo.path())?;
    util::best_effort(fold_tracking(&fresh));
    let on_remote = lacking_on_remote(&fresh, remote, &track)?;
    let n = publish(&fresh, remote, &on_remote)?;
    if n > 0 {
        log(&format!("{n} parts tree(s) of commits already on {} added to its container", safe_remote(remote)));
    }
    Ok(())
}
