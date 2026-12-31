//! Per-repository setup on the first filter run (hooks,
//! container fetch refspec), and its removal.

use std::fs::{self, OpenOptions};
use std::path::Path;
use std::thread;
use std::time::Duration;

use crate::integration::hooks::{
    HOOK_NAMES, HookKind, RETIRED_HOOKS, classify_hook, exe, hooks_dir, install_hooks, record_hooks_state,
};
use crate::integration::steps::{Outcome, Step};
use crate::storage::container;
use crate::{git, util};

/// Goes up when `setup_repo` or a hook changes. A repository set up by another version is set up
/// again on its next filter run, hooks included.
pub const SETUP_VERSION: &str = "7";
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
        if let Some(log) = git::path_in_git_dir(repo_dir, &format!("logs/refs/zippy-remotes/{remote}/parts"))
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
    let Some(path) = git::path_in_git_dir(repo_dir, "info/exclude") else { return };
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
