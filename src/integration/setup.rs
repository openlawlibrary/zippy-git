//! Per-repository setup on the first filter run (hooks,
//! container fetch refspec), and its removal.

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{env, fmt, io, thread};

use crate::storage::container;
use crate::{git, util};

/// Goes up when `setup_repo` or a hook changes. A repository set up by another version is set up
/// again on its next filter run, hooks included.
pub const SETUP_VERSION: &str = "7";
/// The line that tells our hooks from others.
pub const MARKER: &str = "# git-zippy hook";
/// The hooks git zippy needs: to record new documents, and to push their parts.
pub const HOOK_NAMES: [&str; 2] = ["post-commit", "pre-push"];
/// Hooks that earlier versions installed; removed when found.
pub const RETIRED_HOOKS: [&str; 2] = ["post-rewrite", "pre-auto-gc"];

/// `text` as one word of a hook, which is a script for sh.
pub fn script_word(text: &str) -> String {
    if !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"@%+=:,./-_".contains(&byte)) {
        return text.to_owned();
    }
    format!("'{}'", text.replace('\'', "'\"'\"'"))
}

/// This program's path, as the hooks call it.
pub fn exe() -> PathBuf {
    let path =
        env::current_exe().ok().and_then(|path| path.canonicalize().ok()).unwrap_or_else(|| PathBuf::from("git-zippy"));
    shell_path(&path)
}

/// The path as git's shell (sh on every platform, Git for Windows' bash on
/// Windows) takes it: on Windows without canonicalize's `\\?\` prefix and
/// with forward slashes (`C:/Users/me`), which sh and Windows both accept.
#[cfg(windows)]
pub fn shell_path(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    let plain = text
        .strip_prefix(r"\\?\UNC\")
        .map_or_else(|| text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned(), |share| format!(r"\\{share}"));
    PathBuf::from(plain.replace('\\', "/"))
}

/// The path as git's shell takes it: as it is.
#[cfg(not(windows))]
pub fn shell_path(path: &Path) -> PathBuf {
    path.to_path_buf()
}

/// The line that runs git zippy's part of the hook `name`.
pub fn hook_command(name: &str) -> String {
    // git hands pre-push the remote's name and address
    let args = if name == "pre-push" { " \"$@\"" } else { "" };
    format!("{} hook {name}{args}", script_word(&exe().to_string_lossy()))
}

/// The hook `post-commit` after the line that sets `program`. A commit is not
/// held up when the program is gone.
const POST_COMMIT: &str = r#"if command -v "$program" >/dev/null 2>&1; then
  "$program" hook post-commit
else
  echo "[zippy] git-zippy was not found at $program; the next push says what to do" >&2
fi
command -v git-lfs >/dev/null 2>&1 && git lfs post-commit "$@"
exit 0
"#;

/// The hook `pre-push` after the line that sets `program`. Without the program
/// the push ends: the parts of its documents would stay behind.
const PRE_PUSH: &str = r#"if ! command -v "$program" >/dev/null 2>&1; then
  cat >&2 <<END
[zippy] not pushing: this repository stores documents with git-zippy, which was not found at
[zippy]     $program
[zippy]   To keep using it, install it again and run in this repository: git zippy install
[zippy]   If you no longer use it, delete $0 and the hook post-commit beside it;
[zippy]   where Git LFS is used, run after that: git lfs update
[zippy]   Do not push commits that change documents without it: nobody could check them out.
END
  exit 1
fi
refs="$(mktemp)" || exit 1
trap 'rm -f "$refs"' EXIT
cat > "$refs"
"$program" hook pre-push "$@" < "$refs" || exit 1
if command -v git-lfs >/dev/null 2>&1; then
  git lfs pre-push "$@" < "$refs" || exit 1
fi
exit 0
"#;

/// The whole hook script `name`: git zippy's part, then git-lfs's own hook if it is there.
pub fn hook_text(name: &str) -> String {
    let program = script_word(&exe().to_string_lossy());
    let rest = if name == "post-commit" { POST_COMMIT } else { PRE_PUSH };
    format!("#!/bin/sh\n{MARKER} ({name}): git zippy, then git-lfs\nprogram={program}\n{rest}")
}

/// Whose hook a file is.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum HookKind {
    /// There is none.
    Missing,
    /// git zippy's.
    Zippy,
    /// git-lfs's own, with nothing added to it.
    Lfs,
    /// Somebody else's.
    Foreign,
}

impl fmt::Display for HookKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            HookKind::Missing => "missing",
            HookKind::Zippy => "zippy",
            HookKind::Lfs => "lfs",
            HookKind::Foreign => "foreign",
        })
    }
}

/// Whose hook the file at `path` is.
pub fn classify_hook(path: &Path) -> HookKind {
    if !path.exists() {
        return HookKind::Missing;
    }
    let Ok(bytes) = fs::read(path) else { return HookKind::Foreign };
    let body = String::from_utf8_lossy(&bytes);
    if body.contains(MARKER) {
        return HookKind::Zippy;
    }
    let lines: Vec<&str> = body.lines().filter(|line| !line.trim().is_empty() && !line.starts_with('#')).collect();
    if !lines.is_empty() && lines.iter().all(|line| line.contains("git-lfs") || line.contains("git lfs")) {
        return HookKind::Lfs;
    }
    HookKind::Foreign
}

/// What set-up or removal did with one thing.
pub enum Outcome {
    /// A hook was written where there was none.
    Installed,
    /// Our own hook was written again.
    Updated,
    /// git-lfs's hook was replaced by ours, which runs it.
    ReplacedLfs,
    /// Somebody else's hook was replaced, because the user said so.
    Overwritten,
    /// A hook that earlier versions needed was removed.
    Retired,
    /// Somebody else's hook stays; it has to call ours.
    LeftAlone {
        /// the hook's file
        path: PathBuf,
        /// the line to add to it
        command: String,
    },
    /// A hook could not be written.
    NotWritten {
        /// the hook's file
        path: PathBuf,
        /// what the system said
        why: io::Error,
    },
    /// The user keeps the hooks elsewhere (`core.hooksPath`).
    KeptElsewhere,
    /// So many remotes were missing the parts at a fetch.
    RefspecsAdded(usize),
    /// Anything else, in words.
    Other(String),
}

impl Outcome {
    /// Whether it is as expected: the first filter run does not mention it.
    fn is_routine(&self) -> bool {
        matches!(self, Outcome::Installed | Outcome::Updated | Outcome::ReplacedLfs | Outcome::RefspecsAdded(0))
    }
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Outcome::Installed => f.write_str("installed"),
            Outcome::Updated => f.write_str("updated"),
            Outcome::ReplacedLfs => f.write_str("replaced git-lfs's (ours runs it)"),
            Outcome::Overwritten => f.write_str("overwritten (--force)"),
            Outcome::Retired => f.write_str("removed (no longer used)"),
            Outcome::LeftAlone { path, command } => {
                write!(f, "left alone: {} is not git-zippy's; add this line to it: {command}", path.display())
            }
            Outcome::NotWritten { path, why } => write!(f, "NOT installed: cannot write {}: {why}", path.display()),
            Outcome::KeptElsewhere => {
                f.write_str("skipped: core.hooksPath is set; add the git zippy hooks there by hand")
            }
            Outcome::RefspecsAdded(count) => write!(f, "{count} added"),
            Outcome::Other(text) => f.write_str(text),
        }
    }
}

/// One line of the report on set-up or removal.
pub struct Step {
    /// a hook's name, or what else it is about
    pub what: String,
    /// what was done
    pub outcome: Outcome,
}

impl Step {
    /// The step that did `outcome` with `what`.
    fn new(what: &str, outcome: Outcome) -> Step {
        Step { what: what.to_owned(), outcome }
    }
}

/// The folder to install hooks in; None when the user keeps hooks elsewhere (`core.hooksPath`).
pub fn hooks_dir(repo_dir: &Path) -> Option<PathBuf> {
    if !git::run(&["config", "--get", "core.hooksPath"], Some(repo_dir)).1.trim().is_empty() {
        return None;
    }
    let path = active_hooks_dir(repo_dir)?;
    Some(fs::canonicalize(&path).unwrap_or(path))
}

/// Install or update the hooks; `force` also replaces a hook of someone else.
pub fn install_hooks(repo_dir: &Path, force: bool) -> Vec<Step> {
    let Some(folder) = hooks_dir(repo_dir) else {
        return HOOK_NAMES.iter().map(|name| Step::new(name, Outcome::KeptElsewhere)).collect();
    };
    util::best_effort(fs::create_dir_all(&folder));
    let mut steps = Vec::new();
    for name in RETIRED_HOOKS {
        if classify_hook(&folder.join(name)) == HookKind::Zippy {
            util::best_effort(fs::remove_file(folder.join(name)));
            steps.push(Step::new(name, Outcome::Retired));
        }
    }
    for name in HOOK_NAMES {
        let path = folder.join(name);
        let kind = classify_hook(&path);
        let outcome = if kind == HookKind::Foreign && !force {
            Outcome::LeftAlone { path, command: hook_command(name) }
        } else if let Err(why) = write_hook(&path, name) {
            Outcome::NotWritten { path, why }
        } else {
            match kind {
                HookKind::Missing => Outcome::Installed,
                HookKind::Zippy => Outcome::Updated,
                HookKind::Lfs => {
                    git::run(&["config", "zippy.replacedLfsHooks", "true"], Some(repo_dir));
                    Outcome::ReplacedLfs
                }
                HookKind::Foreign => Outcome::Overwritten,
            }
        };
        steps.push(Step::new(name, outcome));
    }
    steps
}

/// Write the hook `name` to `path`, as a file that can be run.
fn write_hook(path: &Path, name: &str) -> io::Result<()> {
    fs::write(path, hook_text(name))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        util::best_effort(fs::set_permissions(path, fs::Permissions::from_mode(0o755)));
    }
    Ok(())
}

/// What makes `git fetch` also fetch the parts of `remote`'s documents.
fn refspec(remote: &str) -> String {
    format!("+{}:refs/zippy-remotes/{remote}/parts", container::REF)
}

/// Make a fetch from any remote bring the parts too. Returns how many remotes were missing it.
pub fn add_refspecs(repo_dir: &Path) -> usize {
    let mut added = 0;
    for remote in git::run(&["remote"], Some(repo_dir)).1.split_whitespace() {
        let spec = refspec(remote);
        let have = git::run(&["config", "--get-all", &format!("remote.{remote}.fetch")], Some(repo_dir)).1;
        if !have.split('\n').any(|line| line == spec) {
            git::run(&["config", "--add", &format!("remote.{remote}.fetch"), &spec], Some(repo_dir));
            added += 1;
        }
        // git logs the moves of this ref only once its log file exists
        // (container::fold_tracking reads it)
        if let Some(log) = git_path(repo_dir, &format!("logs/refs/zippy-remotes/{remote}/parts"))
            && !log.exists()
            && !remote.contains("..")
        {
            util::best_effort(
                fs::create_dir_all(log.parent().unwrap_or(repo_dir))
                    .and_then(|()| OpenOptions::new().create(true).append(true).open(&log)),
            );
        }
    }
    added
}

/// refs/zippy/staged and refs/zippy/local hold versions that were never
/// pushed, staged ones included. A fetch from this clone must not be served
/// them (git serves every ref it is not told to hide).
const HIDDEN: [&str; 2] = [container::STAGED, container::LOCAL];

/// Tell git not to serve `HIDDEN`; false when the config could not be written.
fn hide_private_refs(repo_dir: &Path) -> bool {
    let hidden = || git::run(&["config", "--local", "--get-all", "transfer.hideRefs"], Some(repo_dir)).1;
    // another git command can hold the config file for a moment
    for _ in 0..5 {
        let have = hidden();
        let missing: Vec<&str> =
            HIDDEN.into_iter().filter(|refname| !have.lines().any(|line| line == *refname)).collect();
        if missing.is_empty() {
            return true;
        }
        for refname in missing {
            git::run(&["config", "--local", "--add", "transfer.hideRefs", refname], Some(repo_dir));
        }
        thread::sleep(Duration::from_millis(40));
    }
    let have = hidden();
    HIDDEN.into_iter().all(|refname| have.lines().any(|line| line == refname))
}

/// Set the repository up (hooks, fetch, config).
pub fn setup_repo(repo_dir: &Path, force: bool) -> Vec<Step> {
    let mut report = install_hooks(repo_dir, force);
    report.push(Step::new("refspecs", Outcome::RefspecsAdded(add_refspecs(repo_dir))));
    let hidden = hide_private_refs(repo_dir);
    ignore_logs(repo_dir);
    // not marked as set up while the refs of unpushed versions are served:
    // the next git zippy run tries again
    if hidden {
        git::run(&["config", "zippy.setup", SETUP_VERSION], Some(repo_dir));
    } else {
        report.push(Step::new("transfer.hideRefs", Outcome::Other("NOT set; will be tried again".into())));
    }
    git::run(&["config", "zippy.exe", &exe().to_string_lossy()], Some(repo_dir));
    record_hooks_state(repo_dir);
    report
}

/// The filters' logs are written into the working tree; `git add -A` must
/// not pick them up. A line in this clone's own exclude file, nothing the
/// repository shares.
fn ignore_logs(repo_dir: &Path) {
    const LINE: &str = "zippy_*.log";
    let Some(path) = git_path(repo_dir, "info/exclude") else { return };
    // only a regular file (or none yet), and never through a link
    if fs::symlink_metadata(&path).is_ok_and(|meta| !meta.is_file() || meta.len() > (1 << 20)) {
        return;
    }
    let have = fs::read_to_string(&path).unwrap_or_default();
    if have.lines().any(|line| line.trim() == LINE) {
        return;
    }
    if let Some(dir) = path.parent() {
        util::best_effort(fs::create_dir_all(dir));
    }
    let sep = if have.is_empty() || have.ends_with('\n') { "" } else { "\n" };
    util::best_effort(fs::write(&path, format!("{have}{sep}{LINE}\n")));
}

/// The path git gives `name`, a file or folder of the git dir.
fn git_path(repo_dir: &Path, name: &str) -> Option<PathBuf> {
    let said = git::run(&["rev-parse", "--git-path", name], Some(repo_dir)).1;
    let path = said.trim();
    if path.is_empty() { None } else { Some(repo_dir.join(path)) }
}

/// Where git looks for this repository's hooks (core.hooksPath or .git/hooks).
fn active_hooks_dir(repo_dir: &Path) -> Option<PathBuf> {
    git_path(repo_dir, "hooks")
}

/// The hooks that do not run git zippy, whoever wrote them: ours carry the
/// marker; another tool's (husky, pre-commit, a hand-written one) counts
/// once it calls `git zippy hook <name>` / `git-zippy hook <name>`.
pub fn inactive_hooks(repo_dir: &Path) -> Vec<&'static str> {
    let hooks = active_hooks_dir(repo_dir);
    HOOK_NAMES
        .iter()
        .copied()
        .filter(|name| {
            let body = hooks
                .as_ref()
                .and_then(|dir| fs::read(dir.join(name)).ok())
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                .unwrap_or_default();
            !(body.contains("zippy") && body.contains(&format!("hook {name}")))
        })
        .collect()
}

/// Look at the hooks again and keep the answer in the config. Returns the missing ones.
fn record_hooks_state(repo_dir: &Path) -> Vec<&'static str> {
    let missing = inactive_hooks(repo_dir);
    let value = if missing.is_empty() { "ok".to_owned() } else { format!("missing:{}", missing.join(",")) };
    git::run(&["config", "zippy.hooks", &value], Some(repo_dir));
    missing
}

/// Called when clean stored new documents: without the hooks nothing
/// publishes their parts, so say it every time, with the way out.
pub fn warn_if_hooks_inactive(repo_dir: &Path) {
    if git::run(&["config", "--get", "zippy.hooks"], Some(repo_dir)).1.trim() == "ok" {
        return;
    }
    // looked at again each time: the hooks may have been added since
    let missing = record_hooks_state(repo_dir);
    if missing.is_empty() {
        return;
    }
    let lines: Vec<String> = missing.iter().map(|n| format!("\n[zippy]     {n}: {}", hook_command(n))).collect();
    eprintln!(
        "[zippy] warning: git zippy's hooks do not run in this repository ({}), so 'git push' will not publish\n\
         [zippy]   the parts of the documents you add, and nobody else could check them out.\n\
         [zippy]   Add these lines to the hooks git runs here (pre-push before anything that reads its input):{}\n\
         [zippy]   Until then, after every push run: git zippy sync <remote>",
        if git::run(&["config", "--get", "core.hooksPath"], Some(repo_dir)).1.trim().is_empty() {
            "another tool's hooks are in place"
        } else {
            "core.hooksPath is set"
        },
        lines.concat()
    );
}

/// Called by clean and smudge: set the repository up once. Never fails.
pub fn ensure_repo(repo_dir: &Path) {
    // The hooks name this binary by its path. After an upgrade into another
    // folder they would call a binary that is gone: post-commit would do
    // nothing and pre-push would refuse every push. So the path is part of
    // "set up": the first filter run of the new binary rewrites the hooks.
    let have = git::run(&["config", "--get-regexp", r"^zippy\.(setup|exe)$"], Some(repo_dir)).1;
    let value = |key: &str| have.lines().find_map(|line| line.strip_prefix(key).map(|value| value.trim().to_owned()));
    if value("zippy.setup ").as_deref() == Some(SETUP_VERSION)
        && value("zippy.exe ").is_some_and(|path| path == exe().to_string_lossy())
    {
        return;
    }
    let report = setup_repo(repo_dir, false);
    let notes: Vec<String> = report
        .iter()
        .filter(|step| !step.outcome.is_routine())
        .map(|step| format!("\n[zippy]   {}: {}", step.what, step.outcome))
        .collect();
    eprintln!("[zippy] set up this repository (hooks, container fetch){}", notes.concat());
}

/// Undo `setup_repo`; the documents' parts stay.
pub fn remove_repo(repo_dir: &Path) -> Vec<Step> {
    let mut steps = Vec::new();
    let hooks = hooks_dir(repo_dir);
    let mut removed_ours = false;
    for name in HOOK_NAMES.into_iter().chain(RETIRED_HOOKS) {
        let there = hooks.as_ref().map(|folder| folder.join(name)).filter(|path| path.exists());
        let what = match there {
            Some(path) if classify_hook(&path) == HookKind::Zippy => {
                util::best_effort(fs::remove_file(path));
                removed_ours = true;
                "removed"
            }
            Some(_) => "not ours, left alone",
            None if RETIRED_HOOKS.contains(&name) => continue,
            None => "none",
        };
        steps.push(Step::new(name, Outcome::Other(what.to_owned())));
    }
    for remote in git::run(&["remote"], Some(repo_dir)).1.split_whitespace() {
        git::run(
            &["config", "--fixed-value", "--unset-all", &format!("remote.{remote}.fetch"), &refspec(remote)],
            Some(repo_dir),
        );
    }
    git::run(&["config", "--unset", "zippy.setup"], Some(repo_dir));
    git::run(&["config", "--unset", "zippy.exe"], Some(repo_dir));
    git::run(&["config", "--unset", "zippy.hooks"], Some(repo_dir));
    steps.push(Step::new("refspecs", Outcome::Other("removed".into())));
    // transfer.hideRefs stays: the refs below stay too, and stay private
    let held: Vec<&str> = HIDDEN
        .into_iter()
        .filter(|refname| git::run(&["rev-parse", "--verify", "--quiet", refname], Some(repo_dir)).0)
        .collect();
    if removed_ours && !held.is_empty() {
        steps.push(Step::new(
            "unpushed",
            Outcome::Other(format!(
                "{} still hold(s) document versions that were never pushed; nothing stops 'git push --mirror' \
                 from publishing them now. To drop them: git update-ref -d <ref>",
                held.join(" and ")
            )),
        ));
    }
    let lfs_in_use = uses_lfs(repo_dir);
    git::run(&["config", "--unset", "zippy.replacedLfsHooks"], Some(repo_dir));
    // Our hooks ran git-lfs's (and may have replaced them at install): a
    // repository that uses LFS must not be left without its pre-push hook,
    // or pushes stop uploading LFS objects.
    if removed_ours && lfs_in_use {
        let restored = git::run(&["lfs", "update"], Some(repo_dir)).0;
        steps.push(Step::new(
            "git-lfs",
            Outcome::Other(if restored {
                "its hooks restored (git lfs update)".into()
            } else {
                "this repository uses LFS and its hooks could NOT be restored; run: git lfs update".into()
            }),
        ));
    }
    steps
}

/// Whether git-lfs itself is in use here (its hooks must exist once ours
/// are gone): install replaced git-lfs's hooks, or .gitattributes has LFS
/// files. Parts that zippy alone put in LFS (zippy-lfs) do not count:
/// without zippy nothing pushes those.
fn uses_lfs(repo_dir: &Path) -> bool {
    if git::run(&["config", "--get", "zippy.replacedLfsHooks"], Some(repo_dir)).1.trim() == "true" {
        return true;
    }
    // as track does: not through a link a commit put there, and not a
    // device or pipe; a real .gitattributes is far below the limit
    let path = repo_dir.join(".gitattributes");
    if !fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file() && meta.len() <= 16 << 20) {
        return false;
    }
    fs::read(&path)
        .is_ok_and(|bytes| String::from_utf8_lossy(&bytes).split_whitespace().any(|word| word == "filter=lfs"))
}

#[cfg(test)]
mod tests;
