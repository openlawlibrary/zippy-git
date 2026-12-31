//! Running git, and finding the repository it is working on.
//!
//! Three calls start git themselves, because they pass its messages on or
//! limit what they read: `cli::documents::convert`, `checkout::checkout` and
//! the download in `storage::lfs`.

use std::ffi::OsString;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::{env, thread};

use git2::{Oid, Repository};

use crate::util::{self, Error, Result};

/// The mode git gives a folder in a tree.
pub const MODE_TREE: i32 = 0o040_000;
/// The mode of an ordinary file.
pub const MODE_FILE: i32 = 0o100_644;
/// The mode of a file that can be run.
pub const MODE_PROGRAM: i32 = 0o100_755;
/// The mode of a symbolic link.
pub const MODE_LINK: i32 = 0o120_000;

/// The object id that `text` is in full, 40 hex digits; `Oid::from_str` also takes a part of one.
pub fn full_oid(text: &str) -> Option<Oid> {
    if text.len() == 40 { Oid::from_str(text).ok() } else { None }
}

/// The repository git is working on. git runs filters and hooks with
/// `GIT_DIR` set when the repository is not simply above the current folder
/// (`git --git-dir=X --work-tree=Y`, `git -C`, some worktree set-ups).
pub fn discover() -> Result<Repository> {
    if env::var_os("GIT_DIR").is_some_and(|value| !value.is_empty()) {
        return Ok(Repository::open_from_env()?);
    }
    Ok(Repository::discover(env::current_dir()?)?)
}

/// The working tree of `repo`; the current folder when it has none.
pub fn workdir(repo: &Repository) -> PathBuf {
    repo.workdir().map_or_else(|| env::current_dir().unwrap_or_default(), Path::to_path_buf)
}

/// Run git, in `dir` if given: whether it succeeded, and what it printed.
pub fn run(args: &[&str], dir: Option<&Path>) -> (bool, String) {
    let mut command = Command::new("git");
    command.args(args);
    if let Some(folder) = dir {
        command.current_dir(folder);
    }
    command.output().map(|output| (output.status.success(), text(&output.stdout))).unwrap_or_default()
}

/// Run git in `dir` with `input` on its standard input; its output, or an error that says why it failed.
pub fn output(args: &[&str], dir: &Path, input: Option<&[u8]>) -> Result<Vec<u8>> {
    let mut command = Command::new("git");
    command.args(args).current_dir(dir).stdout(Stdio::piped()).stderr(Stdio::piped());
    command.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() });
    let mut child = command.spawn()?;
    let stdin = child.stdin.take();
    // written while the output is read: git waits for its output to be taken
    // before it reads on
    let out = thread::scope(|scope| {
        if let (Some(mut pipe), Some(data)) = (stdin, input) {
            scope.spawn(move || util::best_effort(pipe.write_all(data)));
        }
        child.wait_with_output()
    })?;
    if !out.status.success() {
        return Err(Error::new(format!("git {} failed: {}", args.join(" "), text(&out.stderr).trim())));
    }
    Ok(out.stdout)
}

/// Run git with extra environment variables, for a caller that reads its
/// messages. What git says decides what happens next ("couldn't find remote
/// ref", "non-fast-forward"), so it is not in the user's language.
pub fn run_in_english(args: &[&str], extra_env: &[(&str, &str)]) -> Result<Output> {
    let mut command = Command::new("git");
    command.args(args).env("LANGUAGE", "C").env("LC_MESSAGES", "C").envs(extra_env.iter().copied());
    Ok(command.output()?)
}

/// What git printed, as text.
pub fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A path as git printed it. Unix paths are bytes; elsewhere git prints UTF-8.
#[cfg(unix)]
pub fn path_from_bytes(bytes: &[u8]) -> OsString {
    use std::os::unix::ffi::OsStringExt as _;
    OsString::from_vec(bytes.to_vec())
}

/// A path as git printed it. Unix paths are bytes; elsewhere git prints UTF-8.
#[cfg(not(unix))]
pub fn path_from_bytes(bytes: &[u8]) -> OsString {
    text(bytes).into()
}

/// The path git gives `name`, a file or folder of the git dir.
pub fn path_in_git_dir(repo_dir: &Path, name: &str) -> Option<PathBuf> {
    let said = run(&["rev-parse", "--git-path", name], Some(repo_dir)).1;
    let path = said.trim();
    if path.is_empty() { None } else { Some(repo_dir.join(path)) }
}
