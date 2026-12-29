//! What has to hold, read back through git:
//!
//! - a document in the working tree is the exact bytes that went in, and git
//!   sees no change (`git status` is clean, because clean is deterministic);
//! - every version of every document on a branch checks out byte-identical,
//!   in a new clone too;
//! - `git zippy verify` passes for every pushed branch;
//! - gc never loses a committed version.

use std::collections::{BTreeMap, HashSet};

use super::git::{Output, Repo, head, is_pointer, sha256};
use super::scenario::{Client, Scenario};

/// The filters log into the working tree.
const LOGS: [&str; 2] = ["?? zippy_clean.log", "?? zippy_smudge.log"];

#[track_caller]
pub fn status_clean(repo: &Repo) {
    let status = repo.status();
    let lines: Vec<&str> = status.lines().filter(|l| !LOGS.contains(l)).collect();
    assert!(lines.is_empty(), "{}: git status is not clean:\n{}", repo.name, lines.join("\n"));
}

/// `data` is what the pointer's HASH says and what the test wrote.
#[track_caller]
fn as_written(scenario: &Scenario, hash: &str, data: &[u8], place: &str) {
    assert_eq!(sha256(data), hash, "{place}: not the bytes of the pointer's HASH");
    let known = scenario.known(hash).unwrap_or_else(|| panic!("{place}: HASH {hash} is no version this test wrote"));
    assert!(data == known.bytes(), "{place}: differs from the bytes written");
}

/// Every document at HEAD is in the working tree as written. Returns how many.
#[track_caller]
pub fn worktree(client: &Client) -> usize {
    let paths = client.documents("HEAD");
    for path in &paths {
        let hash = &client.pointer("HEAD", path)["HASH"];
        let data = client.read(path);
        let place = format!("{}:{path}", client.name);
        assert!(
            !is_pointer(&data),
            "{place} holds pointer text; zippy_smudge.log:\n{}",
            client.text_or_empty("zippy_smudge.log")
        );
        as_written(&client.scenario, hash, &data, &place);
    }
    status_clean(client);
    paths.len()
}

#[track_caller]
pub fn verify(repo: &Repo, revs: &[&str]) {
    for rev in revs {
        repo.run(&["zippy", "verify", rev]);
    }
}

/// Every version of every document reachable from revs checks out as written;
/// the working tree is not touched. Returns the number of versions.
#[track_caller]
pub fn all_versions(client: &Client, revs: &[&str]) -> usize {
    let mut seen = HashSet::new();
    for commit in client.commits(revs) {
        for path in client.documents(&commit) {
            let blob = client.git(&["rev-parse", &format!("{commit}:{path}")]);
            let kind = path.rsplit('.').next().unwrap().to_string();
            if !seen.insert((blob, kind)) {
                continue;
            }
            let hash = &client.pointer(&commit, &path)["HASH"];
            let place = format!("{}:{}:{path}", client.name, &commit[..10]);
            as_written(&client.scenario, hash, &client.checkout_bytes(&commit, &path), &place);
        }
    }
    seen.len()
}

pub fn remote_branches(repo: &Repo) -> Vec<String> {
    let all = repo.refs("refs/remotes/origin/");
    all.into_iter().filter(|b| !b.ends_with("/HEAD") && b != "origin").collect()
}

/// A new clone of the origin has everything: the checkout, and on every pushed
/// branch what verify says and every version. Returns the clone.
#[track_caller]
pub fn fresh_clone(scenario: &Scenario) -> Client {
    fresh_clone_with(scenario, &[])
}

#[track_caller]
pub fn fresh_clone_with(scenario: &Scenario, args: &[&str]) -> Client {
    let fresh = scenario.fresh_clone_with(args);
    if fresh.rev_parse("HEAD").is_some() {
        worktree(&fresh);
    }
    let branches = remote_branches(&fresh);
    let branches: Vec<&str> = branches.iter().map(String::as_str).collect();
    verify(&fresh, &branches);
    all_versions(&fresh, &branches);
    fresh
}

/// After gc has dropped everything unreachable, every version on revs (or on
/// every local branch) still checks out, with no origin to fetch from.
#[track_caller]
pub fn survives_gc(client: &Client, revs: &[&str]) -> usize {
    client.gc_prune();
    let branches = client.branches();
    let all: Vec<&str> = branches.iter().map(String::as_str).collect();
    client.offline(|| all_versions(client, if revs.is_empty() { &all } else { revs }))
}

#[track_caller]
pub fn on_origin(scenario: &Scenario, branch: &str) -> String {
    let at = scenario.origin.rev_parse(&format!("refs/heads/{branch}"));
    at.unwrap_or_else(|| panic!("{branch} is not on the origin"))
}

#[track_caller]
pub fn on_origin_at(scenario: &Scenario, branch: &str, commit: &str) {
    assert_eq!(on_origin(scenario, branch), commit, "{branch} on the origin");
}

#[track_caller]
pub fn not_on_origin(scenario: &Scenario, branch: &str) {
    let at = scenario.origin.rev_parse(&format!("refs/heads/{branch}"));
    assert_eq!(at, None, "{branch} reached the origin");
}

#[track_caller]
pub fn origin_lacks<'a>(scenario: &Scenario, oids: impl IntoIterator<Item = &'a String>) {
    let there: Vec<_> = oids.into_iter().filter(|o| scenario.origin.has_object(o)).collect();
    assert!(there.is_empty(), "the origin has what it should not: {there:?}");
}

/// The parts tree of every document at rev, by path.
pub fn trees_at(repo: &Repo, rev: &str) -> BTreeMap<String, String> {
    repo.documents(rev).into_iter().map(|p| (p.clone(), repo.pointer(rev, &p)["TREE"].clone())).collect()
}

pub fn blob_oid(data: &[u8]) -> String {
    git2::Oid::hash_object(git2::ObjectType::Blob, data).unwrap().to_string()
}

/// Where Git LFS keeps an object, below its folder.
pub fn lfs_path(oid: &str) -> String {
    format!("lfs/objects/{}/{}/{oid}", &oid[..2], &oid[2..4])
}

/// A part's bytes are in the origin's LFS store and not a blob there, or the
/// other way round.
#[track_caller]
pub fn lfs_on_origin(scenario: &Scenario, content: &[u8], in_lfs: bool) {
    let stored = scenario.origin.path.join(lfs_path(&sha256(content))).is_file();
    let blob = scenario.origin.has_object(&blob_oid(content));
    assert_eq!((stored, blob), (in_lfs, !in_lfs), "(in LFS, as a git blob) on the origin");
}

#[track_caller]
pub fn hooks_installed(repo: &Repo) {
    let hooks = repo.path.join(repo.git(&["rev-parse", "--git-path", "hooks"]));
    for h in ["post-commit", "pre-push"] {
        assert!(hooks.join(h).is_file(), "{}: no {h} hook", repo.name);
    }
}

/// A command ended with a message, not with a crash.
#[track_caller]
pub fn no_crash(out: &Output) {
    // stdout may be a document: only its start can hold a message
    let text = String::from_utf8_lossy(&out.out[..out.out.len().min(4096)]).into_owned() + &out.stderr();
    for mark in [
        "panicked at",
        "RUST_BACKTRACE",
        "[zippy] internal error",
        "stack backtrace",
        "Segmentation fault",
        "core dumped",
    ] {
        assert!(!text.contains(mark), "crashed: {out}");
    }
}

/// A rebuild failed, and the file holds its pointer: not part of a document,
/// and not nothing.
#[track_caller]
pub fn holds_pointer_text(repo: &Repo, path: &str) {
    let data = repo.read(path);
    assert!(
        data == repo.pointer_text("HEAD", path),
        "{}:{path}: expected the pointer text, got {} bytes: {:?}",
        repo.name,
        data.len(),
        head(&data)
    );
}

/// The parts tree is not in a repository it was not sent to.
#[track_caller]
pub fn not_there(repo: &Repo, tree: &str) {
    assert!(!repo.has_object(tree), "{} was sent the parts of a document it was not pushed", repo.name);
}
