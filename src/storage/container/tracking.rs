//! What each remote's container held when it was last fetched or pushed, and
//! `refs/zippy/parts`, which keeps all of it.

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::path::PathBuf;

use git2::{Commit, ObjectType, Oid, Repository};

use crate::storage::container::REF;
use crate::storage::container::refs::{Tips, cas, ref_names, retry, signature, zippy_dir};
use crate::storage::container::sha1::sha1_hex;
use crate::storage::container::trees::{commit_at, contains, merged, tree_of, with_trees};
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
    format!("refs/zippy-remotes/url-{:.12}/parts", sha1_hex(remote.as_bytes()))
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
pub fn hold(repo: &Repository, oids: &[String]) -> Result<usize> {
    for oid in oids {
        let id = Oid::from_str(oid).map_err(|_err| Error(format!("parts tree {oid} is not in this repository")))?;
        let obj =
            repo.find_object(id, None).map_err(|_err| Error(format!("parts tree {oid} is not in this repository")))?;
        if obj.kind() != Some(ObjectType::Tree) {
            return Err(Error(format!("{oid} is not a parts tree")));
        }
    }
    retry(REF, || {
        let current = commit_at(repo, REF);
        let base = tree_of(current.as_ref())?;
        let Some(new_tree) = with_trees(repo, base.as_ref(), oids)? else { return Ok(Some(0)) };
        let uniq: BTreeSet<&String> = oids.iter().collect();
        let n = uniq.iter().filter(|oid| !contains(base.as_ref(), oid)).count();
        if set_held(repo, current.as_ref(), new_tree)? {
            return Ok(Some(n));
        }
        Ok(None)
    })
}

/// Move refs/zippy/parts to a commit of `tree` on top of `current`.
fn set_held(repo: &Repository, current: Option<&Commit>, tree_id: Oid) -> Result<bool> {
    let sig = signature(repo)?;
    let tree = repo.find_tree(tree_id)?;
    let parents: Vec<&Commit> = current.into_iter().collect();
    let commit = repo.commit(None, &sig, &sig, "zippy parts\n", &tree, &parents)?;
    let old = current.map(|before| before.id().to_string());
    Ok(cas(repo, REF, Some(&commit.to_string()), old.as_deref()))
}

/// The containers fetched from remotes, by tracking ref, in the order of their names.
pub fn tracking_tips(repo: &Repository) -> Result<Tips> {
    let mut refs: Vec<String> = repo
        .references_glob("refs/zippy-remotes/*/parts")?
        .filter_map(|result| {
            let reference = result.ok()?;
            reference.name().map(str::to_owned)
        })
        .collect();
    refs.sort();
    Ok(refs.into_iter().filter_map(|refname| commit_at(repo, &refname).map(|commit| (refname, commit.id()))).collect())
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

/// Copy what the fetched remote containers hold into refs/zippy/parts. A
/// remote can replace its container with a smaller one, and the next fetch
/// then moves the ref that tracks it; the versions this clone was sent stay
/// held here. Runs where zippy runs anyway (hooks, sync, before its own
/// fetches) and does nothing when no tracking ref moved since the last time.
pub fn fold_tracking(repo: &Repository) -> Result<()> {
    let mut tips = tracking_tips(repo)?;
    if tips.is_empty() {
        return Ok(());
    }
    let state = tips.iter().map(|(refname, oid)| format!("{refname} {oid}\n")).collect::<Vec<_>>().concat();
    let folder = zippy_dir(repo);
    let file = folder.join("folded");
    // A plain 'git fetch' moves a tracking ref without zippy running, and
    // two of them in a row would leave the container in between unheld. Set
    // up keeps a ref log for these refs (`setup::add_refspecs`): every
    // container the ref has named since the last fold is folded.
    let logs: Vec<PathBuf> = tips
        .iter()
        .map(|(refname, _)| repo.commondir().join("logs").join(refname))
        .filter(|path| path.metadata().is_ok_and(|meta| meta.len() > 0))
        .collect();
    // armed again for a tracking ref that has no log (a new remote, a ref
    // deleted and fetched again)
    for (refname, _) in &tips {
        keep_log(repo, refname);
    }
    let mut read: Vec<String> = Vec::new();
    for log in &logs {
        let text = fs::read_to_string(log).unwrap_or_default();
        read.push(text.clone());
        for line in text.lines().rev().take(MAX_PAST_TIPS) {
            let past = line.split(' ').nth(1).and_then(|old| Oid::from_str(old).ok());
            if let Some(oid) = past.filter(|oid| !oid.is_zero() && !tips.iter().any(|(_, tip)| tip == oid)) {
                tips.push((String::new(), oid));
            }
        }
    }
    if logs.is_empty() && fs::read_to_string(&file).is_ok_and(|text| text == state) {
        return Ok(());
    }
    retry(REF, || {
        let current = commit_at(repo, REF);
        let mut acc = tree_of(current.as_ref())?;
        let mut added = None;
        for (_, tip) in &tips {
            // a past value may be a tag of a container
            let Ok(theirs) = repo
                .find_object(*tip, None)
                .and_then(|object| object.peel_to_commit())
                .and_then(|commit| commit.tree())
            else {
                continue;
            };
            if let Some(id) = merged(repo, acc.as_ref(), &theirs)? {
                acc = Some(repo.find_tree(id)?);
                added = Some(id);
            }
        }
        let done = match added {
            Some(tree_id) => set_held(repo, current.as_ref(), tree_id)?,
            None => true,
        };
        if done {
            util::best_effort(fs::create_dir_all(&folder).and_then(|()| fs::write(&file, &state)));
            for (log, was) in logs.iter().zip(&read) {
                // emptied, not removed: git logs a ref outside refs/heads and
                // refs/remotes only while its log file exists. Not emptied
                // when a fetch added a line meanwhile: folded next time.
                if fs::read_to_string(log).is_ok_and(|now| &now == was) {
                    util::best_effort(OpenOptions::new().write(true).truncate(true).open(log));
                }
            }
            return Ok(Some(()));
        }
        Ok(None)
    })
}
