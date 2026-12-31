//! Moving a ref that others may move at the same time, and the small pieces of
//! git that everything here needs.

use std::path::PathBuf;
use std::process;
use std::thread;
use std::time::{self, Duration, SystemTime};

use git2::{Commit, Oid, Repository, Signature};

use crate::git;
use crate::storage::container::trees::commit_at;
use crate::util::{Error, Result};

/// What git takes as the old value of a ref that must not exist yet.
const ZERO_OID: &str = "0000000000000000000000000000000000000000";

/// Compare-and-swap attempts on a local zippy ref. Another git command's
/// clean (an IDE's background status beside the user's add) can hold the ref
/// lock or move the ref; with a few attempts and no pause, ~1 in 10 of 12
/// concurrent cleans lost its refs/zippy/staged entry.
const REF_ATTEMPTS: usize = 60;

/// Sleep before attempt `n` (none before the first): growing, capped at
/// 50 ms, with jitter so racing processes do not retry in step.
fn backoff(n: usize) {
    if n == 0 {
        return;
    }
    let nanos = SystemTime::now().duration_since(time::UNIX_EPOCH).map_or(0, |duration| duration.subsec_nanos());
    let jitter = (nanos ^ process::id().wrapping_mul(2_654_435_761)) % 1000;
    let base = (1_u64 << n.min(6)).min(50) * 1000;
    thread::sleep(Duration::from_micros(base + u64::from(jitter) * 10));
}

/// Who the commits of the zippy refs are by.
pub fn signature(repo: &Repository) -> Result<Signature<'static>> {
    // no user.name or user.email: these commits still have to be made
    Ok(repo.signature().or_else(|_| Signature::now("git-zippy", "git-zippy@localhost"))?)
}

/// Move `refname` from `old` to `new` only if it still is `old`.
fn compare_and_swap(repo: &Repository, refname: &str, new: Option<Oid>, old: Option<Oid>) -> bool {
    let git_dir = repo.path().to_string_lossy().into_owned();
    let mut args = vec!["--git-dir", &git_dir, "update-ref", "-m", "git-zippy"];
    let (new_text, old_text) = (new.map(|oid| oid.to_string()), old.map(|oid| oid.to_string()));
    match &new_text {
        None => args.extend(["-d", refname, old_text.as_deref().unwrap_or("")]),
        Some(text) => args.extend([refname, text, old_text.as_deref().unwrap_or(ZERO_OID)]),
    }
    git::run_in_english(&args, &[]).is_ok_and(|output| output.status.success())
}

/// What a zippy ref should point at next.
pub enum Next {
    /// What it points at now.
    Same,
    /// Nothing: the ref goes.
    Gone,
    /// A commit of this tree without parents.
    Alone(Oid),
    /// A commit of this tree on top of the one it points at now.
    OnTop(Oid),
}

/// Moves `refname` to what `plan` makes of the commit it points at, and returns
/// what `plan` returned with it. Another git command can move or lock the ref
/// meanwhile: then `plan` is asked again.
pub fn move_ref<T, F: Fn(Option<&Commit>) -> Result<(Next, T)>>(
    repo: &Repository,
    refname: &str,
    message: &str,
    plan: F,
) -> Result<T> {
    for attempt in 0..REF_ATTEMPTS {
        backoff(attempt);
        let current = commit_at(repo, refname);
        let (next, result) = plan(current.as_ref())?;
        let (tree, parents) = match next {
            Next::Same => return Ok(result),
            Next::Gone => (None, Vec::new()),
            Next::Alone(tree) => (Some(tree), Vec::new()),
            Next::OnTop(tree) => (Some(tree), current.iter().collect()),
        };
        let new = tree.map(|id| commit_tree(repo, id, message, &parents)).transpose()?;
        let old = current.as_ref().map(Commit::id);
        if (new.is_none() && old.is_none()) || compare_and_swap(repo, refname, new, old) {
            return Ok(result);
        }
    }
    Err(Error::new(format!("could not update {refname}: it kept changing")))
}

/// A commit of `tree`; no ref points at it yet.
pub fn commit_tree(repo: &Repository, tree: Oid, message: &str, parents: &[&Commit]) -> Result<Oid> {
    let who = signature(repo)?;
    Ok(repo.commit(None, &who, &who, &format!("{message}\n"), &repo.find_tree(tree)?, parents)?)
}

/// The commits a ref's log in `at` names, those that are still in `repo`.
pub fn logged(repo: &Repository, at: &Repository, name: &str) -> Vec<Oid> {
    let log = at.reflog(name);
    let ids = log.iter().flat_map(|reflog| reflog.iter()).flat_map(|entry| [entry.id_new(), entry.id_old()]);
    ids.filter(|id| repo.find_commit(*id).is_ok()).collect()
}

/// This repository as seen from each of its worktrees (the main one and the
/// linked ones): each has its own index, HEAD and rebase state. `repo`
/// itself when the others cannot be opened.
pub fn worktree_repos(repo: &Repository) -> Vec<Repository> {
    let mut out: Vec<Repository> = Repository::open(repo.commondir()).into_iter().collect();
    for name in repo.worktrees().iter().flat_map(|names| names.iter()).flatten() {
        out.extend(repo.find_worktree(name).and_then(|worktree| Repository::open_from_worktree(&worktree)));
    }
    if !out.iter().any(|known| known.path() == repo.path()) {
        out.extend(Repository::open(repo.path()));
    }
    out
}

/// The full names of all refs.
pub fn ref_names(repo: &Repository) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for result in repo.references()? {
        let reference = result?;
        if let Some(n) = reference.name() {
            out.push(n.to_owned());
        }
    }
    Ok(out)
}

/// A ref and the commit it points at.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Tip {
    /// the ref's full name
    pub refname: String,
    /// the commit
    pub commit: Oid,
}

/// The folder for zippy's own files, shared by all worktrees.
pub fn zippy_dir(repo: &Repository) -> PathBuf {
    repo.commondir().join("zippy")
}
