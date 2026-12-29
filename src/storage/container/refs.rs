//! Moving a ref that others may move at the same time, and the small pieces of
//! git that everything here needs.

use std::path::PathBuf;
use std::process::{self, Command, Output};
use std::thread;
use std::time::{self, Duration, SystemTime};

use git2::{Oid, Repository, Signature};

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

/// Run git with these arguments and extra environment variables.
pub fn git(args: &[&str], env: &[(&str, &str)]) -> Result<Output> {
    let mut command = Command::new("git");
    command.args(args);
    // what git says decides what happens next ("couldn't find remote ref",
    // "non-fast-forward"): not in the user's language
    command.env("LANGUAGE", "C").env("LC_MESSAGES", "C");
    for (key, value) in env {
        command.env(key, value);
    }
    Ok(command.output()?)
}

/// What git printed, as text.
pub fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Move `refname` from `old` to `new` only if it still is `old`.
pub fn cas(repo: &Repository, refname: &str, new: Option<&str>, old: Option<&str>) -> bool {
    let gd = repo.path().to_string_lossy().into_owned();
    let mut args = vec!["--git-dir", &gd, "update-ref", "-m", "git-zippy"];
    let old_s = old.unwrap_or(ZERO_OID).to_owned();
    match new {
        None => args.extend(["-d", refname, old.unwrap_or("")]),
        Some(n) => args.extend([refname, n, &old_s]),
    }
    git(&args, &[]).is_ok_and(|output| output.status.success())
}

/// Runs `step` until it has moved `refname` (Some): another git command can
/// move or lock the ref meanwhile.
pub fn retry<T, F: Fn() -> Result<Option<T>>>(refname: &str, step: F) -> Result<T> {
    for attempt in 0..REF_ATTEMPTS {
        backoff(attempt);
        if let Some(done) = step()? {
            return Ok(done);
        }
    }
    Err(Error(format!("could not update {refname}: it kept changing")))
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
        out.extend(repo.find_worktree(name).and_then(|wt| Repository::open_from_worktree(&wt)));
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

/// Refs with the commit each points at.
pub type Tips = Vec<(String, Oid)>;

/// The folder for zippy's own files, shared by all worktrees.
pub fn zippy_dir(repo: &Repository) -> PathBuf {
    repo.commondir().join("zippy")
}
