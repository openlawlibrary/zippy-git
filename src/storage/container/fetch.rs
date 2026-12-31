//! Fetching the containers when a checkout needs a parts tree that is not here.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{self, AtomicBool};
use std::time::Duration;
use std::{env, fs};

use git2::Repository;

use crate::git;
use crate::storage::container::refs::zippy_dir;
use crate::storage::container::tracking::{fold_tracking, tracking_ref};
use crate::storage::container::trees::exists;
use crate::storage::container::{REF, log};
use crate::util;

/// The remotes this process has fetched the container of.
static FETCHED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Set by the single-file smudge filter, which is one process per document:
/// "once per process" limits nothing there, so a fetch that did not bring
/// the tree is remembered in a file for a few seconds, and a checkout of
/// many documents with missing parts fetches every few seconds, not once
/// per document. 'git zippy checkout' always fetches (`ZIPPY_FETCH_NOW`).
pub static ONE_DOCUMENT: AtomicBool = AtomicBool::new(false);

/// Set by 'git zippy checkout': fetch even right after a fetch that did not help.
pub const FETCH_NOW_ENV: &str = "ZIPPY_FETCH_NOW";

/// How long such a fetch is remembered.
const FETCH_PAUSE: Duration = Duration::from_secs(5);

/// The file whose time says when a fetch last failed to bring a tree.
fn fetch_note(repo: &Repository) -> PathBuf {
    zippy_dir(repo).join("fetched")
}

/// Whether another process has just fetched in vain, so that this one need not.
fn fetched_just_now(repo: &Repository) -> bool {
    ONE_DOCUMENT.load(atomic::Ordering::Relaxed)
        && env::var_os(FETCH_NOW_ENV).is_none()
        && fs::symlink_metadata(fetch_note(repo))
            .and_then(|meta| meta.modified())
            .is_ok_and(|time| time.elapsed().is_ok_and(|duration| duration < FETCH_PAUSE))
}

/// Fetch the remote containers when a parts tree is missing; true if it is
/// there afterwards.
pub fn fetch_for_tree(repo: &Repository, oid: &str) -> bool {
    if fetched_just_now(repo) {
        return false;
    }
    let found = fetch_for_tree_now(repo, oid);
    if !found && ONE_DOCUMENT.load(atomic::Ordering::Relaxed) {
        util::best_effort(fs::create_dir_all(zippy_dir(repo)).and_then(|()| fs::write(fetch_note(repo), b"")));
    }
    found
}

/// Fetch from one remote after the other until the parts tree `oid` is here.
fn fetch_for_tree_now(repo: &Repository, oid: &str) -> bool {
    let mut remotes = Vec::new();
    let names = repo.remotes();
    for name in names.iter().flat_map(|list| list.iter()).flatten() {
        if let Ok(remote) = repo.find_remote(name)
            && let Ok(specs) = remote.fetch_refspecs()
            && specs.iter().flatten().any(|spec| spec.contains(REF))
        {
            remotes.push(name.to_owned());
        }
    }
    if remotes.is_empty() {
        remotes.push("origin".into());
    }
    let git_dir = repo.path().to_path_buf();
    for name in remotes {
        // Once per remote and process: a second fetch cannot bring a tree the
        // first one did not (a checkout of 20k documents whose trees were
        // never pushed ran 20k fetches).
        if !util::lock(&FETCHED).insert(name.clone()) {
            continue;
        }
        let spec = format!("+{REF}:{}", tracking_ref(&name));
        // the fetch may replace the tracking ref: keep what it holds now
        util::best_effort(fold_tracking(repo));
        match git::run_in_english(&["fetch", "--quiet", "--no-tags", &name, &spec], &[]) {
            Ok(output) if !output.status.success() => {
                let message = git::text(&output.stderr);
                log(&format!(
                    "fetching {REF} from {name} failed: {}",
                    message.trim().chars().take(200).collect::<String>()
                ));
            }
            Err(err) => log(&format!("fetching {REF} from {name} failed: {err}")),
            _ => {}
        }
        if let Ok(fresh) = Repository::open(&git_dir)
            && exists(&fresh, oid)
        {
            log(&format!("parts tree {oid:.12} fetched with the {name} container"));
            return true;
        }
    }
    false
}
