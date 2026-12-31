//! The commands on the parts container: verify, sync, prune and the hooks.

use super::filter::read_stdin;
use super::repo_dir;
use crate::git;
use crate::integration::{checkout, setup};
use crate::storage::container::{self, Pruned};
use crate::text;
use crate::util::Result;

/// The exit code of a command on the container; its error goes where the
/// container's other messages go.
pub fn reported(result: Result<i32>) -> i32 {
    result.unwrap_or_else(|err| {
        container::log(&format!("error: {err}"));
        1
    })
}

/// `git zippy verify`: check every pointer of `rev`, or of HEAD and the
/// working tree.
pub fn verify(rev: Option<&str>) -> Result<i32> {
    let report = container::verify(&git::discover()?, rev.unwrap_or("HEAD"))?;
    print!("{report}");
    let unfinished = rev.is_none() && worktree_pointers();
    Ok(i32::from(unfinished || report.problems() > 0))
}

/// Name the files of the working tree that hold pointer text; whether there are any.
fn worktree_pointers() -> bool {
    let Some(repo) = repo_dir() else { return false };
    let found = checkout::pointer_files(&repo, &[], None).unwrap_or_default();
    for path in &found {
        println!("POINTER TEXT  {}", text::one_line(path));
    }
    if !found.is_empty() {
        println!(
            "{} document(s) in the working tree hold pointer text; restore them with: git zippy checkout",
            found.len()
        );
    }
    !found.is_empty()
}

/// `git zippy sync`: send `remote` the parts it lacks.
pub fn sync(remote: &str) -> Result<i32> {
    let repo = git::discover()?;
    container::sync_command(&repo, remote)?;
    Ok(0)
}

/// `git zippy prune`: drop unpushed versions that nothing names any more.
pub fn prune() -> Result<i32> {
    let Pruned { kept, dropped } = container::prune(&git::discover()?)?;
    println!("{}: {dropped} parts tree(s) dropped, {kept} kept", container::LOCAL);
    Ok(0)
}

/// `git zippy hook post-commit`.
pub fn post_commit() -> Result<i32> {
    container::post_commit(&git::discover()?)?;
    Ok(0)
}

/// `git zippy hook pre-push`: `args` are the remote's name and address, and
/// what is pushed comes on standard input.
pub fn pre_push(args: &[String]) -> Result<i32> {
    let repo = git::discover()?;
    let input = String::from_utf8_lossy(&read_stdin()).into_owned();
    if container::own_push() {
        return Ok(0);
    }
    // a remote added since the set-up is missing the parts at a fetch
    setup::add_refspecs(&git::workdir(&repo));
    let lines: Vec<String> = input.lines().map(str::to_owned).collect();
    container::pre_push(&repo, args.first().map_or("origin", String::as_str), &lines)?;
    Ok(0)
}
