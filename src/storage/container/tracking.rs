//! What each remote's container held when it was last fetched or pushed, and
//! `refs/zippy/parts`, which keeps all of it.

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::path::PathBuf;

use git2::{Commit, ObjectType, Oid, Repository};

use crate::storage::container::REF;
use crate::storage::container::refs::{Next, Tip, move_ref, ref_names, zippy_dir};
use crate::storage::container::trees::{commit_at, contains, exists, is_tree, merged, tree_of, with_trees};
use crate::util::{self, Error, Result};

/// The ref that keeps the container last fetched from or pushed to `remote`, a
/// name or a URL. What cannot be part of a ref name is replaced by its hash.
pub fn tracking_ref(remote: &str) -> String {
    let named = format!("refs/zippy-remotes/{remote}/parts");
    // `git push ..` has a path for a remote: letters a ref may have, in no order one may
    let simple = remote.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte));
    if simple && git2::Reference::is_valid_name(&named) {
        return named;
    }
    let hash =
        Oid::hash_object(ObjectType::Blob, remote.as_bytes()).map_or_else(|_err| String::new(), |id| id.to_string());
    format!("refs/zippy-remotes/url-{hash:.12}/parts")
}

/// Remote containers fetched into refs/zippy-remotes/*/parts, origin first.
pub fn tracking_commits(repo: &Repository) -> Result<Vec<Commit<'_>>> {
    let origin = tracking_ref("origin");
    let mut refs: Vec<String> = ref_names(repo)?
        .into_iter()
        .filter(|refname| refname.starts_with("refs/zippy-remotes/") && refname.ends_with("/parts"))
        .collect();
    refs.sort_by(|left, right| ((*left != origin), left).cmp(&((*right != origin), right)));
    Ok(refs.iter().filter_map(|refname| commit_at(repo, refname)).collect())
}

/// Add parts trees to refs/zippy/parts, this clone's own hold on every
/// parts tree it has published or seen in a remote's container; how many
/// were new. The ref is never pushed: each remote gets a container built
/// for it (`publish`).
pub fn hold(repo: &Repository, oids: &[Oid]) -> Result<usize> {
    for &oid in oids {
        if !exists(repo, oid) {
            return Err(Error::new(format!("parts tree {oid} is not in this repository")));
        }
        if !is_tree(repo, oid) {
            return Err(Error::new(format!("{oid} is not a parts tree")));
        }
    }
    move_ref(repo, REF, HELD_MESSAGE, |current| {
        let base = tree_of(current)?;
        let new =
            oids.iter().collect::<BTreeSet<_>>().into_iter().filter(|&&oid| !contains(base.as_ref(), oid)).count();
        Ok((with_trees(repo, base.as_ref(), oids)?.map_or(Next::Same, Next::OnTop), new))
    })
}

/// The message of the commits of a container.
pub const HELD_MESSAGE: &str = "zippy parts";

/// The containers fetched from remotes, by tracking ref, in the order of their names.
pub fn tracking_tips(repo: &Repository) -> Result<Vec<Tip>> {
    let mut refs: Vec<String> = repo
        .references_glob("refs/zippy-remotes/*/parts")?
        .filter_map(|result| {
            let reference = result.ok()?;
            reference.name().map(str::to_owned)
        })
        .collect();
    refs.sort();
    Ok(refs
        .into_iter()
        .filter_map(|refname| commit_at(repo, &refname).map(|commit| Tip { commit: commit.id(), refname }))
        .collect())
}

/// Past values of one tracking ref folded at a time (the newest ones; a
/// line is written per fetch that moved the container).
const MAX_PAST_TIPS: usize = 4096;

/// An empty ref log for a tracking ref, when it has none.
#[expect(clippy::expect_used, reason = "The path was just joined from several parts, so it has a parent")]
pub fn keep_log(repo: &Repository, name: &str) {
    let log = repo.commondir().join("logs").join(name);
    if !log.exists() {
        util::best_effort(
            fs::create_dir_all(log.parent().expect("a log is in a folder"))
                .and_then(|()| OpenOptions::new().create(true).append(true).open(&log)),
        );
    }
}

/// The log of a tracking ref, as it was when it was read.
struct RefLog {
    /// the file
    path: PathBuf,
    /// its content
    text: String,
}

impl RefLog {
    /// The log of `refname`, when it has one with something in it.
    fn read(repo: &Repository, refname: &str) -> Option<RefLog> {
        let path = repo.commondir().join("logs").join(refname);
        path.metadata().ok().filter(|meta| meta.len() > 0)?;
        let text = fs::read_to_string(&path).unwrap_or_default();
        Some(RefLog { path, text })
    }

    /// What the ref pointed at before, the newest first.
    fn past(&self) -> impl Iterator<Item = Oid> {
        let old = |line: &str| Oid::from_str(line.split(' ').nth(1)?).ok().filter(|oid| !oid.is_zero());
        self.text.lines().rev().take(MAX_PAST_TIPS).filter_map(old)
    }

    /// Empties the file, unless a fetch added a line meanwhile: that is folded
    /// next time. Emptied, not removed: git logs a ref outside refs/heads and
    /// refs/remotes only while its log file exists.
    fn clear(&self) {
        if fs::read_to_string(&self.path).is_ok_and(|now| now == self.text) {
            util::best_effort(OpenOptions::new().write(true).truncate(true).open(&self.path));
        }
    }
}

/// Copy what the fetched remote containers hold into refs/zippy/parts. A
/// remote can replace its container with a smaller one, and the next fetch
/// then moves the ref that tracks it; the versions this clone was sent stay
/// held here. Runs where zippy runs anyway (hooks, sync, before its own
/// fetches) and does nothing when no tracking ref moved since the last time.
pub fn fold_tracking(repo: &Repository) -> Result<()> {
    let tips = tracking_tips(repo)?;
    if tips.is_empty() {
        return Ok(());
    }
    // A plain 'git fetch' moves a tracking ref without zippy running, and
    // two of them in a row would leave the container in between unheld. Set
    // up keeps a ref log for these refs (`setup::add_refspecs`): every
    // container the ref has named since the last fold is folded.
    let logs: Vec<RefLog> = tips.iter().filter_map(|tip| RefLog::read(repo, &tip.refname)).collect();
    // armed again for a tracking ref that has no log (a new remote, a ref
    // deleted and fetched again)
    for tip in &tips {
        keep_log(repo, &tip.refname);
    }
    let state = tips.iter().map(|tip| format!("{} {}\n", tip.refname, tip.commit)).collect::<Vec<_>>().concat();
    let file = zippy_dir(repo).join("folded");
    if logs.is_empty() && fs::read_to_string(&file).is_ok_and(|text| text == state) {
        return Ok(());
    }
    let mut containers: Vec<Oid> = tips.iter().map(|tip| tip.commit).collect();
    for past in logs.iter().flat_map(RefLog::past) {
        if !containers.contains(&past) {
            containers.push(past);
        }
    }
    move_ref(repo, REF, HELD_MESSAGE, |current| {
        let mut all = tree_of(current)?;
        let mut next = Next::Same;
        for id in &containers {
            // a past value may be a tag of a container
            let commit = repo.find_object(*id, None).and_then(|object| object.peel_to_commit());
            let Ok(theirs) = commit.and_then(|container| container.tree()) else { continue };
            if let Some(tree) = merged(repo, all.as_ref(), &theirs)? {
                all = Some(repo.find_tree(tree)?);
                next = Next::OnTop(tree);
            }
        }
        Ok((next, ()))
    })?;
    util::best_effort(fs::create_dir_all(zippy_dir(repo)).and_then(|()| fs::write(&file, &state)));
    logs.iter().for_each(RefLog::clear);
    Ok(())
}
