//! What the post-commit and pre-push hooks do.

use std::collections::HashSet;
use std::{env, result, slice};

use git2::{Commit, Oid, Repository};

use crate::storage::container::local::{tidy_staged, update_local};
use crate::storage::container::publish::{Purpose, SYNC_ENV, publish, push_url, safe_remote};
use crate::storage::container::refs::ref_names;
use crate::storage::container::scan::{PointerAt, UnreadableAt, scan_commit, zippy_filtered};
use crate::storage::container::tracking::fold_tracking;
use crate::storage::container::trees::{commit_at, exists, is_tree};
use crate::storage::container::{LOCAL, REF, STAGED, log};
use crate::text;
use crate::util::{self, Error, Result};

/// Hold the parts trees these commits name in refs/zippy/local, and tell the
/// user about pointers that cannot be checked out.
fn keep_commits(repo: &Repository, commits: &[Commit], message: &str) -> Result<()> {
    let mut pointers = Vec::new();
    for commit in commits {
        let found = scan_commit(repo, commit)?;
        for UnreadableAt { path, why } in found.unreadable.iter().filter(|bad| zippy_filtered(repo, &bad.path)) {
            log(&format!(
                "{}: the committed pointer names no usable parts tree ({why}); nobody can check it out. Re-add the document and amend the commit",
                text::one_line(path)
            ));
        }
        pointers.extend(found.pointers);
    }
    if pointers.is_empty() {
        return Ok(());
    }
    for PointerAt { path, tree } in pointers.iter().filter(|pointer| !exists(repo, pointer.tree)) {
        log(&format!(
            "{}: parts tree {tree} is missing; the document was not cleaned in this repository. Re-add it with: git add --renormalize -- {}",
            text::one_line(path),
            text::command_word(path)
        ));
    }
    let trees: Vec<Oid> = pointers.iter().map(|pointer| pointer.tree).collect();
    update_local(repo, &trees, None, message)?;
    Ok(())
}

/// After a commit: its parts trees move from refs/zippy/staged to refs/zippy/local.
pub fn post_commit(repo: &Repository) -> Result<()> {
    util::best_effort(fold_tracking(repo));
    let commit = repo.head()?.peel_to_commit()?;
    keep_commits(repo, slice::from_ref(&commit), &format!("zippy local: after commit {}", commit.id()))?;
    tidy_staged(repo)?;
    Ok(())
}

/// Refs that stay in this clone: unpublished versions and remote trackers.
fn is_private_ref(name: &str) -> bool {
    name == LOCAL || name == STAGED || name.starts_with("refs/zippy-remotes/")
}

/// Whether git means "no object" by this id: all zeros.
fn is_zero(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte == b'0')
}

/// One ref of a push, as git tells the pre-push hook.
struct PushedRef<'line> {
    /// the ref here
    local: &'line str,
    /// what it points at; all zeros when the ref is deleted on the remote
    local_oid: &'line str,
    /// the ref there
    remote: &'line str,
    /// what the remote has there now; all zeros for a new ref
    remote_oid: &'line str,
}

/// git's lines: <local ref> SP <local oid> SP <remote ref> SP <remote oid>.
/// Split on that one space: a ref name can hold other white space
/// (U+00A0), and a line this cannot read must not pass unchecked.
fn pushed_refs(lines: &[String]) -> Result<Vec<PushedRef<'_>>> {
    let mut refs = Vec::new();
    for line in lines.iter().map(|line| line.trim_end_matches(['\n', '\r'])).filter(|line| !line.is_empty()) {
        let fields: Vec<&str> = line.split(' ').collect();
        let &[local, local_oid, remote, remote_oid] = fields.as_slice() else {
            return Err(Error::new(format!(
                "not pushing: git zippy cannot read this line of the push: {}",
                text::one_line(line)
            )));
        };
        refs.push(PushedRef { local, local_oid, remote, remote_oid });
    }
    Ok(refs)
}

/// Whether this push is the one `publish` makes to send the container: git
/// runs the hook for it too, and there is nothing to do.
pub fn own_push() -> bool {
    env::var_os(SYNC_ENV).is_some_and(|value| !value.is_empty())
}

/// Before git sends the branch: publish the pushed commits' trees, push the container.
pub fn pre_push(repo: &Repository, remote: &str, lines: &[String]) -> Result<()> {
    util::best_effort(fold_tracking(repo));
    let refs = pushed_refs(lines)?;
    let private: Vec<&str> = refs
        .iter()
        .filter(|pushed| !is_zero(pushed.local_oid) && is_private_ref(pushed.local))
        .map(|pushed| pushed.local)
        .collect();
    if !private.is_empty() {
        return Err(Error::new(format!(
            "not pushing: {} belong(s) to this clone and must not be published (git push --mirror sends every ref). \
             Push branches and tags instead: git push {remote} --all && git push {remote} --tags",
            private.join(", "),
            remote = safe_remote(remote)
        )));
    }
    // `remote` must get every parts tree of the commits it is sent, and
    // only those: what this clone holds for other remotes stays here.
    let commits = pushed_commits(repo, remote, &refs)?;
    let needed = trees_to_publish(repo, &commits)?;
    publish(repo, remote, &needed, Purpose::Push).map(|_| ())
}

/// The commits a push sends, as far as this clone can tell what `remote` has.
fn pushed_commits(repo: &Repository, remote: &str, refs: &[PushedRef]) -> Result<Vec<Oid>> {
    // A tag may point at a tree or a blob: there are no commits to look through.
    let commit_of = |hex: &str| {
        let object = Oid::from_str(hex).ok().and_then(|oid| repo.find_object(oid, None).ok())?;
        Some(object.peel_to_commit().ok()?.id())
    };
    let mut tips = Vec::new();
    let mut hide = Vec::new();
    for pushed in refs {
        if is_zero(pushed.local_oid) || pushed.remote == REF {
            continue;
        }
        let Some(tip) = commit_of(pushed.local_oid) else { continue };
        tips.push(tip);
        if !is_zero(pushed.remote_oid) {
            hide.extend(commit_of(pushed.remote_oid));
        }
    }
    if tips.is_empty() {
        return Ok(tips);
    }
    let mut walk = repo.revwalk()?;
    for tip in tips {
        walk.push(tip)?;
    }
    for old in hide {
        util::best_effort(walk.hide(old));
    }
    // refs/remotes/<remote>/* say what the fetch url has. With a pushurl
    // that names another place they say nothing about where this push
    // goes: every commit sent is looked at, and `publish` skips the
    // trees that place's container already holds.
    let prefix = format!("refs/remotes/{remote}/");
    let known = push_url(remote).is_none();
    for refname in ref_names(repo)? {
        if known
            && refname.starts_with(&prefix)
            && let Some(commit) = commit_at(repo, &refname)
        {
            util::best_effort(walk.hide(commit.id()));
        }
    }
    Ok(walk.collect::<result::Result<_, _>>()?)
}

/// The parts trees these commits name. An error when nobody could check out
/// one of their documents: its pointer cannot be used, or its parts are not here.
fn trees_to_publish(repo: &Repository, commits: &[Oid]) -> Result<Vec<Oid>> {
    let mut pointers: Vec<PointerAt> = Vec::new();
    let mut seen: HashSet<Oid> = HashSet::new();
    let mut unreadable: Vec<String> = Vec::new();
    for id in commits {
        let found = scan_commit(repo, &repo.find_commit(*id)?)?;
        // Text that starts like a pointer at a path zippy does not filter
        // (a test fixture, documentation) is that project's own file.
        unreadable.extend(
            found
                .unreadable
                .iter()
                .filter(|bad| zippy_filtered(repo, &bad.path))
                .map(|bad| format!("{} ({}, commit {:.12})", text::one_line(&bad.path), bad.why, id.to_string())),
        );
        // of several paths with the same tree the first is named
        pointers.extend(found.pointers.into_iter().filter(|pointer| seen.insert(pointer.tree)));
    }
    if !unreadable.is_empty() {
        return Err(Error::new(format!(
            "not pushing: these pointers name no usable parts tree, so nobody could check them out: {}",
            first_ten(&unreadable)
        )));
    }
    pointers.retain(|pointer| is_tree(repo, pointer.tree) || zippy_filtered(repo, &pointer.path));
    let missing: Vec<String> = pointers
        .iter()
        .filter(|pointer| !is_tree(repo, pointer.tree))
        .map(|pointer| format!("{} ({:.12})", text::one_line(&pointer.path), pointer.tree.to_string()))
        .collect();
    if !missing.is_empty() {
        return Err(Error::new(format!(
            "not pushing: these pointers name parts trees this repository does not have, so nobody could check them out: {}",
            first_ten(&missing)
        )));
    }
    Ok(pointers.into_iter().map(|pointer| pointer.tree).collect())
}

/// The first ten of a list, for a message.
fn first_ten(list: &[String]) -> String {
    list.iter().take(10).cloned().collect::<Vec<_>>().join(", ")
}
