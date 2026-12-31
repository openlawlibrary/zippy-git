//! `git zippy sync`: parts that commits on a remote name and its container lacks.

use std::collections::BTreeSet;

use git2::{Oid, Repository};

use crate::git;
use crate::storage::container::local::{local_trees, staged_entries};
use crate::storage::container::publish::{Purpose, Target, fetch_target, publish, push_url, safe_remote};
use crate::storage::container::refs::{Tip, ref_names};
use crate::storage::container::scan::scan_commit;
use crate::storage::container::tracking::{fold_tracking, tracking_tips};
use crate::storage::container::trees::{commit_at, contains, is_tree, leaves, tree_at};
use crate::storage::container::{REF, log};
use crate::text;
use crate::util::{self, Error, Result};

/// The parts trees of commits that are on `remote`'s branches (as this
/// clone knows them) and that this clone has, but its container, tracked by
/// `track`, lacks.
pub fn lacking_on_remote(repo: &Repository, remote: &str, track: &str, purpose: Purpose) -> Result<Vec<Oid>> {
    let mut pending: BTreeSet<Oid> = local_trees(repo).into_iter().collect();
    pending.extend(staged_entries(repo)?.into_values());
    pending.extend(leaves(repo, tree_at(repo, REF).as_ref()));
    for tip in tracking_tips(repo)? {
        if tip.refname != track
            && let Ok(tree) = repo.find_commit(tip.commit).and_then(|commit| commit.tree())
        {
            pending.extend(leaves(repo, Some(&tree)));
        }
    }
    let theirs = tree_at(repo, track);
    pending.retain(|&tree| !contains(theirs.as_ref(), tree) && is_tree(repo, tree));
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
    let (confirmed, mut unseen): (Vec<Tip>, Vec<Tip>) =
        listed_tips(repo, &push_url(remote).unwrap_or_else(|| remote.to_owned()))
            .into_iter()
            .partition(|tip| seen.iter().any(|&oid| holds(repo, oid, tip.commit)));
    let tips: Vec<Oid> = confirmed.into_iter().map(|tip| tip.commit).collect();
    let found = named_trees(repo, &tips, &pending)?;
    if purpose == Purpose::Sync {
        unseen.retain(|tip| !tips.contains(&tip.commit));
        note_unrepaired(repo, remote, &unseen, &pending.difference(&found).copied().collect())?;
    }
    Ok(found.into_iter().collect())
}

/// Whether the history of `tip` has `commit`.
pub fn holds(repo: &Repository, tip: Oid, commit: Oid) -> bool {
    tip == commit || repo.graph_descendant_of(tip, commit).unwrap_or(false)
}

/// 'git zippy sync' says which refs it left alone, so nobody takes the
/// remote for repaired: a tag or branch in `unseen` that lacks parts there
/// (some of `left`), but that this clone never saw on that remote.
fn note_unrepaired(repo: &Repository, remote: &str, unseen: &[Tip], left: &BTreeSet<Oid>) -> Result<()> {
    let mut said = 0;
    for tip in unseen {
        if named_trees(repo, &[tip.commit], left)?.is_empty() {
            continue;
        }
        said += 1;
        if said > MAX_SYNC_NOTES {
            log("... and more refs like these");
            break;
        }
        log(&unrepaired_note(repo, remote, tip));
    }
    Ok(())
}

/// What to do about one ref that sync left alone.
fn unrepaired_note(repo: &Repository, remote: &str, tip: &Tip) -> String {
    // Pushing the same ref again does nothing (git sends no ref
    // that is up to date, and the hook is told of none): a branch
    // that holds the commit has to be pushed.
    let local_branch = repo.branches(Some(git2::BranchType::Local)).ok().and_then(|branches| {
        branches.flatten().find_map(|(branch, _)| {
            let at = branch.get().peel_to_commit().ok()?.id();
            if holds(repo, at, tip.commit) { branch.name().ok().flatten().map(str::to_owned) } else { None }
        })
    });
    let word = text::command_word(remote);
    let steps = match local_branch {
        Some(holder) => format!(
            "    1. git push {word} {}      (a branch that holds the commit; this sends its parts)\n    \
             2. git zippy sync {word}      (checks again; this note is gone when it worked)",
            text::command_word(&holder)
        ),
        None => format!(
            "    1. git branch zippy-repair {commit}      (no local branch holds the commit: make one)\n    \
             2. git push {word} zippy-repair      (this sends its parts)\n    \
             3. git zippy sync {word}      (checks again; this note is gone when it worked)\n    \
             4. git push {word} --delete zippy-repair && git branch -D zippy-repair      (optional: the parts stay)",
            commit = tip.commit
        ),
    };
    format!(
        "note: {name} on {place} lacks document parts and was NOT repaired.\n  \
         Why: this clone has not seen that commit on a branch of {place}, and a remote's own listing is not taken as proof.\n  \
         To repair it:\n{steps}\n  \
         Pushing {name} itself again does nothing: git skips a ref that is up to date.",
        name = text::one_line(&tip.refname),
        place = safe_remote(remote),
    )
}

/// Refs 'git zippy sync' names one by one as not repaired.
const MAX_SYNC_NOTES: usize = 10;

/// The branches and tags of the repository at `url` whose commit this
/// clone has.
fn listed_tips(repo: &Repository, url: &str) -> Vec<Tip> {
    let listed = match git::run_in_english(&["ls-remote", "--heads", "--tags", url], &[]) {
        Ok(output) if output.status.success() => git::text(&output.stdout),
        _ => {
            log(&format!("could not list the branches of {}; nothing is published for them", safe_remote(url)));
            return Vec::new();
        }
    };
    let mut tips: Vec<Tip> = listed
        .lines()
        .filter_map(|line| {
            let (oid, name) = line.split_once('\t')?;
            let commit = repo.find_object(Oid::from_str(oid).ok()?, None).ok()?.peel_to_commit().ok()?;
            // "<tag>^{}" is the same tag, peeled
            Some(Tip { refname: name.trim_end_matches("^{}").to_owned(), commit: commit.id() })
        })
        .collect();
    tips.sort();
    tips.dedup();
    tips
}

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
pub fn named_trees(repo: &Repository, tips: &[Oid], wanted: &BTreeSet<Oid>) -> Result<BTreeSet<Oid>> {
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
        found.extend(
            scan_commit(repo, &commit)?
                .pointers
                .iter()
                .map(|pointer| pointer.tree)
                .filter(|tree| wanted.contains(tree)),
        );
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
    let target = Target::of(remote);
    fetch_target(repo, &target)
        .map_err(|err| Error::new(format!("cannot read the parts container of {}: {err}", safe_remote(remote))))?;
    let fresh = Repository::open(repo.path())?;
    util::best_effort(fold_tracking(&fresh));
    let on_remote = lacking_on_remote(&fresh, remote, &target.track, Purpose::Sync)?;
    let n = publish(&fresh, remote, &on_remote, Purpose::Sync)?;
    if n > 0 {
        log(&format!("{n} parts tree(s) of commits already on {} added to its container", safe_remote(remote)));
    }
    Ok(())
}
