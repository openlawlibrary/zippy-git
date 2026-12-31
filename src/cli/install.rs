//! `git zippy install` and `git zippy uninstall`.

use std::env;
use std::path::Path;

use super::{VERSION, repo_dir};
use crate::git;
use crate::integration::{setup, track};
use crate::util::{Error, Result};

/// What git's config runs for the filter command `sub`.
fn filter_value(sub: &str) -> String {
    let exe = setup::exe();
    format!("\"{}\" {sub}", exe.display())
}

/// Whether a program of this name is on PATH.
#[cfg(unix)]
fn on_path(name: &str) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    let ok = |path: &Path| path.metadata().is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0);
    env::var_os("PATH").is_some_and(|ps| env::split_paths(&ps).any(|dir| ok(&dir.join(name))))
}

/// Whether a program of this name is on PATH, with one of PATHEXT's extensions.
#[cfg(windows)]
fn on_path(name: &str) -> bool {
    let pathext = env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned());
    let ok = |dir: &Path| pathext.split(';').any(|ext| !ext.is_empty() && dir.join(format!("{name}{ext}")).is_file());
    env::var_os("PATH").is_some_and(|ps| env::split_paths(&ps).any(|dir| ok(&dir)))
}

/// `git zippy install`: configure the filter, and set up the repository the user is in.
pub fn install(local: bool, force: bool) -> Result<i32> {
    let repo = repo_dir();
    if local && repo.is_none() {
        return Err(Error::new("--local: not inside a git repository".into()));
    }
    let scope = if local { "--local" } else { "--global" };
    for (key, value) in [
        ("filter.zippy.clean", filter_value("clean %f")),
        ("filter.zippy.smudge", filter_value("smudge %f")),
        ("filter.zippy.process", filter_value("filter-process")),
        ("filter.zippy.required", "true".to_owned()),
    ] {
        if !git::run(&["config", scope, key, &value], None).0 {
            return Err(Error::new(format!("git config {scope} {key} failed; nothing more was changed")));
        }
    }
    git::run(&["config", scope, "--unset", "zippy.python"], None);
    println!(
        "git zippy {VERSION}: filter configured ({}), binary {}",
        if local { "this repository" } else { "~/.gitconfig" },
        setup::exe().display()
    );
    if let Some(repo_dir) = &repo {
        let uses = !track::zippy_lines(repo_dir).is_empty();
        if local || uses {
            for step in setup::setup_repo(repo_dir, force) {
                println!("  {}: {}", step.what, step.outcome);
            }
        }
        if uses
            && let Ok(found) = track::pointer_files(repo_dir, &[], None)
            && !found.is_empty()
        {
            for line in track::report(&found) {
                println!("  {line}");
            }
        }
    }
    if !on_path("git-lfs") {
        println!("  note: git-lfs not found; zippy-lfs images cannot be uploaded or downloaded");
    }
    Ok(0)
}

/// `git zippy uninstall`: undo what `install` did.
pub fn uninstall(local: bool) -> i32 {
    let scope = if local { "--local" } else { "--global" };
    git::run(&["config", scope, "--remove-section", "filter.zippy"], None);
    git::run(&["config", scope, "--unset", "zippy.python"], None);
    println!("filter configuration removed ({})", if local { "this repository" } else { "~/.gitconfig" });
    if let Some(repo) = repo_dir() {
        for step in setup::remove_repo(&repo) {
            println!("  {}: {}", step.what, step.outcome);
        }
    }
    println!("documents, pointers and refs/zippy/parts are kept");
    if !local {
        println!(
            "note: other repositories set up for git zippy keep their hooks (they cannot be found from here), \
             and those hooks still publish document parts at each push. To remove them, in each such repository:\n  \
             1. cd <the repository>\n  \
             2. git zippy uninstall --local\n  \
             or, once git-zippy itself is gone, delete .git/hooks/pre-push and .git/hooks/post-commit there \
             if their second line starts with '# git-zippy hook' (until then every push stops and says so)"
        );
    }
    0
}
