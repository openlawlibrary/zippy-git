//! Per-repository setup on the first filter run (hooks,
//! container fetch refspec), and its removal.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::container;

/// 5: hooks call the Rust binary (2 = the Python launcher; 3 and 4 were
/// development builds). A repository set up by another version is set up
/// again on its next filter run, hooks included.
pub const SETUP_VERSION: &str = "6";
pub const MARKER: &str = "# git-zippy hook";
pub const HOOK_NAMES: [&str; 2] = ["post-commit", "pre-push"];
pub const RETIRED_HOOKS: [&str; 2] = ["post-rewrite", "pre-auto-gc"];

pub fn git_in(dir: &Path, args: &[&str]) -> (bool, String) {
    match Command::new("git").args(args).current_dir(dir).output() {
        Ok(o) => (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned()),
        Err(_) => (false, String::new()),
    }
}

/// shlex.quote
pub fn sh_quote(s: &str) -> String {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"@%+=:,./-_".contains(&b)) {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

pub fn exe() -> PathBuf {
    let p =
        std::env::current_exe().ok().and_then(|p| p.canonicalize().ok()).unwrap_or_else(|| PathBuf::from("git-zippy"));
    shell_path(p)
}

/// The path as git's shell (sh on every platform, Git for Windows' bash on
/// Windows) takes it: on Windows without canonicalize's `\\?\` prefix and
/// with forward slashes (C:/Users/...), which sh and Windows both accept.
#[cfg(windows)]
pub fn shell_path(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    let s = s
        .strip_prefix(r"\\?\UNC\")
        .map(|r| format!(r"\\{r}"))
        .unwrap_or_else(|| s.strip_prefix(r"\\?\").unwrap_or(&s).to_string());
    PathBuf::from(s.replace('\\', "/"))
}

#[cfg(not(windows))]
pub fn shell_path(p: PathBuf) -> PathBuf {
    p
}

pub fn hook_command(name: &str) -> String {
    format!("{} hook {name}", sh_quote(&exe().to_string_lossy())) + if name == "pre-push" { " \"$@\"" } else { "" }
}

pub fn hook_text(name: &str) -> String {
    let run = hook_command(name).replace(" \"$@\"", "");
    if name == "post-commit" {
        return format!(
            "#!/bin/sh\n{MARKER} (post-commit): git zippy, then git-lfs\n{run}\ncommand -v git-lfs >/dev/null 2>&1 && git lfs post-commit \"$@\"\nexit 0\n"
        );
    }
    format!(
        "#!/bin/sh\n{MARKER} (pre-push): git zippy, then git-lfs\nrefs=\"$(mktemp)\" || exit 1\ntrap 'rm -f \"$refs\"' EXIT\ncat > \"$refs\"\n{run} \"$@\" < \"$refs\" || exit 1\nif command -v git-lfs >/dev/null 2>&1; then\n  git lfs pre-push \"$@\" < \"$refs\" || exit 1\nfi\nexit 0\n"
    )
}

/// 'missing', 'zippy', 'lfs' or 'foreign'.
pub fn classify_hook(path: &Path) -> &'static str {
    if !path.exists() {
        return "missing";
    }
    let Ok(bytes) = std::fs::read(path) else { return "foreign" };
    let body = String::from_utf8_lossy(&bytes);
    if body.contains(MARKER) {
        return "zippy";
    }
    let lines: Vec<&str> = body.lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#')).collect();
    if !lines.is_empty() && lines.iter().all(|l| l.contains("git-lfs") || l.contains("git lfs")) {
        return "lfs";
    }
    "foreign"
}

pub fn hooks_dir(repo_dir: &Path) -> Option<PathBuf> {
    if !git_in(repo_dir, &["config", "--get", "core.hooksPath"]).1.trim().is_empty() {
        return None;
    }
    let out = git_in(repo_dir, &["rev-parse", "--git-path", "hooks"]).1;
    let out = out.trim();
    if out.is_empty() {
        return None;
    }
    let p = repo_dir.join(out);
    Some(std::fs::canonicalize(&p).unwrap_or(p))
}

pub fn install_hooks(repo_dir: &Path, force: bool) -> Vec<(String, String)> {
    let mut result = Vec::new();
    let Some(hdir) = hooks_dir(repo_dir) else {
        return HOOK_NAMES
            .iter()
            .map(|n| {
                (n.to_string(), "skipped: core.hooksPath is set; add the git zippy hooks there by hand".to_string())
            })
            .collect();
    };
    let _ = std::fs::create_dir_all(&hdir);
    for name in RETIRED_HOOKS {
        if classify_hook(&hdir.join(name)) == "zippy" {
            let _ = std::fs::remove_file(hdir.join(name));
            result.push((name.to_string(), "removed (no longer used)".to_string()));
        }
    }
    for name in HOOK_NAMES {
        let path = hdir.join(name);
        let kind = classify_hook(&path);
        if kind == "foreign" && !force {
            result.push((
                name.to_string(),
                format!(
                    "left alone: {} is not git-zippy's; add this line to it: {}",
                    path.display(),
                    hook_command(name)
                ),
            ));
            continue;
        }
        if let Err(e) = std::fs::write(&path, hook_text(name)) {
            result.push((name.to_string(), format!("NOT installed: cannot write {}: {e}", path.display())));
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755));
        }
        if kind == "lfs" {
            git_in(repo_dir, &["config", "zippy.replacedLfsHooks", "true"]);
        }
        let what = match kind {
            "missing" => "installed",
            "zippy" => "updated",
            "lfs" => "replaced git-lfs's (ours runs it)",
            _ => "overwritten (--force)",
        };
        result.push((name.to_string(), what.to_string()));
    }
    result
}

fn refspec(remote: &str) -> String {
    format!("+{}:refs/zippy-remotes/{remote}/parts", container::REF)
}

pub fn add_refspecs(repo_dir: &Path) -> usize {
    let mut added = 0;
    for remote in git_in(repo_dir, &["remote"]).1.split_whitespace() {
        let spec = refspec(remote);
        let have = git_in(repo_dir, &["config", "--get-all", &format!("remote.{remote}.fetch")]).1;
        if !have.split('\n').any(|l| l == spec) {
            git_in(repo_dir, &["config", "--add", &format!("remote.{remote}.fetch"), &spec]);
            added += 1;
        }
        // git logs the moves of this ref only once its log file exists
        // (container::fold_tracking reads it)
        let (ok, log) =
            git_in(repo_dir, &["rev-parse", "--git-path", &format!("logs/refs/zippy-remotes/{remote}/parts")]);
        let log = repo_dir.join(log.trim());
        if ok && !log.exists() && !remote.contains("..") {
            let _ = std::fs::create_dir_all(log.parent().unwrap_or(repo_dir))
                .and_then(|_| std::fs::OpenOptions::new().create(true).append(true).open(&log));
        }
    }
    added
}

/// refs/zippy/staged and refs/zippy/local hold versions that were never
/// pushed, staged ones included. A fetch from this clone must not be served
/// them (git serves every ref it is not told to hide).
const HIDDEN: [&str; 2] = [container::STAGED, container::LOCAL];

fn hide_private_refs(repo_dir: &Path) -> bool {
    let hidden = || git_in(repo_dir, &["config", "--local", "--get-all", "transfer.hideRefs"]).1;
    // another git command can hold the config file for a moment
    for _ in 0..5 {
        let have = hidden();
        let missing: Vec<&str> = HIDDEN.into_iter().filter(|r| !have.lines().any(|l| l == *r)).collect();
        if missing.is_empty() {
            return true;
        }
        for r in missing {
            git_in(repo_dir, &["config", "--local", "--add", "transfer.hideRefs", r]);
        }
        std::thread::sleep(std::time::Duration::from_millis(40));
    }
    let have = hidden();
    HIDDEN.into_iter().all(|r| have.lines().any(|l| l == r))
}

pub fn setup_repo(repo_dir: &Path, force: bool) -> Vec<(String, String)> {
    let mut report = install_hooks(repo_dir, force);
    report.push(("refspecs".into(), format!("{} added", add_refspecs(repo_dir))));
    let hidden = hide_private_refs(repo_dir);
    ignore_logs(repo_dir);
    // not marked as set up while the refs of unpushed versions are served:
    // the next git zippy run tries again
    if hidden {
        git_in(repo_dir, &["config", "zippy.setup", SETUP_VERSION]);
    } else {
        report.push(("transfer.hideRefs".into(), "NOT set; will be tried again".into()));
    }
    git_in(repo_dir, &["config", "zippy.exe", &exe().to_string_lossy()]);
    record_hooks_state(repo_dir);
    report
}

/// The filters' logs are written into the working tree; `git add -A` must
/// not pick them up. A line in this clone's own exclude file, nothing the
/// repository shares.
fn ignore_logs(repo_dir: &Path) {
    const LINE: &str = "zippy_*.log";
    let out = git_in(repo_dir, &["rev-parse", "--git-path", "info/exclude"]).1;
    let out = out.trim();
    if out.is_empty() {
        return;
    }
    let path = repo_dir.join(out);
    // only a regular file (or none yet), and never through a link
    let meta = std::fs::symlink_metadata(&path);
    if meta.as_ref().is_ok_and(|m| !m.is_file() || m.len() > (1 << 20)) {
        return;
    }
    let have = std::fs::read_to_string(&path).unwrap_or_default();
    if have.lines().any(|l| l.trim() == LINE) {
        return;
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let sep = if have.is_empty() || have.ends_with('\n') { "" } else { "\n" };
    let _ = std::fs::write(&path, format!("{have}{sep}{LINE}\n"));
}

/// Where git looks for this repository's hooks (core.hooksPath or .git/hooks).
fn active_hooks_dir(repo_dir: &Path) -> Option<PathBuf> {
    let out = git_in(repo_dir, &["rev-parse", "--git-path", "hooks"]).1;
    let out = out.trim();
    if out.is_empty() { None } else { Some(repo_dir.join(out)) }
}

/// The hooks that do not run git zippy, whoever wrote them: ours carry the
/// marker; another tool's (husky, pre-commit, a hand-written one) counts
/// once it calls `git zippy hook <name>` / `git-zippy hook <name>`.
pub fn inactive_hooks(repo_dir: &Path) -> Vec<&'static str> {
    let dir = active_hooks_dir(repo_dir);
    HOOK_NAMES
        .iter()
        .copied()
        .filter(|name| {
            let body = dir
                .as_ref()
                .and_then(|d| std::fs::read(d.join(name)).ok())
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default();
            !(body.contains("zippy") && body.contains(&format!("hook {name}")))
        })
        .collect()
}

fn record_hooks_state(repo_dir: &Path) -> Vec<&'static str> {
    let missing = inactive_hooks(repo_dir);
    let value = if missing.is_empty() { "ok".to_string() } else { format!("missing:{}", missing.join(",")) };
    git_in(repo_dir, &["config", "zippy.hooks", &value]);
    missing
}

/// Called when clean stored new documents: without the hooks nothing
/// publishes their parts, so say it every time, with the way out.
pub fn warn_if_hooks_inactive(repo_dir: &Path) {
    if git_in(repo_dir, &["config", "--get", "zippy.hooks"]).1.trim() == "ok" {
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
        if git_in(repo_dir, &["config", "--get", "core.hooksPath"]).1.trim().is_empty() {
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
    let have = git_in(repo_dir, &["config", "--get-regexp", r"^zippy\.(setup|exe)$"]).1;
    let value = |key: &str| have.lines().find_map(|l| l.strip_prefix(key).map(|v| v.trim().to_string()));
    if value("zippy.setup ").as_deref() == Some(SETUP_VERSION)
        && value("zippy.exe ").is_some_and(|p| p == exe().to_string_lossy())
    {
        return;
    }
    let report = setup_repo(repo_dir, false);
    let notes: Vec<String> = report
        .iter()
        .filter(|(_, v)| {
            !(v.starts_with("installed")
                || v.starts_with("updated")
                || v.starts_with("replaced")
                || v.starts_with("0 "))
        })
        .map(|(k, v)| format!("\n[zippy]   {k}: {v}"))
        .collect();
    eprintln!("[zippy] set up this repository (hooks, container fetch){}", notes.concat());
}

pub fn remove_repo(repo_dir: &Path) -> Vec<(String, String)> {
    let mut result = Vec::new();
    let hdir = hooks_dir(repo_dir);
    let mut removed_ours = false;
    for name in HOOK_NAMES.iter().chain(RETIRED_HOOKS.iter()) {
        let path = hdir.as_ref().map(|h| h.join(name));
        if RETIRED_HOOKS.contains(name) && path.as_ref().is_none_or(|p| !p.exists()) {
            continue;
        }
        match &path {
            Some(p) if classify_hook(p) == "zippy" => {
                let _ = std::fs::remove_file(p);
                result.push((name.to_string(), "removed".to_string()));
                removed_ours = true;
            }
            Some(p) if p.exists() => result.push((name.to_string(), "not ours, left alone".to_string())),
            _ => result.push((name.to_string(), "none".to_string())),
        }
    }
    for remote in git_in(repo_dir, &["remote"]).1.split_whitespace() {
        git_in(
            repo_dir,
            &["config", "--fixed-value", "--unset-all", &format!("remote.{remote}.fetch"), &refspec(remote)],
        );
    }
    git_in(repo_dir, &["config", "--unset", "zippy.setup"]);
    git_in(repo_dir, &["config", "--unset", "zippy.exe"]);
    git_in(repo_dir, &["config", "--unset", "zippy.hooks"]);
    result.push(("refspecs".into(), "removed".into()));
    // transfer.hideRefs stays: the refs below stay too, and stay private
    let held: Vec<&str> =
        HIDDEN.into_iter().filter(|r| git_in(repo_dir, &["rev-parse", "--verify", "--quiet", r]).0).collect();
    if removed_ours && !held.is_empty() {
        result.push((
            "unpushed".into(),
            format!(
                "{} still hold(s) document versions that were never pushed; nothing stops 'git push --mirror' \
                 from publishing them now. To drop them: git update-ref -d <ref>",
                held.join(" and ")
            ),
        ));
    }
    let lfs_in_use = uses_lfs(repo_dir);
    git_in(repo_dir, &["config", "--unset", "zippy.replacedLfsHooks"]);
    // Our hooks ran git-lfs's (and may have replaced them at install): a
    // repository that uses LFS must not be left without its pre-push hook,
    // or pushes stop uploading LFS objects.
    if removed_ours && lfs_in_use {
        let restored = Command::new("git").args(["lfs", "update"]).current_dir(repo_dir).output();
        result.push((
            "git-lfs".into(),
            match restored {
                Ok(o) if o.status.success() => "its hooks restored (git lfs update)".into(),
                _ => "this repository uses LFS and its hooks could NOT be restored; run: git lfs update".into(),
            },
        ));
    }
    result
}

/// Whether git-lfs itself is in use here (its hooks must exist once ours
/// are gone): install replaced git-lfs's hooks, or .gitattributes has LFS
/// files. Parts that zippy alone put in LFS (zippy-lfs) do not count:
/// without zippy nothing pushes those.
fn uses_lfs(repo_dir: &Path) -> bool {
    if git_in(repo_dir, &["config", "--get", "zippy.replacedLfsHooks"]).1.trim() == "true" {
        return true;
    }
    // as track does: not through a link a commit put there, and not a
    // device or pipe; a real .gitattributes is far below the limit
    let path = repo_dir.join(".gitattributes");
    if !std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file() && m.len() <= 16 << 20) {
        return false;
    }
    std::fs::read(&path)
        .map(|b| String::from_utf8_lossy(&b).split_whitespace().any(|t| t == "filter=lfs"))
        .unwrap_or(false)
}
