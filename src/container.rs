//! The parts container: git refs that keep parts trees alive and carry them to
//! other clones. `refs/zippy/parts` holds what is published, `refs/zippy/local`
//! what is committed here and not published, `refs/zippy/staged` what is
//! cleaned and not committed. Also the hooks, sync, prune and verify.

use crate::num::to_u64;
use crate::profiles;
use crate::setup;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Output};
use std::result;
use std::slice;
use std::sync::Mutex;
use std::sync::atomic;
use std::sync::atomic::AtomicBool;
use std::thread;
use std::time;
use std::time::Duration;
use std::time::SystemTime;

use git2::{Commit, ObjectType, Oid, Repository, Signature, Tree};

use crate::pointer::{self, tree_of_pointer};
use crate::util::{self, Error, Result};

/// Every parts tree this clone has published or seen published. On a remote,
/// the ref of this name is the container that others fetch.
pub const REF: &str = "refs/zippy/parts";
/// Parts trees of commits made here that are not in `REF` yet.
pub const LOCAL: &str = "refs/zippy/local";
/// Parts trees of documents that were cleaned but not committed yet.
pub const STAGED: &str = "refs/zippy/staged";
/// What git takes as the old value of a ref that must not exist yet.
const ZERO_OID: &str = "0000000000000000000000000000000000000000";
/// Set for the push of the container itself, so that its pre-push hook does nothing.
pub const SYNC_ENV: &str = "ZIPPY_PARTS_SYNC";
/// How often a container is built and pushed again when the remote's one moved.
const PUSH_ATTEMPTS: usize = 3;
/// The mode git gives a folder in its parent tree.
const MODE_TREE: i32 = 0o040_000;
/// Compare-and-swap attempts on a local zippy ref. Another git command's
/// clean (an IDE's background status beside the user's add) can hold the ref
/// lock or move the ref; with a few attempts and no pause, ~1 in 10 of 12
/// concurrent cleans lost its refs/zippy/staged entry.
const REF_ATTEMPTS: usize = 60;

/// Sleep before attempt `n` (none before the first): growing, capped at
/// 50 ms, with jitter so racing processes do not retry in step.
fn backoff(n: usize) {
    if n == 0 {
        return;
    }
    let nanos = SystemTime::now().duration_since(time::UNIX_EPOCH).map_or(0, |duration| duration.subsec_nanos());
    let jitter = (nanos ^ process::id().wrapping_mul(2_654_435_761)) % 1000;
    let base = (1_u64 << n.min(6)).min(50) * 1000;
    thread::sleep(Duration::from_micros(base + u64::from(jitter) * 10));
}
/// Tell the user something, on stderr.
pub fn log(msg: &str) {
    eprintln!("[zippy] {msg}");
}

/// The names of the two folder levels an id is kept under: its first two
/// pairs of hex digits.
fn folders_of(oid: &str) -> (&str, &str) {
    let (ab, rest) = oid.split_at(2);
    let (cd, _) = rest.split_at(2);
    (ab, cd)
}

/// The place of an id in a container.
pub fn key_path(oid: &str) -> String {
    let (ab, cd) = folders_of(oid);
    format!("{ab}/{cd}/{oid}")
}

/// The SHA-1 of `data` in hex digits.
fn sha1_hex(data: &[u8]) -> String {
    // git2 hashes blobs with a header; this is plain SHA-1 for a ref name.
    let mut hasher = Sha1::new();
    hasher.update(data);
    util::hex(&hasher.finalize())
}

/// Minimal SHA-1 (for `tracking_ref`'s stable names of bare URLs only).
struct Sha1 {
    /// the digest of the blocks done so far
    state: [u32; 5],
    /// the message; it is short, so all of it is kept until the end
    buf: Vec<u8>,
    /// bytes in the message
    len: u64,
}

impl Sha1 {
    /// The state every SHA-1 starts from.
    fn new() -> Self {
        Sha1 { state: [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0], buf: Vec::new(), len: 0 }
    }
    /// Add bytes to the message.
    fn update(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
        self.len += to_u64(bytes.len());
    }
    /// The digest: the message is padded to whole blocks, and each is mixed in.
    #[expect(clippy::indexing_slicing, reason = "`i` runs from 16 to 79 in an array of 80")]
    #[expect(clippy::min_ident_chars, clippy::many_single_char_names, reason = "The names that FIPS 180-4 uses")]
    fn finalize(mut self) -> [u8; 20] {
        let bits = self.len * 8;
        self.buf.push(0x80);
        while self.buf.len() % 64 != 56 {
            self.buf.push(0);
        }
        self.buf.extend_from_slice(&bits.to_be_bytes());
        for block in self.buf.chunks(64) {
            let mut w = [0_u32; 80];
            for (word, bytes) in w.iter_mut().zip(block.as_chunks::<4>().0) {
                *word = u32::from_be_bytes(*bytes);
            }
            for i in 16..80 {
                w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
            }
            let [mut a, mut b, mut c, mut d, mut e] = self.state;
            for (i, wi) in w.iter().enumerate() {
                let (f, k) = match i {
                    0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
                    20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                    40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                    _ => (b ^ c ^ d, 0xCA62_C1D6),
                };
                let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
                e = d;
                d = c;
                c = b.rotate_left(30);
                b = a;
                a = t;
            }
            for (word, added) in self.state.iter_mut().zip([a, b, c, d, e]) {
                *word = word.wrapping_add(added);
            }
        }
        let mut out = [0_u8; 20];
        for (place, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(self.state) {
            *place = word.to_be_bytes();
        }
        out
    }
}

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

/// The commit a ref points at, directly or through a tag.
pub fn commit_at<'repo>(repo: &'repo Repository, name: &str) -> Option<Commit<'repo>> {
    repo.find_reference(name).ok()?.peel_to_commit().ok()
}

/// The tree of the commit a ref points at.
fn tree_at<'repo>(repo: &'repo Repository, name: &str) -> Option<Tree<'repo>> {
    commit_at(repo, name)?.tree().ok()
}

/// Whether the container holds the parts tree `oid`: an entry at its place
/// that is that very tree. A container comes from a remote, and an entry
/// with the right name and another object behind it proves nothing.
pub fn contains(tree: Option<&Tree>, oid: &str) -> bool {
    let (Some(container), true, Ok(want)) = (tree, is_oid(oid), Oid::from_str(oid)) else { return false };
    container.get_path(Path::new(&key_path(oid))).is_ok_and(|entry| entry.filemode() == MODE_TREE && entry.id() == want)
}

/// Who the commits of the zippy refs are by.
fn signature(repo: &Repository) -> Result<Signature<'static>> {
    // no user.name or user.email: these commits still have to be made
    Ok(repo.signature().or_else(|_| Signature::now("git-zippy", "git-zippy@localhost"))?)
}

/// Whether this repository has an object with this id.
pub fn exists(repo: &Repository, oid: &str) -> bool {
    Oid::from_str(oid).is_ok_and(|id| repo.odb().is_ok_and(|odb| odb.exists(id)))
}

/// The folder `name` of a tree, if it has one.
fn sub<'repo>(repo: &'repo Repository, tree: Option<&Tree>, name: &str) -> Option<Tree<'repo>> {
    let entry = tree?.get_name(name)?;
    repo.find_tree(entry.id()).ok()
}

/// `base` plus every tree in `oids`; None when all are there already.
pub fn with_trees(repo: &Repository, base: Option<&Tree>, oids: &[String]) -> Result<Option<Oid>> {
    let mut groups: BTreeMap<String, BTreeMap<String, Vec<String>>> = BTreeMap::new();
    let set: BTreeSet<&String> = oids.iter().filter(|oid| is_oid(oid)).collect();
    for oid in set {
        if !contains(base, oid) {
            let (ab, cd) = folders_of(oid);
            groups.entry(ab.to_owned()).or_default().entry(cd.to_owned()).or_default().push(oid.clone());
        }
    }
    if groups.is_empty() {
        return Ok(None);
    }
    let mut root = repo.treebuilder(base)?;
    for (ab, cds) in groups {
        let ab_tree = sub(repo, base, &ab);
        let mut ab_b = repo.treebuilder(ab_tree.as_ref())?;
        for (cd, leaves) in cds {
            let cd_tree = sub(repo, ab_tree.as_ref(), &cd);
            let mut cd_b = repo.treebuilder(cd_tree.as_ref())?;
            for oid in leaves {
                cd_b.insert(&oid, Oid::from_str(&oid)?, MODE_TREE)?;
            }
            ab_b.insert(&cd, cd_b.write()?, MODE_TREE)?;
        }
        root.insert(&ab, ab_b.write()?, MODE_TREE)?;
    }
    Ok(Some(root.write()?))
}

/// Whether `text` can be the name of a container's folder: two hex digits.
fn hex2(text: &str) -> bool {
    text.len() == 2 && text.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The sound leaves of the trees at a container's third level, each tree
/// read once. A container comes from a remote, which can list one small
/// tree at all 65,536 places: read at each, three objects cost billions of
/// entry visits. A leaf is sound at one place only (its own name says
/// which), so one reading serves every place the tree is listed at.
#[derive(Default)]
struct Leaves(HashMap<Oid, HashMap<String, Vec<String>>>);

impl Leaves {
    /// The sound leaves of the folder `cd`, as it is listed at `ab`/`cdn`.
    fn at(&mut self, repo: &Repository, cd: Oid, ab: &str, cdn: &str) -> &[String] {
        let by_place = self.0.entry(cd).or_insert_with(|| {
            let mut places: HashMap<String, Vec<String>> = HashMap::new();
            let folder = repo.find_tree(cd).ok();
            for leaf in folder.iter().flat_map(|tree| tree.iter()) {
                if let Some(n) = leaf.name().filter(|n| sound_leaf(n, &leaf)) {
                    let (ab_cd, _) = n.split_at(4);
                    places.entry(ab_cd.to_owned()).or_default().push(n.to_owned());
                }
            }
            places
        });
        by_place.get(&format!("{ab}{cdn}")).map_or(&[], Vec::as_slice)
    }
}

/// `a` plus every sound entry of `b` that it lacks; None when there is none.
fn merged(repo: &Repository, mine: Option<&Tree>, theirs: &Tree) -> Result<Option<Oid>> {
    if mine.is_some_and(|tree| tree.id() == theirs.id()) {
        return Ok(None);
    }
    let mut add: Vec<String> = Vec::new();
    let mut read = Leaves::default();
    for ab in theirs {
        let Some(abn) = ab.name().filter(|n| hex2(n)) else { continue };
        let mine_ab = mine.and_then(|tree| tree.get_name(abn));
        if ab.filemode() != MODE_TREE || mine_ab.as_ref().is_some_and(|entry| entry.id() == ab.id()) {
            continue;
        }
        let Ok(ab_t) = repo.find_tree(ab.id()) else { continue };
        let mine_ab_t = mine_ab.and_then(|entry| repo.find_tree(entry.id()).ok());
        for cd in &ab_t {
            let Some(cdn) = cd.name().filter(|n| hex2(n)) else { continue };
            let mine_cd = mine_ab_t.as_ref().and_then(|tree| tree.get_name(cdn));
            if cd.filemode() != MODE_TREE || mine_cd.as_ref().is_some_and(|entry| entry.id() == cd.id()) {
                continue;
            }
            let mine_cd_t = mine_cd.and_then(|entry| repo.find_tree(entry.id()).ok());
            for n in read.at(repo, cd.id(), abn, cdn) {
                if contains(mine_cd_t.as_ref().and(mine), n) || !is_tree(repo, n) {
                    continue;
                }
                add.push(n.clone());
            }
        }
    }
    with_trees(repo, mine, &add)
}

/// Whether an entry is what a container holds: a tree named by its own id.
fn sound_leaf(name: &str, leaf: &git2::TreeEntry) -> bool {
    is_oid(name) && leaf.filemode() == MODE_TREE && Oid::from_str(name).is_ok_and(|oid| oid == leaf.id())
}

/// Run git with these arguments and extra environment variables.
fn git(args: &[&str], env: &[(&str, &str)]) -> Result<Output> {
    let mut command = Command::new("git");
    command.args(args);
    // what git says decides what happens next ("couldn't find remote ref",
    // "non-fast-forward"): not in the user's language
    command.env("LANGUAGE", "C").env("LC_MESSAGES", "C");
    for (key, value) in env {
        command.env(key, value);
    }
    Ok(command.output()?)
}

/// What git printed, as text.
fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Move `refname` from `old` to `new` only if it still is `old`.
fn cas(repo: &Repository, refname: &str, new: Option<&str>, old: Option<&str>) -> bool {
    let gd = repo.path().to_string_lossy().into_owned();
    let mut args = vec!["--git-dir", &gd, "update-ref", "-m", "git-zippy"];
    let old_s = old.unwrap_or(ZERO_OID).to_owned();
    match new {
        None => args.extend(["-d", refname, old.unwrap_or("")]),
        Some(n) => args.extend([refname, n, &old_s]),
    }
    git(&args, &[]).is_ok_and(|output| output.status.success())
}

/// Runs `step` until it has moved `refname` (Some): another git command can
/// move or lock the ref meanwhile.
fn retry<T, F: Fn() -> Result<Option<T>>>(refname: &str, step: F) -> Result<T> {
    for attempt in 0..REF_ATTEMPTS {
        backoff(attempt);
        if let Some(done) = step()? {
            return Ok(done);
        }
    }
    Err(Error(format!("could not update {refname}: it kept changing")))
}

/// The tree of a container's commit, if there is one.
fn tree_of<'repo>(commit: Option<&Commit<'repo>>) -> Result<Option<Tree<'repo>>> {
    Ok(commit.map(git2::Commit::tree).transpose()?)
}

/// The ids of the parts trees a container holds.
pub fn leaves(repo: &Repository, container: Option<&Tree>) -> Vec<String> {
    let mut out = Vec::new();
    let Some(tree) = container else { return out };
    let mut read = Leaves::default();
    for ab in tree {
        let (Some(abn), Ok(ab_t)) = (ab.name().filter(|n| hex2(n)), repo.find_tree(ab.id())) else { continue };
        for cd in &ab_t {
            let Some(cdn) = cd.name().filter(|n| hex2(n) && cd.filemode() == MODE_TREE) else { continue };
            out.extend_from_slice(read.at(repo, cd.id(), abn, cdn));
        }
    }
    out
}

/// The parts trees in refs/zippy/local.
pub fn local_trees(repo: &Repository) -> Result<Vec<String>> {
    Ok(leaves(repo, tree_of(commit_at(repo, LOCAL).as_ref())?.as_ref()))
}

/// The trees of refs/zippy/parts and the fetched remote containers: what
/// verify counts as present somewhere.
struct Published<'repo> {
    /// the containers that count
    trees: Vec<Tree<'repo>>,
}

impl<'repo> Published<'repo> {
    /// refs/zippy/parts and every container fetched from a remote.
    fn load(repo: &'repo Repository) -> Result<Self> {
        let mut trees = Vec::new();
        if let Some(commit) = commit_at(repo, REF) {
            trees.push(commit.tree()?);
        }
        for commit in tracking_commits(repo)? {
            trees.push(commit.tree()?);
        }
        Ok(Published { trees })
    }
    /// Only refs/zippy/parts: the hold this clone owns. A remote can replace
    /// its container, and the ref that tracks it, at any fetch; a tree leaves
    /// refs/zippy/local and refs/zippy/staged only for a ref no remote moves.
    fn held(repo: &'repo Repository) -> Self {
        Published { trees: tree_at(repo, REF).into_iter().collect() }
    }
    /// Whether one of the containers holds the parts tree `oid`.
    fn has(&self, oid: &str) -> bool {
        self.trees.iter().any(|tree| contains(Some(tree), oid))
    }
}

/// refs/zippy/local := (its trees + add) minus published, minus what `keep` rejects.
pub fn update_local(
    repo: &Repository,
    add: &[String],
    keep: Option<&dyn Fn(&str) -> bool>,
    message: &str,
) -> Result<usize> {
    // a tree, not merely an object: the entry is written with a tree's mode
    let sound: Vec<String> = add.iter().filter(|oid| is_oid(oid) && is_tree(repo, oid)).cloned().collect();
    retry(LOCAL, || {
        let cur = commit_at(repo, LOCAL);
        let have: BTreeSet<String> = leaves(repo, tree_of(cur.as_ref())?.as_ref()).into_iter().collect();
        let pubd = Published::held(repo);
        let want: BTreeSet<String> = have
            .iter()
            .chain(&sound)
            .filter(|oid| !pubd.has(oid) && keep.is_none_or(|wanted| wanted(oid)))
            .cloned()
            .collect();
        if want == have && cur.is_some() {
            return Ok(Some(want.len()));
        }
        let old = cur.as_ref().map(|commit| commit.id().to_string());
        let list: Vec<String> = want.iter().cloned().collect();
        let Some(new_tree) = with_trees(repo, None, &list)? else {
            // nothing is left to keep: the ref goes
            if cur.is_none() || cas(repo, LOCAL, None, old.as_deref()) {
                return Ok(Some(0));
            }
            return Ok(None);
        };
        let tree = repo.find_tree(new_tree)?;
        let sig = signature(repo)?;
        let commit = repo.commit(None, &sig, &sig, &format!("{message}\n"), &tree, &[])?;
        if cas(repo, LOCAL, Some(&commit.to_string()), old.as_deref()) {
            return Ok(Some(want.len()));
        }
        Ok(None)
    })
}

/// refs/zippy/staged as {pointer blob oid: parts tree oid}. An entry whose
/// name is no object id is not zippy's, and is left out.
fn staged_entries(repo: &Repository) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    let Some(commit) = commit_at(repo, STAGED) else { return Ok(out) };
    let tree = commit.tree()?;
    for ab in &tree {
        for cd in &repo.find_tree(ab.id())? {
            for leaf in &repo.find_tree(cd.id())? {
                if let Some(blob) = leaf.name().filter(|name| is_oid(name)) {
                    out.insert(blob.to_owned(), leaf.id().to_string());
                }
            }
        }
    }
    Ok(out)
}

/// (pointer blob, parts tree) pairs by the first two pairs of hex digits.
type FanOut<'ids> = BTreeMap<&'ids str, BTreeMap<&'ids str, Vec<(&'ids String, &'ids String)>>>;

/// `base` plus these entries, each a parts tree under the id of its pointer blob.
fn staged_tree(repo: &Repository, entries: &BTreeMap<String, String>, base: Option<&Tree>) -> Result<Oid> {
    let mut groups: FanOut = BTreeMap::new();
    for (blob, tree_id) in entries {
        let (ab, cd) = folders_of(blob);
        groups.entry(ab).or_default().entry(cd).or_default().push((blob, tree_id));
    }
    let mut root = repo.treebuilder(base)?;
    for (ab, cds) in groups {
        let ab_tree = sub(repo, base, ab);
        let mut ab_b = repo.treebuilder(ab_tree.as_ref())?;
        for (cd, items) in cds {
            let cd_tree = sub(repo, ab_tree.as_ref(), cd);
            let mut cd_b = repo.treebuilder(cd_tree.as_ref())?;
            for (blob, tree_id) in items {
                cd_b.insert(blob, Oid::from_str(tree_id)?, MODE_TREE)?;
            }
            ab_b.insert(cd, cd_b.write()?, MODE_TREE)?;
        }
        root.insert(ab, ab_b.write()?, MODE_TREE)?;
    }
    Ok(root.write()?)
}

/// Add (pointer blob oid, parts tree oid) pairs clean just wrote.
pub fn record_staged(repo: &Repository, pairs: &[(String, String)]) -> Result<usize> {
    let cleaned: BTreeMap<String, String> = pairs.iter().cloned().collect();
    retry(STAGED, || {
        let cur = commit_at(repo, STAGED);
        let base = tree_of(cur.as_ref())?;
        let entry = |blob: &str| base.as_ref()?.get_path(Path::new(&key_path(blob))).ok();
        let staged = |blob: &str, tree_id: &str| entry(blob).is_some_and(|known| known.id().to_string() == tree_id);
        let new: BTreeMap<String, String> = cleaned
            .iter()
            .filter(|(blob, tree_id)| exists(repo, tree_id) && !staged(blob, tree_id))
            .map(|(blob, tree_id)| (blob.clone(), tree_id.clone()))
            .collect();
        if new.is_empty() {
            return Ok(Some(0));
        }
        let sig = signature(repo)?;
        let tree = repo.find_tree(staged_tree(repo, &new, base.as_ref())?)?;
        let commit = repo.commit(None, &sig, &sig, "zippy staged: clean\n", &tree, &[])?;
        let old = cur.as_ref().map(|before| before.id().to_string());
        if cas(repo, STAGED, Some(&commit.to_string()), old.as_deref()) {
            return Ok(Some(new.len()));
        }
        Ok(None)
    })
}

/// Blob oids of the pointers the index (every stage) and the stashes hold.
fn uncommitted_pointers(repo: &Repository) -> Result<HashSet<String>> {
    let mut found = HashSet::new();
    let mut commits: Vec<Commit> =
        logged(repo, repo, "refs/stash").into_iter().filter_map(|id| repo.find_commit(id).ok()).collect();
    // refs/zippy/staged is shared by every worktree of the repository: what
    // another worktree has staged, or a rebase/merge/pull has put aside with
    // --autostash (a stash commit named only by a file), is uncommitted too.
    for wt in worktree_repos(repo) {
        found.extend(wt.index()?.iter().map(|entry| entry.id.to_string()));
        for file in ["rebase-merge/autostash", "rebase-apply/autostash", "MERGE_AUTOSTASH"] {
            if let Ok(text) = fs::read_to_string(wt.path().join(file))
                && let Ok(oid) = Oid::from_str(text.trim())
                && let Ok(commit) = repo.find_commit(oid)
            {
                commits.push(commit);
            }
        }
    }
    for w in commits {
        let Ok(base) = w.parent(0) else { continue };
        let base_tree = base.tree()?;
        let mut cs = vec![w.clone()];
        cs.extend(w.parents().skip(1));
        for commit in cs {
            let diff = repo.diff_tree_to_tree(Some(&base_tree), Some(&commit.tree()?), None)?;
            for delta in diff.deltas() {
                found.insert(delta.new_file().id().to_string());
            }
        }
    }
    Ok(found)
}

/// The commits a ref's log in `at` names, those that are still in `repo`.
fn logged(repo: &Repository, at: &Repository, name: &str) -> Vec<Oid> {
    let log = at.reflog(name);
    let ids = log.iter().flat_map(|reflog| reflog.iter()).flat_map(|entry| [entry.id_new(), entry.id_old()]);
    ids.filter(|id| repo.find_commit(*id).is_ok()).collect()
}

/// This repository as seen from each of its worktrees (the main one and the
/// linked ones): each has its own index, HEAD and rebase state. `repo`
/// itself when the others cannot be opened.
fn worktree_repos(repo: &Repository) -> Vec<Repository> {
    let mut out: Vec<Repository> = Repository::open(repo.commondir()).into_iter().collect();
    for name in repo.worktrees().iter().flat_map(|names| names.iter()).flatten() {
        out.extend(repo.find_worktree(name).and_then(|wt| Repository::open_from_worktree(&wt)));
    }
    if !out.iter().any(|known| known.path() == repo.path()) {
        out.extend(Repository::open(repo.path()));
    }
    out
}

/// Rebuild refs/zippy/staged with the entries still uncommitted.
pub fn tidy_staged(repo: &Repository) -> Result<usize> {
    retry(STAGED, || {
        let Some(cur) = commit_at(repo, STAGED) else { return Ok(Some(0)) };
        let entries = staged_entries(repo)?;
        let local = commit_at(repo, LOCAL);
        let local_tree = tree_of(local.as_ref())?;
        let pubd = Published::held(repo);
        let mut keep: BTreeMap<String, String> = entries
            .iter()
            .filter(|(_, tree_id)| !contains(local_tree.as_ref(), tree_id) && !pubd.has(tree_id))
            .map(|(blob, tree_id)| (blob.clone(), tree_id.clone()))
            .collect();
        if !keep.is_empty() {
            let held = uncommitted_pointers(repo)?;
            keep.retain(|blob, _| held.contains(blob));
        }
        if keep == entries {
            return Ok(Some(keep.len()));
        }
        let old = cur.id().to_string();
        if keep.is_empty() {
            if cas(repo, STAGED, None, Some(&old)) {
                return Ok(Some(0));
            }
            return Ok(None);
        }
        let sig = signature(repo)?;
        let tree = repo.find_tree(staged_tree(repo, &keep, None)?)?;
        let commit = repo.commit(None, &sig, &sig, "zippy staged: after commit\n", &tree, &[])?;
        if cas(repo, STAGED, Some(&commit.to_string()), Some(&old)) {
            return Ok(Some(keep.len()));
        }
        Ok(None)
    })
}

/// The full names of all refs.
fn ref_names(repo: &Repository) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for result in repo.references()? {
        let reference = result?;
        if let Some(n) = reference.name() {
            out.push(n.to_owned());
        }
    }
    Ok(out)
}

/// Remote containers fetched into refs/zippy-remotes/*/parts, origin first.
fn tracking_commits(repo: &Repository) -> Result<Vec<Commit<'_>>> {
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

/// Refs with the commit each points at.
type Tips = Vec<(String, Oid)>;

/// The containers fetched from remotes, by tracking ref, in the order of their names.
fn tracking_tips(repo: &Repository) -> Result<Tips> {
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

/// The folder for zippy's own files, shared by all worktrees.
fn zippy_dir(repo: &Repository) -> PathBuf {
    repo.commondir().join("zippy")
}

/// An empty ref log for a tracking ref, when it has none.
#[expect(clippy::expect_used, reason = "The path was just joined from several parts, so it has a parent")]
fn keep_log(repo: &Repository, name: &str) {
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
    // up keeps a ref log for these refs (setup::add_refspecs): every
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
    let gd = repo.path().to_path_buf();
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
        match git(&["fetch", "--quiet", "--no-tags", &name, &spec], &[]) {
            Ok(output) if !output.status.success() => {
                let message = text(&output.stderr);
                log(&format!(
                    "fetching {REF} from {name} failed: {}",
                    message.trim().chars().take(200).collect::<String>()
                ));
            }
            Err(err) => log(&format!("fetching {REF} from {name} failed: {err}")),
            _ => {}
        }
        if let Ok(fresh) = Repository::open(&gd)
            && exists(&fresh, oid)
        {
            log(&format!("parts tree {oid:.12} fetched with the {name} container"));
            return true;
        }
    }
    false
}

// --- finding pointers ------------------------------------------------------------

/// What a blob is to zippy.
enum BlobKind {
    /// A pointer, with its parts tree oid.
    Pointer(String),
    /// Starts like a pointer, but names no usable parts tree; the reason.
    Unreadable(String),
    /// Any other content.
    Other,
}

/// Whether `text` is a full object id in hex digits.
fn is_oid(text: &str) -> bool {
    text.len() == 40 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// What the blob `id` is. `maybe_big` is asked only about a blob too large for a
/// pointer: whether to open it all the same.
fn blob_kind<F: FnOnce() -> bool>(repo: &Repository, id: Oid, maybe_big: F) -> BlobKind {
    let Ok(odb) = repo.odb() else { return BlobKind::Other };
    let Ok((size, ObjectType::Blob)) = odb.read_header(id) else { return BlobKind::Other };
    if size > crate::MAX_POINTER_BYTES {
        // Too large to be a pointer this extension reads. Only a file zippy
        // filters is opened to see whether it was meant as one.
        return if maybe_big() && repo.find_blob(id).is_ok_and(|blob| pointer::is_pointer(blob.content())) {
            BlobKind::Unreadable(format!("larger than {} bytes", crate::MAX_POINTER_BYTES))
        } else {
            BlobKind::Other
        };
    }
    let Ok(obj) = odb.read(id) else { return BlobKind::Other };
    if !pointer::is_pointer(obj.data()) {
        return BlobKind::Other;
    }
    match tree_of_pointer(obj.data()) {
        Some(tree_id) if is_oid(&tree_id) => BlobKind::Pointer(tree_id.to_ascii_lowercase()),
        Some(tree_id) => BlobKind::Unreadable(format!("bad TREE {}", pointer::py_repr(&tree_id))),
        None => BlobKind::Unreadable("no TREE line".into()),
    }
}

/// Why this build cannot read the pointer's PROFILE line, if it cannot: a
/// name instead of a description (a pointer from before format 1.0 was
/// final). For verify; the full parse happens at checkout.
fn profile_problem(repo: &Repository, id: Oid) -> Option<String> {
    let blob = repo.find_blob(id).ok()?;
    let line = blob.content().split(|&byte| byte == b'\n').take(8).find_map(|bytes| bytes.strip_prefix(b"PROFILE "))?;
    let value = String::from_utf8_lossy(line);
    let text = value.trim_end_matches('\r');
    if text == pointer::FALLBACK_PROFILE || text == pointer::ORIGINAL_PROFILE || profiles::parse_spec(text).is_some() {
        return None;
    }
    Some(pointer::unknown_profile(text).0)
}

/// Whether `oid` is a tree in the object store (not merely an object).
fn is_tree(repo: &Repository, oid: &str) -> bool {
    let header = Oid::from_str(oid).and_then(|id| repo.odb()?.read_header(id));
    header.is_ok_and(|(_, kind)| kind == ObjectType::Tree)
}

/// Whether `path` has filter=zippy (working tree, index, then HEAD's
/// .gitattributes, so a bare repository answers too).
fn zippy_filtered(repo: &Repository, path: &str) -> bool {
    // GIT_ATTR_CHECK_INCLUDE_HEAD (1 << 3), not named by git2's flags
    let flags = git2::AttrCheckFlags::from_bits_retain(git2::AttrCheckFlags::FILE_THEN_INDEX.bits() | (1 << 3));
    matches!(repo.get_attr(Path::new(path), "filter", flags), Ok(Some("zippy")))
}

/// (path, parts tree oid) for each pointer the commit adds or changes.
pub fn pointers_in_commit(repo: &Repository, commit: &Commit) -> Result<Vec<(String, String)>> {
    Ok(scan_commit(repo, commit)?.0)
}

/// The pointers the commit adds or changes: (path, parts tree) for the usable
/// ones, (path, reason) for those that name no usable parts tree.
#[expect(clippy::type_complexity, reason = "Two plain lists; a type for them would only be used here")]
fn scan_commit(repo: &Repository, commit: &Commit) -> Result<(Vec<(String, String)>, Vec<(String, String)>)> {
    let tree = commit.tree()?;
    let parent = commit.parent(0).ok().map(|before| before.tree()).transpose()?;
    let mut changed: Vec<(String, Oid)> = Vec::new();
    let mut left = VERIFY_ENTRIES;
    changed_blobs(repo, parent.as_ref(), &tree, "", &mut changed, 0, &mut left, &mut HashSet::new())
        .map_err(|err| Error(format!("commit {}: {}", commit.id(), err.0)))?;
    let (mut found, mut bad) = (Vec::new(), Vec::new());
    for (path, id) in changed {
        match blob_kind(repo, id, || zippy_filtered(repo, &path)) {
            BlobKind::Pointer(tree_id) => match profile_problem(repo, id) {
                Some(why) => bad.push((path, why)),
                None => found.push((path, tree_id)),
            },
            BlobKind::Unreadable(why) => bad.push((path, why)),
            BlobKind::Other => {}
        }
    }
    Ok((found, bad))
}

/// The blobs `new` has that `old` has not at the same path (added or
/// changed files), by a walk of the two trees. Not git's diff: a commit can
/// list one subtree at every level, which is a few objects and billions of
/// paths. Entries and depth are limited as in verify, and a pair of
/// subtrees compared once is not compared again wherever else it is listed
/// (it holds the same blobs there).
#[expect(clippy::too_many_arguments, reason = "A recursive walk: what it carries along")]
fn changed_blobs(
    repo: &Repository,
    old: Option<&Tree>,
    new: &Tree,
    prefix: &str,
    out: &mut Vec<(String, Oid)>,
    depth: usize,
    left: &mut usize,
    seen: &mut HashSet<(Oid, Oid)>,
) -> Result<()> {
    for entry in new {
        if *left == 0 || depth > VERIFY_DEPTH {
            return Err(Error(format!(
                "it changes more than {VERIFY_ENTRIES} files or has more than {VERIFY_DEPTH} folder levels; not read"
            )));
        }
        let was = old.and_then(|tree| tree.get_name_bytes(entry.name_bytes()));
        if was.as_ref().is_some_and(|w| w.id() == entry.id() && w.filemode() == entry.filemode()) {
            continue;
        }
        let path = format!("{prefix}{}", String::from_utf8_lossy(entry.name_bytes()));
        *left = left.saturating_sub(1 + path.len() / 64);
        match entry.kind() {
            Some(ObjectType::Tree) => {
                let before =
                    was.filter(|w| w.kind() == Some(ObjectType::Tree)).and_then(|w| repo.find_tree(w.id()).ok());
                if !seen.insert((before.as_ref().map_or_else(Oid::zero, git2::Tree::id), entry.id())) {
                    continue;
                }
                changed_blobs(
                    repo,
                    before.as_ref(),
                    &repo.find_tree(entry.id())?,
                    &format!("{path}/"),
                    out,
                    depth + 1,
                    left,
                    seen,
                )?;
            }
            Some(ObjectType::Blob) if matches!(entry.filemode(), 0o100_644 | 0o100_755) => out.push((path, entry.id())),
            _ => {}
        }
    }
    Ok(())
}

/// What verify finds in a whole tree.
#[derive(Default)]
struct Found {
    /// (path, parts tree) of each usable pointer
    pointers: Vec<(String, String)>,
    /// (path, reason) of each pointer that names no usable parts tree
    unreadable: Vec<(String, String)>,
    /// filter=zippy files whose blob is not a pointer (committed without zippy)
    plain: Vec<String>,
}

/// verify reads a commit somebody else may have written: more entries or
/// folder levels than this is not a tree to walk to its end.
const VERIFY_ENTRIES: usize = 5_000_000;
/// The folder levels that go with `VERIFY_ENTRIES`.
const VERIFY_DEPTH: usize = 512;

/// Add to `out` what a whole tree holds; `prefix` is put before each path.
fn pointers_at(repo: &Repository, tree: &Tree, prefix: &str, out: &mut Found) -> Result<()> {
    let mut left = VERIFY_ENTRIES;
    pointers_in(repo, tree, prefix, out, 0, &mut left, &mut HashSet::new())
}

/// `nothing`: subtrees walked that hold nothing to report. One listed again
/// (a tree can list the same subtree at every level: a few objects, billions
/// of files) is not walked again. It holds no pointer wherever it is; only
/// the note about a plain document could differ there, by .gitattributes.
fn pointers_in(
    repo: &Repository,
    tree: &Tree,
    prefix: &str,
    out: &mut Found,
    depth: usize,
    left: &mut usize,
    nothing: &mut HashSet<Oid>,
) -> Result<()> {
    for entry in tree {
        if *left == 0 || depth > VERIFY_DEPTH {
            return Err(Error(format!(
                "the revision has more than {VERIFY_ENTRIES} files or more than {VERIFY_DEPTH} folder levels; not verified"
            )));
        }
        // a long path costs what it takes to build and keep
        let path = format!("{prefix}{}", String::from_utf8_lossy(entry.name_bytes()));
        *left = left.saturating_sub(1 + path.len() / 64);
        match entry.kind() {
            Some(ObjectType::Tree) => {
                if nothing.contains(&entry.id()) {
                    continue;
                }
                let before = out.pointers.len() + out.unreadable.len() + out.plain.len();
                pointers_in(repo, &repo.find_tree(entry.id())?, &format!("{path}/"), out, depth + 1, left, nothing)?;
                if before == out.pointers.len() + out.unreadable.len() + out.plain.len() {
                    nothing.insert(entry.id());
                }
            }
            Some(ObjectType::Blob) if entry.filemode() != 0o120_000 => match blob_kind(repo, entry.id(), || false) {
                BlobKind::Pointer(tree_id) => match profile_problem(repo, entry.id()) {
                    Some(why) => out.unreadable.push((path, why)),
                    None => out.pointers.push((path, tree_id)),
                },
                BlobKind::Unreadable(why) => out.unreadable.push((path, why)),
                BlobKind::Other => {
                    if zippy_filtered(repo, &path) {
                        // too large to be read as a pointer, but written as one
                        let big_pointer =
                            repo.find_blob(entry.id()).is_ok_and(|blob| pointer::is_pointer(blob.content()));
                        if big_pointer {
                            out.unreadable.push((path, format!("larger than {} bytes", crate::MAX_POINTER_BYTES)));
                        } else {
                            out.plain.push(path);
                        }
                    }
                }
            },
            _ => {}
        }
    }
    Ok(())
}

// --- hooks -------------------------------------------------------------------------

/// Hold the parts trees these commits name in refs/zippy/local, and tell the
/// user about pointers that cannot be checked out.
fn keep_commits(repo: &Repository, commits: &[Commit], message: &str) -> Result<()> {
    let mut found = Vec::new();
    for commit in commits {
        let (ok, bad) = scan_commit(repo, commit)?;
        for (path, why) in bad.into_iter().filter(|(path, _)| zippy_filtered(repo, path)) {
            log(&format!(
                "{}: the committed pointer names no usable parts tree ({why}); nobody can check it out. Re-add the document and amend the commit",
                util::quote(&path)
            ));
        }
        found.extend(ok);
    }
    if found.is_empty() {
        return Ok(());
    }
    for (path, tree_id) in &found {
        if !exists(repo, tree_id) {
            log(&format!(
                "{}: parts tree {tree_id} is missing; the document was not cleaned in this repository. Re-add it with: git add --renormalize -- {}",
                util::quote(path),
                util::sh_quote(path)
            ));
        }
    }
    let trees: Vec<String> = found.into_iter().map(|(_, tree_id)| tree_id).collect();
    update_local(repo, &trees, None, message)?;
    Ok(())
}

/// After a commit: its parts trees move from refs/zippy/staged to refs/zippy/local.
pub fn post_commit(repo: &Repository) -> Result<()> {
    util::best_effort(fold_tracking(repo));
    let commit = repo.head()?.peel_to_commit()?;
    keep_commits(repo, slice::from_ref(&commit), &format!("zippy local: after commit {}", commit.id()))?;
    tidy_staged(repo)?;
    Ok(())
}

/// Whether a push failed because the remote's ref had moved or was locked.
fn is_race(stderr: &str) -> bool {
    ["non-fast-forward", "fetch first", "stale info", "cannot lock ref", "failed to update ref"]
        .iter()
        .any(|sign| stderr.contains(sign))
}

/// A push that failed over a "missing object": what git-lfs says, in this
/// process tree, when a background 'git gc' packs an object under it. Only
/// git's and git-lfs's own lines count, not what the remote sent ("remote:
/// ..."), and the id is not looked up: whether this clone has some object
/// is nothing a remote may learn from a second push.
fn moved_by_gc(stderr: &str) -> bool {
    stderr.lines().any(|line| !line.trim_start().starts_with("remote:") && line.contains("missing object"))
}

/// How long to wait for a running 'git gc' before the first new push; the tests
/// set the variable to wait less.
fn gc_wait_ms() -> u64 {
    env::var("ZIPPY_GC_WAIT_MS").ok().and_then(|value| value.parse().ok()).unwrap_or(2000)
}

/// Where a push to `remote` goes and the ref that tracks that place's
/// container: (what to fetch it from, the tracking ref). With a pushurl that
/// differs from the url, the ref the fetch refspec fills belongs to another
/// repository, whose container must not be sent to this one.
fn push_target(remote: &str) -> (String, String) {
    match push_url(remote) {
        Some(url) => {
            let track = tracking_ref(&url);
            (url, track)
        }
        None => (remote.to_owned(), tracking_ref(remote)),
    }
}

/// Fetch the container of the place `remote` pushes to into `track`.
/// Ok(false): that place has no container.
fn fetch_target(repo: &Repository, source: &str, track: &str) -> Result<bool> {
    // the fetch replaces the tracking ref: keep what it holds now
    util::best_effort(fold_tracking(repo));
    let fetch = git(&["fetch", "--quiet", "--no-tags", source, &format!("+{REF}:{track}")], &[])?;
    if fetch.status.success() {
        return Ok(true);
    }
    let err = text(&fetch.stderr);
    if err.contains("couldn't find remote ref") || err.contains("could not find remote ref") {
        if let Ok(mut reference) = repo.find_reference(track) {
            util::best_effort(reference.delete());
        }
        // git removed the log with the ref
        keep_log(repo, track);
        return Ok(false);
    }
    Err(Error(format!("fetching {REF} failed:\n{}", err.trim())))
}

/// The parts trees of commits that are on `remote`'s branches (as this
/// clone knows them) and that this clone has, but `theirs` lacks.
fn lacking_on_remote(repo: &Repository, remote: &str, track: &str) -> Result<Vec<String>> {
    let mut pending: BTreeSet<String> = local_trees(repo)?.into_iter().collect();
    pending.extend(staged_entries(repo)?.into_values());
    pending.extend(leaves(repo, tree_at(repo, REF).as_ref()));
    for (name, tip) in tracking_tips(repo)? {
        if name != track
            && let Ok(tree) = repo.find_commit(tip).and_then(|commit| commit.tree())
        {
            pending.extend(leaves(repo, Some(&tree)));
        }
    }
    let theirs = tree_at(repo, track);
    pending.retain(|tree_id| !contains(theirs.as_ref(), tree_id) && is_tree(repo, tree_id));
    drop(theirs);
    // refs/remotes/<remote>/* are what the fetch URL had at some earlier
    // time: with a pushurl they describe another repository, and after a
    // 'git remote set-url', or once a branch was deleted there, they
    // describe nothing the push place has. Its documents are chosen by what
    // it lists now.
    // A listing is the remote's word, though: it can name commits it was
    // never sent. So a listed tip counts only when this clone also saw it
    // on that remote (fetched from it, or pushed to it): a commit of
    // refs/remotes/<remote>/*.
    let seen = remote_tips(repo, remote)?;
    let (confirmed, unseen): (Tips, Tips) =
        listed_tips(repo, &push_url(remote).unwrap_or_else(|| remote.to_owned())).into_iter().partition(|(_, tip)| {
            seen.iter().any(|oid| oid == tip || repo.graph_descendant_of(*oid, *tip).unwrap_or(false))
        });
    let tips: Vec<Oid> = confirmed.into_iter().map(|(_, oid)| oid).collect();
    let found = named_trees(repo, &tips, &pending)?;
    // 'git zippy sync' says which refs it left alone, so nobody takes the
    // remote for repaired: a tag or branch that lacks parts there, but
    // that this clone never saw on that remote.
    if SYNCING.load(atomic::Ordering::Relaxed) {
        let left: BTreeSet<String> = pending.difference(&found).cloned().collect();
        let mut said = 0;
        for (name, tip) in &unseen {
            if tips.contains(tip) || named_trees(repo, &[*tip], &left)?.is_empty() {
                continue;
            }
            said += 1;
            if said > MAX_SYNC_NOTES {
                log("... and more refs like these");
                break;
            }
            // Pushing the same ref again does nothing (git sends no ref
            // that is up to date, and the hook is told of none): a branch
            // that holds the commit has to be pushed.
            let local_branch = repo.branches(Some(git2::BranchType::Local)).ok().and_then(|bs| {
                bs.flatten().find_map(|(branch, _)| {
                    let at = branch.get().peel_to_commit().ok()?.id();
                    (at == *tip || repo.graph_descendant_of(at, *tip).unwrap_or(false))
                        .then(|| branch.name().ok().flatten().map(str::to_owned))?
                })
            });
            let refname = util::sh_quote(remote);
            let steps = match local_branch {
                Some(holder) => format!(
                    "    1. git push {refname} {}      (a branch that holds the commit; this sends its parts)\n    \
                     2. git zippy sync {refname}      (checks again; this note is gone when it worked)",
                    util::sh_quote(&holder)
                ),
                None => format!(
                    "    1. git branch zippy-repair {tip}      (no local branch holds the commit: make one)\n    \
                     2. git push {refname} zippy-repair      (this sends its parts)\n    \
                     3. git zippy sync {refname}      (checks again; this note is gone when it worked)\n    \
                     4. git push {refname} --delete zippy-repair && git branch -D zippy-repair      (optional: the parts stay)"
                ),
            };
            log(&format!(
                "note: {name} on {place} lacks document parts and was NOT repaired.\n  \
                 Why: this clone has not seen that commit on a branch of {place}, and a remote's own listing is not taken as proof.\n  \
                 To repair it:\n{steps}\n  \
                 Pushing {name} itself again does nothing: git skips a ref that is up to date.",
                name = util::quote(name),
                place = safe_remote(remote),
            ));
        }
    }
    Ok(found.into_iter().collect())
}

/// Refs 'git zippy sync' names one by one as not repaired.
const MAX_SYNC_NOTES: usize = 10;

/// The branches and tags of the repository at `url` whose commit this
/// clone has: (ref name, commit).
fn listed_tips(repo: &Repository, url: &str) -> Tips {
    let listed = match git(&["ls-remote", "--heads", "--tags", url], &[]) {
        Ok(output) if output.status.success() => text(&output.stdout),
        _ => {
            log(&format!("could not list the branches of {}; nothing is published for them", safe_remote(url)));
            return Vec::new();
        }
    };
    let mut tips: Tips = listed
        .lines()
        .filter_map(|line| {
            let (oid, name) = line.split_once('\t')?;
            let commit = repo.find_object(Oid::from_str(oid).ok()?, None).ok()?.peel_to_commit().ok()?;
            // "<tag>^{}" is the same tag, peeled
            Some((name.trim_end_matches("^{}").to_owned(), commit.id()))
        })
        .collect();
    tips.sort();
    tips.dedup();
    tips
}

/// Make sure the container of `remote` holds the parts trees `needed`.
///
/// What is pushed is a commit built for that remote: its own container (as
/// last fetched or pushed) plus `needed`, and nothing else this clone has.
/// The push is conditional on the remote's container being the one this was
/// built on (--force-with-lease), so git never sends an object for an entry
/// the remote itself listed; when the remote's container moved, it is
/// fetched and the commit is built again. Nothing is pushed when the remote
/// already has every tree.
pub fn publish(repo: &Repository, remote: &str, needed: &[String]) -> Result<usize> {
    let (source, track) = push_target(remote);
    let gd = repo.path().to_path_buf();
    let mut wanted: BTreeSet<String> = needed.iter().cloned().collect();
    for attempt in 1..=PUSH_ATTEMPTS {
        let fresh = Repository::open(&gd)?;
        let theirs = commit_at(&fresh, &track);
        // The lease is on what the remote ref holds, which need not be a
        // commit: a tag of the container is built on, a tree or blob put
        // there is replaced. Leased on the peeled commit (or on "absent")
        // no push could ever match, and every push with a document failed.
        let held = fresh.find_reference(&track).ok().and_then(|reference| reference.target());
        let theirs_tree = tree_of(theirs.as_ref())?;
        let todo: Vec<String> =
            wanted.iter().filter(|tree_id| !contains(theirs_tree.as_ref(), tree_id)).cloned().collect();
        // held here first: checks that each is a tree, and keeps it from gc
        hold(&fresh, &todo)?;
        let Some(new_tree) = with_trees(&fresh, theirs_tree.as_ref(), &todo)? else {
            // the remote has them all
            update_local(&fresh, &[], None, "zippy local: after push")?;
            return Ok(0);
        };
        let tree = fresh.find_tree(new_tree)?;
        let sig = signature(&fresh)?;
        let parents: Vec<&Commit> = theirs.iter().collect();
        let commit = fresh.commit(None, &sig, &sig, "zippy parts\n", &tree, &parents)?;
        let lease = format!("--force-with-lease={REF}:{}", held.map(|oid| oid.to_string()).unwrap_or_default());
        let spec = format!("{commit}:{REF}");
        let push = git(&["-c", "pack.useSparse=false", "push", "--quiet", &lease, remote, &spec], &[(SYNC_ENV, "1")])?;
        if push.status.success() {
            // the remote has it: a tracking ref that cannot be written must
            // not fail the push; the next fetch sets it
            if let Err(err) = fresh.reference(&track, commit, true, "git-zippy") {
                log(&format!("warning: {track} was not updated ({err})"));
            }
            keep_log(&fresh, &track);
            update_local(&fresh, &[], None, "zippy local: after push")?;
            return Ok(todo.len());
        }
        let err = text(&push.stderr);
        if moved_by_gc(&err) {
            // git-lfs scans what is pushed with its own object reader, which
            // loses an object that a background 'git gc' packs meanwhile
            // (commits start one). The object is here: wait and push again.
            if attempt < PUSH_ATTEMPTS {
                log(&format!("the push of {REF} met a running 'git gc'; trying again (attempt {attempt})"));
                thread::sleep(Duration::from_millis(gc_wait_ms() * to_u64(attempt)));
                continue;
            }
            return Err(Error(format!(
                "pushing {REF} to {} failed{}. A 'git gc' seems to be \
                 running in this repository; push again when it is done:\n{}",
                safe_remote(remote),
                no_branch(", so the branch was not pushed either"),
                err.trim()
            )));
        }
        if !is_race(&err) {
            return Err(Error(format!(
                "pushing {REF} to {} failed{}:\n{}",
                safe_remote(remote),
                no_branch(", so the branch was not pushed either"),
                err.trim()
            )));
        }
        // The remote's container is not the one this was built on.
        let had = fetch_target(&fresh, &source, &track).map_err(|why| {
            Error(format!(
                "the remote {REF} moved, and fetching it failed{}:\n{}",
                no_branch(", so the branch was not pushed"),
                why.0
            ))
        })?;
        let after_fetch = Repository::open(&gd)?;
        // A container that was replaced or removed may have lost parts of
        // commits the remote still has: they go back with this push.
        wanted.extend(lacking_on_remote(&after_fetch, remote, &track)?);
        log(&format!(
            "the remote container {}; building on it (attempt {attempt})",
            if had { "moved" } else { "is gone" }
        ));
    }
    Err(Error(format!(
        "could not update {REF} on {} after {PUSH_ATTEMPTS} attempts{}. Try again, or run 'git zippy sync'",
        safe_remote(remote),
        no_branch("; the branch was not pushed")
    )))
}

/// Set by `git zippy sync`: no branch push depends on the container push.
pub static SYNCING: AtomicBool = AtomicBool::new(false);

/// `clause` when a branch push waits on this container push, else nothing.
fn no_branch(clause: &'static str) -> &'static str {
    if SYNCING.load(atomic::Ordering::Relaxed) { "" } else { clause }
}

/// A remote for a message or a commit: a URL may carry a password.
fn safe_remote(remote: &str) -> String {
    if let Some((scheme, rest)) = remote.split_once("://")
        && let Some((user, host)) = rest.split_once('@')
        && !user.contains('/')
    {
        return format!("{scheme}://{host}");
    }
    remote.to_owned()
}

/// The URL `git push <remote>` uses, when it is not the fetch URL.
fn push_url(remote: &str) -> Option<String> {
    let url = |args: &[&str]| {
        let output = git(args, &[]).ok()?;
        let text = text(&output.stdout).trim().to_owned();
        (output.status.success() && !text.is_empty()).then_some(text)
    };
    let push = url(&["remote", "get-url", "--push", remote])?;
    (url(&["remote", "get-url", remote]).as_deref() != Some(push.as_str())).then_some(push)
}

/// Refs that stay in this clone: unpublished versions and remote trackers.
fn is_private_ref(name: &str) -> bool {
    name == LOCAL || name == STAGED || name.starts_with("refs/zippy-remotes/")
}

/// Whether git means "no object" by this id: all zeros.
fn is_zero(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte == b'0')
}

/// One ref of a push, as git tells the pre-push hook.
struct PushedRef<'line> {
    /// the ref here
    local: &'line str,
    /// what it points at; all zeros when the ref is deleted on the remote
    local_oid: &'line str,
    /// the ref there
    remote: &'line str,
    /// what the remote has there now; all zeros for a new ref
    remote_oid: &'line str,
}

/// git's lines: <local ref> SP <local oid> SP <remote ref> SP <remote oid>.
/// Split on that one space: a ref name can hold other white space
/// (U+00A0), and a line this cannot read must not pass unchecked.
fn pushed_refs(lines: &[String]) -> Result<Vec<PushedRef<'_>>> {
    let mut refs = Vec::new();
    for line in lines.iter().map(|line| line.trim_end_matches(['\n', '\r'])).filter(|line| !line.is_empty()) {
        let fields: Vec<&str> = line.split(' ').collect();
        let &[local, local_oid, remote, remote_oid] = fields.as_slice() else {
            return Err(Error(format!(
                "not pushing: git zippy cannot read this line of the push: {}",
                util::quote(line)
            )));
        };
        refs.push(PushedRef { local, local_oid, remote, remote_oid });
    }
    Ok(refs)
}

/// Before git sends the branch: publish the pushed commits' trees, push the container.
pub fn pre_push(repo: &Repository, remote: &str, lines: &[String]) -> Result<()> {
    if env::var_os(SYNC_ENV).is_some_and(|value| !value.is_empty()) {
        return Ok(());
    }
    let wd = repo.workdir().map_or_else(|| env::current_dir().unwrap_or_default(), Path::to_path_buf);
    setup::add_refspecs(&wd);
    util::best_effort(fold_tracking(repo));
    let refs = pushed_refs(lines)?;
    let private: Vec<&str> = refs
        .iter()
        .filter(|pushed| !is_zero(pushed.local_oid) && is_private_ref(pushed.local))
        .map(|pushed| pushed.local)
        .collect();
    if !private.is_empty() {
        return Err(Error(format!(
            "not pushing: {} belong(s) to this clone and must not be published (git push --mirror sends every ref). \
             Push branches and tags instead: git push {remote} --all && git push {remote} --tags",
            private.join(", "),
            remote = safe_remote(remote)
        )));
    }
    // `remote` must get every parts tree of the commits it is sent, and
    // only those: what this clone holds for other remotes stays here.
    let commits = pushed_commits(repo, remote, &refs)?;
    let needed = trees_to_publish(repo, &commits)?;
    publish(repo, remote, &needed).map(|_| ())
}

/// The commits a push sends, as far as this clone can tell what `remote` has.
fn pushed_commits(repo: &Repository, remote: &str, refs: &[PushedRef]) -> Result<Vec<Oid>> {
    // A tag may point at a tree or a blob: there are no commits to look through.
    let commit_of = |hex: &str| {
        let object = Oid::from_str(hex).ok().and_then(|oid| repo.find_object(oid, None).ok())?;
        Some(object.peel_to_commit().ok()?.id())
    };
    let mut tips = Vec::new();
    let mut hide = Vec::new();
    for pushed in refs {
        if is_zero(pushed.local_oid) || pushed.remote == REF {
            continue;
        }
        let Some(tip) = commit_of(pushed.local_oid) else { continue };
        tips.push(tip);
        if !is_zero(pushed.remote_oid) {
            hide.extend(commit_of(pushed.remote_oid));
        }
    }
    if tips.is_empty() {
        return Ok(tips);
    }
    let mut walk = repo.revwalk()?;
    for tip in tips {
        walk.push(tip)?;
    }
    for old in hide {
        util::best_effort(walk.hide(old));
    }
    // refs/remotes/<remote>/* say what the fetch url has. With a pushurl
    // that names another place they say nothing about where this push
    // goes: every commit sent is looked at, and `publish` skips the
    // trees that place's container already holds.
    let prefix = format!("refs/remotes/{remote}/");
    let known = push_url(remote).is_none();
    for refname in ref_names(repo)? {
        if known
            && refname.starts_with(&prefix)
            && let Some(commit) = commit_at(repo, &refname)
        {
            util::best_effort(walk.hide(commit.id()));
        }
    }
    Ok(walk.collect::<result::Result<_, _>>()?)
}

/// The parts trees these commits name. An error when nobody could check out
/// one of their documents: its pointer cannot be used, or its parts are not here.
fn trees_to_publish(repo: &Repository, commits: &[Oid]) -> Result<Vec<String>> {
    let mut found: Vec<(String, String)> = Vec::new(); // (tree, path), first path wins
    let mut seen: HashSet<String> = HashSet::new();
    let mut unreadable: Vec<String> = Vec::new();
    for id in commits {
        let commit = repo.find_commit(*id)?;
        let (ok, bad) = scan_commit(repo, &commit)?;
        // Text that starts like a pointer at a path zippy does not filter
        // (a test fixture, documentation) is that project's own file.
        unreadable.extend(
            bad.into_iter()
                .filter(|(path, _)| zippy_filtered(repo, path))
                .map(|(path, why)| format!("{} ({why}, commit {:.12})", util::quote(&path), id.to_string())),
        );
        for (path, tree) in ok {
            if seen.insert(tree.clone()) {
                found.push((tree, path));
            }
        }
    }
    if !unreadable.is_empty() {
        return Err(Error(format!(
            "not pushing: these pointers name no usable parts tree, so nobody could check them out: {}",
            unreadable.iter().take(10).cloned().collect::<Vec<_>>().join(", ")
        )));
    }
    found.retain(|(tree_id, path)| is_tree(repo, tree_id) || zippy_filtered(repo, path));
    let missing: Vec<&(String, String)> = found.iter().filter(|(tree_id, _)| !is_tree(repo, tree_id)).collect();
    if !missing.is_empty() {
        return Err(Error(format!(
            "not pushing: these pointers name parts trees this repository does not have, so nobody could check them out: {}",
            missing
                .iter()
                .take(10)
                .map(|(tree_id, path)| format!("{} ({tree_id:.12})", util::quote(path)))
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    Ok(found.into_iter().map(|(tree_id, _)| tree_id).collect())
}

// --- maintenance ---------------------------------------------------------------------

/// The commits of `remote`'s branches, as this clone last saw them.
fn remote_tips(repo: &Repository, remote: &str) -> Result<Vec<Oid>> {
    let prefix = format!("refs/remotes/{remote}/");
    let mut tips = Vec::new();
    for name in ref_names(repo)? {
        if name.starts_with(&prefix)
            && !name.ends_with("/HEAD")
            && let Some(commit) = commit_at(repo, &name)
        {
            tips.push(commit.id());
        }
    }
    Ok(tips)
}

/// Those of the `wanted` parts trees that commits reachable from `tips` name.
fn named_trees(repo: &Repository, tips: &[Oid], wanted: &BTreeSet<String>) -> Result<BTreeSet<String>> {
    let mut found = BTreeSet::new();
    if tips.is_empty() || wanted.is_empty() {
        return Ok(found);
    }
    let mut walk = repo.revwalk()?;
    for oid in tips {
        walk.push(*oid)?;
    }
    for oid in walk {
        let commit = repo.find_commit(oid?)?;
        for (_, tree_id) in pointers_in_commit(repo, &commit)? {
            if wanted.contains(&tree_id) {
                found.insert(tree_id);
            }
        }
        if &found == wanted {
            break;
        }
    }
    Ok(found)
}

/// 'git zippy sync': repair the container of `remote`.
pub fn sync_command(repo: &Repository, remote: &str) -> Result<()> {
    // Look at the remote's container as it is now, then
    // send every parts tree this clone keeps (committed, staged, held, or in
    // another remote's container) that commits on `remote` name and it lacks.
    let (source, track) = push_target(remote);
    fetch_target(repo, &source, &track)
        .map_err(|err| Error(format!("cannot read the parts container of {}: {}", safe_remote(remote), err.0)))?;
    let fresh = Repository::open(repo.path())?;
    util::best_effort(fold_tracking(&fresh));
    let on_remote = lacking_on_remote(&fresh, remote, &track)?;
    let n = publish(&fresh, remote, &on_remote)?;
    if n > 0 {
        log(&format!("{n} parts tree(s) of commits already on {} added to its container", safe_remote(remote)));
    }
    Ok(())
}

/// Drop from refs/zippy/local the trees nothing names any more.
pub fn prune(repo: &Repository) -> Result<(usize, usize)> {
    let pending: BTreeSet<String> = local_trees(repo)?.into_iter().collect();
    if pending.is_empty() {
        return Ok((0, 0));
    }
    let mut tips: BTreeSet<Oid> = BTreeSet::new();
    let mut names = ref_names(repo)?;
    names.push("HEAD".into());
    for name in names {
        if name.starts_with("refs/zippy") {
            continue;
        }
        let Ok(reference) = repo.find_reference(&name) else { continue };
        if let Ok(commit) = reference.peel_to_commit() {
            tips.insert(commit.id());
        }
        tips.extend(logged(repo, repo, &name));
    }
    let mut in_use: BTreeSet<String> = BTreeSet::new();
    for wt in worktree_repos(repo) {
        // other worktrees' HEADs (branches are shared refs, detached HEADs are not)
        if let Ok(commit) = wt.head().and_then(|reference| reference.peel_to_commit()) {
            tips.insert(commit.id());
        }
        tips.extend(logged(repo, &wt, "HEAD"));
        // a pointer that is staged (or left in the index by reset --soft) names its tree
        for entry in wt.index()?.iter() {
            if let BlobKind::Pointer(tree_id) = blob_kind(repo, entry.id, || false)
                && pending.contains(&tree_id)
            {
                in_use.insert(tree_id);
            }
        }
    }
    let starts: Vec<Oid> = tips.into_iter().collect();
    let rest: BTreeSet<String> = pending.difference(&in_use).cloned().collect();
    in_use.extend(named_trees(repo, &starts, &rest)?);
    // A tree that was not in the snapshot came from a commit made meanwhile: keep it.
    let keep = |oid: &str| in_use.contains(oid) || !pending.contains(oid);
    let kept = update_local(repo, &[], Some(&keep), "zippy local: prune")?;
    Ok((kept, pending.iter().filter(|tree_id| !in_use.contains(*tree_id)).count()))
}

/// What verify says below its list when parts are missing on a remote.
const NOT_PUBLISHED_HELP: &str = "
NOT PUBLISHED: the commit is on a branch of the named remote, but that
remote's parts container (as last fetched or pushed here) lacks these parts;
this clone has them. Nobody who clones from that remote can check these
documents out. Likely causes: the branch was pushed without zippy's pre-push
hook ('git push --no-verify', hooks turned off with core.hooksPath, a tool
that does not run hooks), or the push of the container failed.
To fix it, run in this clone, for each remote named:
    git zippy sync <remote>
It publishes the parts of commits that are already on the remote. Then run
'git zippy verify' again. Other clones that failed to check these documents
out: 'git fetch', then 'git zippy checkout'.";

/// What verify says below its list when documents are stored whole.
const PLAIN_HELP: &str = "
PLAIN DOCUMENT: these files have filter=zippy, but the commit holds the
document itself (added where zippy was not installed, uploaded through a web
interface, or older than zippy in this repository). Nothing is wrong: they
check out as they are and stay that way until someone changes them; the
changed version is then stored unpacked like any other. To store them
unpacked now: git zippy convert [PATH...], then commit.";

/// Every pointer at `rev` has its parts tree, kept from gc.
pub fn verify(repo: &Repository, rev: &str) -> Result<i32> {
    let commit = repo.revparse_single(rev)?.peel_to_commit()?;
    let tree = commit.tree()?;
    let pubd = Published::load(repo)?;
    let local = commit_at(repo, LOCAL);
    let local_tree = tree_of(local.as_ref())?;
    let staged: HashSet<String> = staged_entries(repo)?.into_values().collect();
    let kept_here = |tree_id: &str| contains(local_tree.as_ref(), tree_id) || staged.contains(tree_id);
    // The remotes whose branches hold the commit: each must have the parts in
    // its own container (as last fetched or pushed), not merely some remote.
    let mut on_remotes: Vec<(String, Option<Tree>)> = Vec::new();
    for name in repo.remotes()?.iter().flatten() {
        let holds = |oid: &Oid| *oid == commit.id() || repo.graph_descendant_of(*oid, commit.id()).unwrap_or(false);
        if remote_tips(repo, name)?.iter().any(holds) {
            on_remotes.push((name.to_owned(), tree_at(repo, &tracking_ref(name))));
        }
    }
    let pushed = !on_remotes.is_empty();
    let (mut bad, mut ok, mut unpublished, mut not_published) = (0, 0, 0, 0);
    let mut found = Found::default();
    pointers_at(repo, &tree, "", &mut found)?;
    // Text that starts like a pointer at a path zippy does not filter is the
    // project's own file (a test fixture, documentation), unless it works.
    let before = found.pointers.len() + found.unreadable.len();
    found.unreadable.retain(|(path, _)| zippy_filtered(repo, path));
    found.pointers.retain(|(path, tree_id)| is_tree(repo, tree_id) || zippy_filtered(repo, path));
    let total = found.pointers.len() + found.unreadable.len();
    let ignored = before - total;
    let mut out = String::new();
    // a file name is the repository's text: one line each, control characters visible
    let shown = Found {
        pointers: found
            .pointers
            .into_iter()
            .map(|(path, tree_id)| (util::quote(&path).into_owned(), tree_id))
            .collect(),
        unreadable: found.unreadable.into_iter().map(|(path, why)| (util::quote(&path).into_owned(), why)).collect(),
        plain: found.plain.iter().map(|path| util::quote(path).into_owned()).collect(),
    };
    for (path, why) in &shown.unreadable {
        util::best_effort(writeln!(out, "UNREADABLE POINTER  {path}  {why}"));
        bad += 1;
    }
    if shown.unreadable.iter().any(|(_, why)| why.contains(pointer::OTHER_FORMAT)) {
        util::best_effort(writeln!(out, "  {}", pointer::OTHER_FORMAT_HINT));
    }
    for path in &shown.plain {
        util::best_effort(writeln!(
            out,
            "PLAIN DOCUMENT  {path}  (committed as the document itself; stored whole until it changes)"
        ));
    }
    for (path, tree_id) in shown.pointers {
        let lacking: Vec<&str> = on_remotes
            .iter()
            .filter(|(_, container)| !contains(container.as_ref(), &tree_id))
            .map(|(n, _)| n.as_str())
            .collect();
        if !exists(repo, &tree_id) {
            util::best_effort(writeln!(out, "MISSING OBJECT  {path}  {tree_id}"));
            bad += 1;
        } else if !is_tree(repo, &tree_id) {
            util::best_effort(writeln!(out, "NOT A TREE  {path}  {tree_id}"));
            bad += 1;
        } else if (pushed && lacking.is_empty()) || (!pushed && pubd.has(&tree_id)) {
            ok += 1;
        } else if !pushed && kept_here(&tree_id) {
            unpublished += 1;
            ok += 1;
        } else if pubd.has(&tree_id) || kept_here(&tree_id) {
            util::best_effort(writeln!(
                out,
                "NOT PUBLISHED  {path}  {tree_id}  (not in the container of: {})",
                lacking.join(", ")
            ));
            not_published += 1;
            bad += 1;
        } else {
            util::best_effort(writeln!(out, "NOT IN CONTAINER  {path}  {tree_id}"));
            bad += 1;
        }
    }
    let note = if unpublished > 0 { format!(", {unpublished} not pushed yet ({LOCAL})") } else { String::new() };
    let plain = if shown.plain.is_empty() {
        String::new()
    } else {
        format!("; {} document(s) stored whole", shown.plain.len())
    };
    let other = if ignored > 0 {
        format!("; {ignored} file(s) that only look like pointers ignored (no filter=zippy)")
    } else {
        String::new()
    };
    util::best_effort(writeln!(out, "{total} pointer(s) at {rev}: {ok} ok{note}, {bad} problem(s){plain}{other}"));
    if not_published > 0 {
        out.push_str(NOT_PUBLISHED_HELP);
        out.push('\n');
    }
    if !shown.plain.is_empty() {
        out.push_str(PLAIN_HELP);
        out.push('\n');
    }
    print!("{out}");
    Ok(i32::from(bad > 0))
}

#[cfg(test)]
mod tests;
