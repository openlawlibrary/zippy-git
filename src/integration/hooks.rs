//! The git hooks: their scripts, whose a hook is, and whether they run.

use std::fs;
use std::path::{Path, PathBuf};
use std::{env, fmt, io};

use crate::integration::steps::{Outcome, Step};
use crate::{git, util};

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

/// Where git looks for this repository's hooks (core.hooksPath or .git/hooks).
fn active_hooks_dir(repo_dir: &Path) -> Option<PathBuf> {
    git::path_in_git_dir(repo_dir, "hooks")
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
pub fn record_hooks_state(repo_dir: &Path) -> Vec<&'static str> {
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

#[cfg(test)]
mod tests;
