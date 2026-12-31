//! `git zippy verify`: whether every pointer of a revision can be checked out.

use std::collections::HashSet;
use std::fmt::Write as _;

use git2::{Oid, Repository, Tree};

use crate::document::pointer;
use crate::storage::container::LOCAL;
use crate::storage::container::local::{Published, staged_entries};
use crate::storage::container::scan::{Found, pointers_at, zippy_filtered};
use crate::storage::container::sync::remote_tips;
use crate::storage::container::tracking::tracking_ref;
use crate::storage::container::trees::{commit_at, contains, exists, is_tree, tree_at, tree_of};
use crate::text;
use crate::util::{self, Result};

/// What verify says below its list when parts are missing on a remote.
const NOT_PUBLISHED_HELP: &str = "
NOT PUBLISHED: the commit is on a branch of the named remote, but that
remote's parts container (as last fetched or pushed here) lacks these parts;
this clone has them. Nobody who clones from that remote can check these
documents out. Likely causes: the branch was pushed without zippy's pre-push
hook ('git push --no-verify', hooks turned off with core.hooksPath, a tool
that does not run hooks), or the push of the container failed.
To fix it, run in this clone, for each remote named:
    git zippy sync <remote>
It publishes the parts of commits that are already on the remote. Then run
'git zippy verify' again. Other clones that failed to check these documents
out: 'git fetch', then 'git zippy checkout'.";

/// What verify says below its list when documents are stored whole.
const PLAIN_HELP: &str = "
PLAIN DOCUMENT: these files have filter=zippy, but the commit holds the
document itself (added where zippy was not installed, uploaded through a web
interface, or older than zippy in this repository). Nothing is wrong: they
check out as they are and stay that way until someone changes them; the
changed version is then stored unpacked like any other. To store them
unpacked now: git zippy convert [PATH...], then commit.";

/// Every pointer at `rev` has its parts tree, kept from gc.
pub fn verify(repo: &Repository, rev: &str) -> Result<i32> {
    let commit = repo.revparse_single(rev)?.peel_to_commit()?;
    let tree = commit.tree()?;
    let published = Published::load(repo)?;
    let local = commit_at(repo, LOCAL);
    let local_tree = tree_of(local.as_ref())?;
    let staged: HashSet<String> = staged_entries(repo)?.into_values().collect();
    let kept_here = |tree_id: &str| contains(local_tree.as_ref(), tree_id) || staged.contains(tree_id);
    // The remotes whose branches hold the commit: each must have the parts in
    // its own container (as last fetched or pushed), not merely some remote.
    let mut on_remotes: Vec<(String, Option<Tree>)> = Vec::new();
    for name in repo.remotes()?.iter().flatten() {
        let holds = |oid: &Oid| *oid == commit.id() || repo.graph_descendant_of(*oid, commit.id()).unwrap_or(false);
        if remote_tips(repo, name)?.iter().any(holds) {
            on_remotes.push((name.to_owned(), tree_at(repo, &tracking_ref(name))));
        }
    }
    let pushed = !on_remotes.is_empty();
    let (mut bad, mut ok, mut unpublished, mut not_published) = (0, 0, 0, 0);
    let mut found = Found::default();
    pointers_at(repo, &tree, "", &mut found)?;
    // Text that starts like a pointer at a path zippy does not filter is the
    // project's own file (a test fixture, documentation), unless it works.
    let before = found.pointers.len() + found.unreadable.len();
    found.unreadable.retain(|(path, _)| zippy_filtered(repo, path));
    found.pointers.retain(|(path, tree_id)| is_tree(repo, tree_id) || zippy_filtered(repo, path));
    let total = found.pointers.len() + found.unreadable.len();
    let ignored = before - total;
    let mut out = String::new();
    // a file name is the repository's text: one line each, control characters visible
    let shown = Found {
        pointers: found
            .pointers
            .into_iter()
            .map(|(path, tree_id)| (text::one_line(&path).into_owned(), tree_id))
            .collect(),
        unreadable: found.unreadable.into_iter().map(|(path, why)| (text::one_line(&path).into_owned(), why)).collect(),
        plain: found.plain.iter().map(|path| text::one_line(path).into_owned()).collect(),
    };
    for (path, why) in &shown.unreadable {
        util::best_effort(writeln!(out, "UNREADABLE POINTER  {path}  {why}"));
        bad += 1;
    }
    if shown.unreadable.iter().any(|(_, why)| why.contains(pointer::OTHER_FORMAT)) {
        util::best_effort(writeln!(out, "  {}", pointer::OTHER_FORMAT_HINT));
    }
    for path in &shown.plain {
        util::best_effort(writeln!(
            out,
            "PLAIN DOCUMENT  {path}  (committed as the document itself; stored whole until it changes)"
        ));
    }
    for (path, tree_id) in shown.pointers {
        let lacking: Vec<&str> = on_remotes
            .iter()
            .filter(|(_, container)| !contains(container.as_ref(), &tree_id))
            .map(|(n, _)| n.as_str())
            .collect();
        if !exists(repo, &tree_id) {
            util::best_effort(writeln!(out, "MISSING OBJECT  {path}  {tree_id}"));
            bad += 1;
        } else if !is_tree(repo, &tree_id) {
            util::best_effort(writeln!(out, "NOT A TREE  {path}  {tree_id}"));
            bad += 1;
        } else if (pushed && lacking.is_empty()) || (!pushed && published.has(&tree_id)) {
            ok += 1;
        } else if !pushed && kept_here(&tree_id) {
            unpublished += 1;
            ok += 1;
        } else if published.has(&tree_id) || kept_here(&tree_id) {
            util::best_effort(writeln!(
                out,
                "NOT PUBLISHED  {path}  {tree_id}  (not in the container of: {})",
                lacking.join(", ")
            ));
            not_published += 1;
            bad += 1;
        } else {
            util::best_effort(writeln!(out, "NOT IN CONTAINER  {path}  {tree_id}"));
            bad += 1;
        }
    }
    let note = if unpublished > 0 { format!(", {unpublished} not pushed yet ({LOCAL})") } else { String::new() };
    let plain = if shown.plain.is_empty() {
        String::new()
    } else {
        format!("; {} document(s) stored whole", shown.plain.len())
    };
    let other = if ignored > 0 {
        format!("; {ignored} file(s) that only look like pointers ignored (no filter=zippy)")
    } else {
        String::new()
    };
    util::best_effort(writeln!(out, "{total} pointer(s) at {rev}: {ok} ok{note}, {bad} problem(s){plain}{other}"));
    if not_published > 0 {
        out.push_str(NOT_PUBLISHED_HELP);
        out.push('\n');
    }
    if !shown.plain.is_empty() {
        out.push_str(PLAIN_HELP);
        out.push('\n');
    }
    print!("{out}");
    Ok(i32::from(bad > 0))
}
