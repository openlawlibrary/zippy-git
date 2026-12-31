//! Pushing parts trees to a remote's container, also while others push to it.

use std::collections::BTreeSet;
use std::thread;
use std::time::Duration;

use git2::{Oid, Repository};

use crate::git;
use crate::storage::container::local::update_local;
use crate::storage::container::refs::commit_tree;
use crate::storage::container::sync::lacking_on_remote;
use crate::storage::container::tracking::{HELD_MESSAGE, fold_tracking, hold, keep_log, tracking_ref};
use crate::storage::container::trees::{commit_at, contains, tree_of, with_trees};
use crate::storage::container::{REF, log};
use crate::util::{self, Error, Result};

/// Set for the push of the container itself, so that its pre-push hook does nothing.
pub const SYNC_ENV: &str = "ZIPPY_PARTS_SYNC";

/// How often a container is built and pushed again when the remote's one moved.
const PUSH_ATTEMPTS: u32 = 3;

/// Whether a push failed because the remote's ref had moved or was locked.
fn is_race(stderr: &str) -> bool {
    ["non-fast-forward", "fetch first", "stale info", "cannot lock ref", "failed to update ref"]
        .iter()
        .any(|sign| stderr.contains(sign))
}

/// A push that failed over a "missing object": what git-lfs says, in this
/// process tree, when a background 'git gc' packs an object under it. Only
/// git's and git-lfs's own lines count, not what the remote sent ("remote:
/// ..."), and the id is not looked up: whether this clone has some object
/// is nothing a remote may learn from a second push.
fn moved_by_gc(stderr: &str) -> bool {
    stderr.lines().any(|line| !line.trim_start().starts_with("remote:") && line.contains("missing object"))
}

/// How long to wait for a running 'git gc' before the first new push; twice as long before the second.
const GC_WAIT: Duration = Duration::from_secs(2);

/// The place a push to a remote goes to.
pub struct Target {
    /// what to fetch its container from
    pub source: String,
    /// the ref here that tracks that container
    pub track: String,
}

impl Target {
    /// Where a push to `remote` goes. With a pushurl that differs from the url,
    /// the ref the fetch refspec fills belongs to another repository, whose
    /// container must not be sent to this one.
    pub fn of(remote: &str) -> Target {
        let source = push_url(remote).unwrap_or_else(|| remote.to_owned());
        Target { track: tracking_ref(&source), source }
    }
}

/// Why a container is pushed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// A push of a branch waits for it.
    Push,
    /// `git zippy sync`: no branch depends on it.
    Sync,
}

impl Purpose {
    /// `clause` when a branch push waits on this container push, else nothing.
    fn no_branch(self, clause: &'static str) -> &'static str {
        if self == Purpose::Sync { "" } else { clause }
    }
}

/// Fetch the container of `target` into its tracking ref.
/// Ok(false): that place has no container.
pub fn fetch_target(repo: &Repository, target: &Target) -> Result<bool> {
    let Target { source, track } = target;
    // the fetch replaces the tracking ref: keep what it holds now
    util::best_effort(fold_tracking(repo));
    let fetch = git::run_in_english(&["fetch", "--quiet", "--no-tags", source, &format!("+{REF}:{track}")], &[])?;
    if fetch.status.success() {
        return Ok(true);
    }
    let err = git::text(&fetch.stderr);
    if err.contains("couldn't find remote ref") || err.contains("could not find remote ref") {
        if let Ok(mut reference) = repo.find_reference(track) {
            util::best_effort(reference.delete());
        }
        // git removed the log with the ref
        keep_log(repo, track);
        return Ok(false);
    }
    Err(Error::new(format!("fetching {REF} failed:\n{}", err.trim())))
}

/// Make sure the container of `remote` holds the parts trees `needed`.
///
/// What is pushed is a commit built for that remote: its own container (as
/// last fetched or pushed) plus `needed`, and nothing else this clone has.
/// The push is conditional on the remote's container being the one this was
/// built on (--force-with-lease), so git never sends an object for an entry
/// the remote itself listed; when the remote's container moved, it is
/// fetched and the commit is built again. Nothing is pushed when the remote
/// already has every tree.
pub fn publish(repo: &Repository, remote: &str, needed: &[Oid], purpose: Purpose) -> Result<usize> {
    let target = Target::of(remote);
    let track = &target.track;
    let git_dir = repo.path().to_path_buf();
    let mut wanted: BTreeSet<Oid> = needed.iter().copied().collect();
    for attempt in 1..=PUSH_ATTEMPTS {
        let fresh = Repository::open(&git_dir)?;
        let theirs = commit_at(&fresh, track);
        // The lease is on what the remote ref holds, which need not be a
        // commit: a tag of the container is built on, a tree or blob put
        // there is replaced. Leased on the peeled commit (or on "absent")
        // no push could ever match, and every push with a document failed.
        let held = fresh.find_reference(track).ok().and_then(|reference| reference.target());
        let theirs_tree = tree_of(theirs.as_ref())?;
        let todo: Vec<Oid> = wanted.iter().copied().filter(|&tree| !contains(theirs_tree.as_ref(), tree)).collect();
        // held here first: checks that each is a tree, and keeps it from gc
        hold(&fresh, &todo)?;
        let Some(new_tree) = with_trees(&fresh, theirs_tree.as_ref(), &todo)? else {
            // the remote has them all
            update_local(&fresh, &[], None, "zippy local: after push")?;
            return Ok(0);
        };
        let commit = commit_tree(&fresh, new_tree, HELD_MESSAGE, &theirs.iter().collect::<Vec<_>>())?;
        let lease = format!("--force-with-lease={REF}:{}", held.map(|oid| oid.to_string()).unwrap_or_default());
        let spec = format!("{commit}:{REF}");
        let push = git::run_in_english(
            &["-c", "pack.useSparse=false", "push", "--quiet", &lease, remote, &spec],
            &[(SYNC_ENV, "1")],
        )?;
        if push.status.success() {
            // the remote has it: a tracking ref that cannot be written must
            // not fail the push; the next fetch sets it
            if let Err(err) = fresh.reference(track, commit, true, "git-zippy") {
                log(&format!("warning: {track} was not updated ({err})"));
            }
            keep_log(&fresh, track);
            update_local(&fresh, &[], None, "zippy local: after push")?;
            return Ok(todo.len());
        }
        let err = git::text(&push.stderr);
        if moved_by_gc(&err) {
            // git-lfs scans what is pushed with its own object reader, which
            // loses an object that a background 'git gc' packs meanwhile
            // (commits start one). The object is here: wait and push again.
            if attempt < PUSH_ATTEMPTS {
                log(&format!("the push of {REF} met a running 'git gc'; trying again (attempt {attempt})"));
                thread::sleep(GC_WAIT.saturating_mul(attempt));
                continue;
            }
            return Err(Error::new(format!(
                "pushing {REF} to {} failed{}. A 'git gc' seems to be \
                 running in this repository; push again when it is done:\n{}",
                safe_remote(remote),
                purpose.no_branch(", so the branch was not pushed either"),
                err.trim()
            )));
        }
        if !is_race(&err) {
            return Err(Error::new(format!(
                "pushing {REF} to {} failed{}:\n{}",
                safe_remote(remote),
                purpose.no_branch(", so the branch was not pushed either"),
                err.trim()
            )));
        }
        // The remote's container is not the one this was built on.
        let had = fetch_target(&fresh, &target).map_err(|why| {
            Error::new(format!(
                "the remote {REF} moved, and fetching it failed{}:\n{}",
                purpose.no_branch(", so the branch was not pushed"),
                why.message
            ))
        })?;
        let after_fetch = Repository::open(&git_dir)?;
        // A container that was replaced or removed may have lost parts of
        // commits the remote still has: they go back with this push.
        wanted.extend(lacking_on_remote(&after_fetch, remote, track, purpose)?);
        log(&format!(
            "the remote container {}; building on it (attempt {attempt})",
            if had { "moved" } else { "is gone" }
        ));
    }
    Err(Error::new(format!(
        "could not update {REF} on {} after {PUSH_ATTEMPTS} attempts{}. Try again, or run 'git zippy sync'",
        safe_remote(remote),
        purpose.no_branch("; the branch was not pushed")
    )))
}

/// A remote for a message or a commit: a URL may carry a password.
pub fn safe_remote(remote: &str) -> String {
    if let Some((scheme, rest)) = remote.split_once("://")
        && let Some((user, host)) = rest.split_once('@')
        && !user.contains('/')
    {
        return format!("{scheme}://{host}");
    }
    remote.to_owned()
}

/// The URL `git push <remote>` uses, when it is not the fetch URL.
pub fn push_url(remote: &str) -> Option<String> {
    let url = |args: &[&str]| {
        let output = git::run_in_english(args, &[]).ok()?;
        let text = git::text(&output.stdout).trim().to_owned();
        (output.status.success() && !text.is_empty()).then_some(text)
    };
    let push = url(&["remote", "get-url", "--push", remote])?;
    (url(&["remote", "get-url", remote]).as_deref() != Some(push.as_str())).then_some(push)
}
