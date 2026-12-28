//! refs/zippy/parts (published), refs/zippy/local
//! (committed here, not published), refs/zippy/staged (cleaned, not
//! committed); the hooks, sync, prune and verify.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;
use std::process::{Command, Output};

use git2::{Commit, ObjectType, Oid, Repository, Signature, Tree};

use crate::pointer::tree_of_pointer;
use crate::util::{Error, Result};

pub const REF: &str = "refs/zippy/parts";
pub const LOCAL: &str = "refs/zippy/local";
pub const STAGED: &str = "refs/zippy/staged";
const ZERO_OID: &str = "0000000000000000000000000000000000000000";
pub const SYNC_ENV: &str = "ZIPPY_PARTS_SYNC";
const PUSH_ATTEMPTS: usize = 3;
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
    let nanos =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    let jitter = (nanos ^ std::process::id().wrapping_mul(2_654_435_761)) % 1000;
    let base = (1u64 << n.min(6)).min(50) * 1000;
    std::thread::sleep(std::time::Duration::from_micros(base + jitter as u64 * 10));
}
const MODE_TREE: i32 = 0o040000;

pub fn log(msg: &str) {
    eprintln!("[zippy] {msg}");
}

pub fn key_path(oid: &str) -> String {
    format!("{}/{}/{}", &oid[..2], &oid[2..4], oid)
}

fn sha1_hex(data: &[u8]) -> String {
    // git2 hashes blobs with a header; this is plain SHA-1 for a ref name.
    let mut h = Sha1::new();
    h.update(data);
    crate::util::hex(&h.finalize())
}

/// Minimal SHA-1 (for tracking_ref's stable names of bare URLs only).
struct Sha1 {
    h: [u32; 5],
    buf: Vec<u8>,
    len: u64,
}

impl Sha1 {
    fn new() -> Self {
        Sha1 { h: [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0], buf: Vec::new(), len: 0 }
    }
    fn update(&mut self, d: &[u8]) {
        self.buf.extend_from_slice(d);
        self.len += d.len() as u64;
    }
    fn finalize(mut self) -> [u8; 20] {
        let bits = self.len * 8;
        self.buf.push(0x80);
        while self.buf.len() % 64 != 56 {
            self.buf.push(0);
        }
        self.buf.extend_from_slice(&bits.to_be_bytes());
        for block in self.buf.chunks(64) {
            let mut w = [0u32; 80];
            for i in 0..16 {
                w[i] = u32::from_be_bytes([block[4 * i], block[4 * i + 1], block[4 * i + 2], block[4 * i + 3]]);
            }
            for i in 16..80 {
                w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
            }
            let [mut a, mut b, mut c, mut d, mut e] = self.h;
            for (i, wi) in w.iter().enumerate() {
                let (f, k) = match i {
                    0..=19 => ((b & c) | (!b & d), 0x5A827999),
                    20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                    40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                    _ => (b ^ c ^ d, 0xCA62C1D6),
                };
                let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
                e = d;
                d = c;
                c = b.rotate_left(30);
                b = a;
                a = t;
            }
            for (h, v) in self.h.iter_mut().zip([a, b, c, d, e]) {
                *h = h.wrapping_add(v);
            }
        }
        let mut out = [0u8; 20];
        for (i, h) in self.h.iter().enumerate() {
            out[4 * i..4 * i + 4].copy_from_slice(&h.to_be_bytes());
        }
        out
    }
}

pub fn tracking_ref(remote: &str) -> String {
    let ok = !remote.is_empty() && remote.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    let r = if ok { remote.to_string() } else { format!("url-{}", &sha1_hex(remote.as_bytes())[..12]) };
    format!("refs/zippy-remotes/{r}/parts")
}

pub fn commit_at<'r>(repo: &'r Repository, name: &str) -> Option<Commit<'r>> {
    repo.find_reference(name).ok()?.peel_to_commit().ok()
}

fn tree_at<'r>(repo: &'r Repository, name: &str) -> Option<Tree<'r>> {
    commit_at(repo, name)?.tree().ok()
}

/// Whether the container holds the parts tree `oid`: an entry at its place
/// that is that very tree. A container comes from a remote, and an entry
/// with the right name and another object behind it proves nothing.
pub fn contains(tree: Option<&Tree>, oid: &str) -> bool {
    let (Some(t), true, Ok(want)) = (tree, is_oid(oid), Oid::from_str(oid)) else { return false };
    t.get_path(Path::new(&key_path(oid))).is_ok_and(|e| e.filemode() == MODE_TREE && e.id() == want)
}

fn signature(repo: &Repository) -> Result<Signature<'static>> {
    match repo.signature() {
        Ok(s) => Ok(s.to_owned()),
        Err(_) => Ok(Signature::now("git-zippy", "git-zippy@localhost")?),
    }
}

pub fn exists(repo: &Repository, oid: &str) -> bool {
    match (Oid::from_str(oid), repo.odb()) {
        (Ok(o), Ok(odb)) => odb.exists(o),
        _ => false,
    }
}

fn sub<'r>(repo: &'r Repository, t: Option<&Tree>, name: &str) -> Option<Tree<'r>> {
    let e = t?.get_name(name)?;
    repo.find_tree(e.id()).ok()
}

/// `base` plus every tree in `oids`; None when all are there already.
pub fn with_trees(repo: &Repository, base: Option<&Tree>, oids: &[String]) -> Result<Option<Oid>> {
    let mut groups: BTreeMap<String, BTreeMap<String, Vec<String>>> = BTreeMap::new();
    let set: BTreeSet<&String> = oids.iter().filter(|o| is_oid(o)).collect();
    for oid in set {
        if !contains(base, oid) {
            groups.entry(oid[..2].to_string()).or_default().entry(oid[2..4].to_string()).or_default().push(oid.clone());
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

fn hex2(s: &str) -> bool {
    s.len() == 2 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The sound leaves of the trees at a container's third level, each tree
/// read once. A container comes from a remote, which can list one small
/// tree at all 65,536 places: read at each, three objects cost billions of
/// entry visits. A leaf is sound at one place only (its own name says
/// which), so one reading serves every place the tree is listed at.
#[derive(Default)]
struct Leaves(std::collections::HashMap<Oid, std::collections::HashMap<String, Vec<String>>>);

impl Leaves {
    fn at(&mut self, repo: &Repository, cd: Oid, ab: &str, cdn: &str) -> &[String] {
        let by_place = self.0.entry(cd).or_insert_with(|| {
            let mut m: std::collections::HashMap<String, Vec<String>> = Default::default();
            if let Ok(t) = repo.find_tree(cd) {
                for leaf in t.iter() {
                    if let Some(n) = leaf.name().filter(|n| is_oid(n) && sound_leaf(n, &n[..2], &n[2..4], &leaf)) {
                        m.entry(n[..4].to_string()).or_default().push(n.to_string());
                    }
                }
            }
            m
        });
        by_place.get(&format!("{ab}{cdn}")).map(Vec::as_slice).unwrap_or(&[])
    }
}

/// `a` plus every sound entry of `b` that it lacks; None when there is none.
fn merged(repo: &Repository, a: Option<&Tree>, b: &Tree) -> Result<Option<Oid>> {
    if a.is_some_and(|a| a.id() == b.id()) {
        return Ok(None);
    }
    let mut add: Vec<String> = Vec::new();
    let mut read = Leaves::default();
    for ab in b.iter() {
        let Some(abn) = ab.name().filter(|n| hex2(n)) else { continue };
        let mine_ab = a.and_then(|a| a.get_name(abn));
        if ab.filemode() != MODE_TREE || mine_ab.as_ref().is_some_and(|e| e.id() == ab.id()) {
            continue;
        }
        let Ok(ab_t) = repo.find_tree(ab.id()) else { continue };
        let mine_ab_t = mine_ab.and_then(|e| repo.find_tree(e.id()).ok());
        for cd in ab_t.iter() {
            let Some(cdn) = cd.name().filter(|n| hex2(n)) else { continue };
            let mine_cd = mine_ab_t.as_ref().and_then(|t| t.get_name(cdn));
            if cd.filemode() != MODE_TREE || mine_cd.as_ref().is_some_and(|e| e.id() == cd.id()) {
                continue;
            }
            let mine_cd_t = mine_cd.and_then(|e| repo.find_tree(e.id()).ok());
            for n in read.at(repo, cd.id(), abn, cdn) {
                if contains(mine_cd_t.as_ref().and(a), n) || !is_tree(repo, n) {
                    continue;
                }
                add.push(n.clone());
            }
        }
    }
    with_trees(repo, a, &add)
}

fn sound_leaf(name: &str, ab: &str, cd: &str, leaf: &git2::TreeEntry) -> bool {
    is_oid(name)
        && name.starts_with(ab)
        && &name[2..4] == cd
        && leaf.filemode() == MODE_TREE
        && Oid::from_str(name).is_ok_and(|o| o == leaf.id())
}

fn git(args: &[&str], env: &[(&str, &str)]) -> Result<Output> {
    let mut c = Command::new("git");
    c.args(args);
    // what git says decides what happens next ("couldn't find remote ref",
    // "non-fast-forward"): not in the user's language
    c.env("LANGUAGE", "C").env("LC_MESSAGES", "C");
    for (k, v) in env {
        c.env(k, v);
    }
    Ok(c.output()?)
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// Move `refname` from `old` to `new` only if it still is `old`.
fn cas(repo: &Repository, refname: &str, new: Option<&str>, old: Option<&str>) -> bool {
    let gd = repo.path().to_string_lossy().into_owned();
    let mut args = vec!["--git-dir", &gd, "update-ref", "-m", "git-zippy"];
    let old_s = old.unwrap_or(ZERO_OID).to_string();
    match new {
        None => args.extend(["-d", refname, old.unwrap_or("")]),
        Some(n) => args.extend([refname, n, &old_s]),
    }
    git(&args, &[]).map(|o| o.status.success()).unwrap_or(false)
}

pub fn leaves(repo: &Repository, tree: Option<&Tree>) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let Some(tree) = tree else { return Ok(out) };
    let mut read = Leaves::default();
    for ab in tree.iter() {
        let (Some(abn), Ok(ab_t)) = (ab.name().filter(|n| hex2(n)), repo.find_tree(ab.id())) else { continue };
        for cd in ab_t.iter() {
            let Some(cdn) = cd.name().filter(|n| hex2(n) && cd.filemode() == MODE_TREE) else { continue };
            out.extend_from_slice(read.at(repo, cd.id(), abn, cdn));
        }
    }
    Ok(out)
}

pub fn local_trees(repo: &Repository) -> Result<Vec<String>> {
    match commit_at(repo, LOCAL) {
        Some(c) => leaves(repo, Some(&c.tree()?)),
        None => Ok(Vec::new()),
    }
}

/// The trees of refs/zippy/parts and the fetched remote containers: what
/// verify counts as present somewhere.
struct Published<'r> {
    trees: Vec<Tree<'r>>,
}

impl<'r> Published<'r> {
    fn load(repo: &'r Repository) -> Result<Self> {
        let mut trees = Vec::new();
        if let Some(c) = commit_at(repo, REF) {
            trees.push(c.tree()?);
        }
        for c in tracking_commits(repo)? {
            trees.push(c.tree()?);
        }
        Ok(Published { trees })
    }
    /// Only refs/zippy/parts: the hold this clone owns. A remote can replace
    /// its container, and the ref that tracks it, at any fetch; a tree leaves
    /// refs/zippy/local and refs/zippy/staged only for a ref no remote moves.
    fn held(repo: &'r Repository) -> Result<Self> {
        Ok(Published { trees: tree_at(repo, REF).into_iter().collect() })
    }
    fn has(&self, oid: &str) -> bool {
        self.trees.iter().any(|t| contains(Some(t), oid))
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
    let add: Vec<String> = add.iter().filter(|o| is_oid(o) && is_tree(repo, o)).cloned().collect();
    for attempt in 0..REF_ATTEMPTS {
        backoff(attempt);
        let cur = commit_at(repo, LOCAL);
        let have: BTreeSet<String> = match &cur {
            Some(c) => leaves(repo, Some(&c.tree()?))?.into_iter().collect(),
            None => BTreeSet::new(),
        };
        let pubd = Published::held(repo)?;
        let want: BTreeSet<String> =
            have.iter().chain(add.iter()).filter(|o| !pubd.has(o) && keep.is_none_or(|k| k(o))).cloned().collect();
        if want == have && cur.is_some() {
            return Ok(want.len());
        }
        let old = cur.as_ref().map(|c| c.id().to_string());
        if want.is_empty() {
            if cur.is_none() || cas(repo, LOCAL, None, old.as_deref()) {
                return Ok(0);
            }
            continue;
        }
        let v: Vec<String> = want.iter().cloned().collect();
        let tree = repo.find_tree(with_trees(repo, None, &v)?.unwrap())?;
        let sig = signature(repo)?;
        let commit = repo.commit(None, &sig, &sig, &format!("{message}\n"), &tree, &[])?;
        if cas(repo, LOCAL, Some(&commit.to_string()), old.as_deref()) {
            return Ok(want.len());
        }
    }
    Err(Error(format!("could not update {LOCAL}: it kept changing")))
}

/// refs/zippy/staged as {pointer blob oid: parts tree oid}.
fn staged_entries(repo: &Repository) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    let Some(c) = commit_at(repo, STAGED) else { return Ok(out) };
    let tree = c.tree()?;
    for ab in tree.iter() {
        for cd in repo.find_tree(ab.id())?.iter() {
            for leaf in repo.find_tree(cd.id())?.iter() {
                out.insert(leaf.name().unwrap_or_default().to_string(), leaf.id().to_string());
            }
        }
    }
    Ok(out)
}

/// (pointer blob, parts tree) pairs by the first two pairs of hex digits.
type FanOut<'a> = BTreeMap<&'a str, BTreeMap<&'a str, Vec<(&'a String, &'a String)>>>;

fn staged_tree(repo: &Repository, entries: &BTreeMap<String, String>, base: Option<&Tree>) -> Result<Oid> {
    let mut groups: FanOut = BTreeMap::new();
    for (p, t) in entries {
        groups.entry(&p[..2]).or_default().entry(&p[2..4]).or_default().push((p, t));
    }
    let mut root = repo.treebuilder(base)?;
    for (ab, cds) in groups {
        let ab_tree = sub(repo, base, ab);
        let mut ab_b = repo.treebuilder(ab_tree.as_ref())?;
        for (cd, items) in cds {
            let cd_tree = sub(repo, ab_tree.as_ref(), cd);
            let mut cd_b = repo.treebuilder(cd_tree.as_ref())?;
            for (p, t) in items {
                cd_b.insert(p, Oid::from_str(t)?, MODE_TREE)?;
            }
            ab_b.insert(cd, cd_b.write()?, MODE_TREE)?;
        }
        root.insert(ab, ab_b.write()?, MODE_TREE)?;
    }
    Ok(root.write()?)
}

/// Add (pointer blob oid, parts tree oid) pairs clean just wrote.
pub fn record_staged(repo: &Repository, pairs: &[(String, String)]) -> Result<usize> {
    let pairs: BTreeMap<String, String> = pairs.iter().cloned().collect();
    for attempt in 0..REF_ATTEMPTS {
        backoff(attempt);
        let cur = commit_at(repo, STAGED);
        let base = match &cur {
            Some(c) => Some(c.tree()?),
            None => None,
        };
        let new: BTreeMap<String, String> = pairs
            .iter()
            .filter(|(p, t)| exists(repo, t) && !contains(base.as_ref(), p))
            .map(|(p, t)| (p.clone(), t.clone()))
            .collect();
        if new.is_empty() {
            return Ok(0);
        }
        let sig = signature(repo)?;
        let tree = repo.find_tree(staged_tree(repo, &new, base.as_ref())?)?;
        let commit = repo.commit(None, &sig, &sig, "zippy staged: clean\n", &tree, &[])?;
        let old = cur.as_ref().map(|c| c.id().to_string());
        if cas(repo, STAGED, Some(&commit.to_string()), old.as_deref()) {
            return Ok(new.len());
        }
    }
    Err(Error(format!("could not update {STAGED}: it kept changing")))
}

/// Blob oids of the pointers the index (every stage) and the stashes hold.
fn uncommitted_pointers(repo: &Repository) -> Result<HashSet<String>> {
    let mut found = HashSet::new();
    let mut index = repo.index()?;
    index.read(true)?;
    for e in index.iter() {
        found.insert(e.id.to_string());
    }
    let mut commits: Vec<Commit> = match repo.reflog("refs/stash") {
        Ok(log) => log.iter().filter_map(|e| repo.find_commit(e.id_new()).ok()).collect(),
        Err(_) => Vec::new(),
    };
    // refs/zippy/staged is shared by every worktree of the repository: what
    // another worktree has staged, or a rebase/merge/pull has put aside with
    // --autostash (a stash commit named only by a file), is uncommitted too.
    for wt in worktree_repos(repo) {
        if wt.path() != repo.path()
            && let Ok(mut index) = wt.index()
        {
            let _ = index.read(false);
            for e in index.iter() {
                found.insert(e.id.to_string());
            }
        }
        for file in ["rebase-merge/autostash", "rebase-apply/autostash", "MERGE_AUTOSTASH"] {
            if let Ok(text) = std::fs::read_to_string(wt.path().join(file))
                && let Ok(oid) = Oid::from_str(text.trim())
                && let Ok(c) = repo.find_commit(oid)
            {
                commits.push(c);
            }
        }
    }
    for w in commits {
        let Ok(base) = w.parent(0) else { continue };
        let base_tree = base.tree()?;
        let mut cs = vec![w.clone()];
        cs.extend(w.parents().skip(1));
        for c in cs {
            let diff = repo.diff_tree_to_tree(Some(&base_tree), Some(&c.tree()?), None)?;
            for d in diff.deltas() {
                found.insert(d.new_file().id().to_string());
            }
        }
    }
    Ok(found)
}

/// This repository as seen from each of its worktrees (the main one and the
/// linked ones): each has its own index, HEAD and rebase state. `repo`
/// itself when the others cannot be opened.
fn worktree_repos(repo: &Repository) -> Vec<Repository> {
    let mut out = Vec::new();
    let Ok(main) = Repository::open(repo.commondir()) else {
        return Repository::open(repo.path()).into_iter().collect();
    };
    if let Ok(names) = main.worktrees() {
        for name in names.iter().flatten() {
            if let Ok(wt) = main.find_worktree(name)
                && let Ok(r) = Repository::open_from_worktree(&wt)
            {
                out.push(r);
            }
        }
    }
    out.insert(0, main);
    if !out.iter().any(|r| r.path() == repo.path())
        && let Ok(r) = Repository::open(repo.path())
    {
        out.push(r);
    }
    out
}

/// Rebuild refs/zippy/staged with the entries still uncommitted.
pub fn tidy_staged(repo: &Repository) -> Result<usize> {
    for attempt in 0..REF_ATTEMPTS {
        backoff(attempt);
        let Some(cur) = commit_at(repo, STAGED) else { return Ok(0) };
        let entries = staged_entries(repo)?;
        let local = commit_at(repo, LOCAL);
        let local_tree = match &local {
            Some(c) => Some(c.tree()?),
            None => None,
        };
        let pubd = Published::held(repo)?;
        let mut keep: BTreeMap<String, String> = entries
            .iter()
            .filter(|(_, t)| !contains(local_tree.as_ref(), t) && !pubd.has(t))
            .map(|(p, t)| (p.clone(), t.clone()))
            .collect();
        if !keep.is_empty() {
            let held = uncommitted_pointers(repo)?;
            keep.retain(|p, _| held.contains(p));
        }
        if keep == entries {
            return Ok(keep.len());
        }
        let old = cur.id().to_string();
        if keep.is_empty() {
            if cas(repo, STAGED, None, Some(&old)) {
                return Ok(0);
            }
            continue;
        }
        let sig = signature(repo)?;
        let tree = repo.find_tree(staged_tree(repo, &keep, None)?)?;
        let commit = repo.commit(None, &sig, &sig, "zippy staged: after commit\n", &tree, &[])?;
        if cas(repo, STAGED, Some(&commit.to_string()), Some(&old)) {
            return Ok(keep.len());
        }
    }
    Err(Error(format!("could not update {STAGED}: it kept changing")))
}

fn ref_names(repo: &Repository) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for r in repo.references()? {
        let r = r?;
        if let Some(n) = r.name() {
            out.push(n.to_string());
        }
    }
    Ok(out)
}

/// Remote containers fetched into refs/zippy-remotes/*/parts, origin first.
fn tracking_commits(repo: &Repository) -> Result<Vec<Commit<'_>>> {
    let origin = tracking_ref("origin");
    let mut refs: Vec<String> = ref_names(repo)?
        .into_iter()
        .filter(|r| r.starts_with("refs/zippy-remotes/") && r.ends_with("/parts"))
        .collect();
    refs.sort_by(|a, b| ((*a != origin), a).cmp(&((*b != origin), b)));
    Ok(refs.iter().filter_map(|r| commit_at(repo, r)).collect())
}

/// Add parts trees to refs/zippy/parts, this clone's own hold on every
/// parts tree it has published or seen in a remote's container; how many
/// were new. The ref is never pushed: each remote gets a container built
/// for it (`publish`).
pub fn hold(repo: &Repository, oids: &[String]) -> Result<usize> {
    for oid in oids {
        let o = Oid::from_str(oid).map_err(|_| Error(format!("parts tree {oid} is not in this repository")))?;
        let obj =
            repo.find_object(o, None).map_err(|_| Error(format!("parts tree {oid} is not in this repository")))?;
        if obj.kind() != Some(ObjectType::Tree) {
            return Err(Error(format!(
                "{oid} is a {}, not a parts tree",
                obj.kind().map(|k| k.str()).unwrap_or("object")
            )));
        }
    }
    for attempt in 0..REF_ATTEMPTS {
        backoff(attempt);
        let current = commit_at(repo, REF);
        let base = match &current {
            Some(h) => Some(h.tree()?),
            None => None,
        };
        let Some(new_tree) = with_trees(repo, base.as_ref(), oids)? else { return Ok(0) };
        let uniq: BTreeSet<&String> = oids.iter().collect();
        let n = uniq.iter().filter(|o| !contains(base.as_ref(), o)).count();
        if set_held(repo, current.as_ref(), new_tree)? {
            return Ok(n);
        }
    }
    Err(Error(format!("could not update {REF}: it kept changing")))
}

/// Move refs/zippy/parts to a commit of `tree` on top of `current`.
fn set_held(repo: &Repository, current: Option<&Commit>, tree: Oid) -> Result<bool> {
    let sig = signature(repo)?;
    let tree = repo.find_tree(tree)?;
    let parents: Vec<&Commit> = current.into_iter().collect();
    let commit = repo.commit(None, &sig, &sig, "zippy parts\n", &tree, &parents)?;
    let old = current.map(|c| c.id().to_string());
    Ok(cas(repo, REF, Some(&commit.to_string()), old.as_deref()))
}

fn tracking_tips(repo: &Repository) -> Result<Vec<(String, Oid)>> {
    let mut refs: Vec<String> = repo
        .references_glob("refs/zippy-remotes/*/parts")?
        .filter_map(|r| r.ok().and_then(|r| r.name().map(str::to_string)))
        .collect();
    refs.sort();
    Ok(refs.into_iter().filter_map(|r| commit_at(repo, &r).map(|c| (r, c.id()))).collect())
}

/// Past values of one tracking ref folded at a time (the newest ones; a
/// line is written per fetch that moved the container).
const MAX_PAST_TIPS: usize = 4096;

/// Copy what the fetched remote containers hold into refs/zippy/parts. A
/// remote can replace its container with a smaller one, and the next fetch
/// then moves the ref that tracks it; the versions this clone was sent stay
/// held here. Runs where zippy runs anyway (hooks, sync, before its own
/// fetches) and does nothing when no tracking ref moved since the last time.
/// An empty ref log for a tracking ref, when it has none.
fn keep_log(repo: &Repository, name: &str) {
    if name.is_empty() || name.contains("..") {
        return;
    }
    let log = repo.commondir().join("logs").join(name);
    if !log.exists() {
        let _ = std::fs::create_dir_all(log.parent().unwrap())
            .and_then(|_| std::fs::OpenOptions::new().create(true).append(true).open(&log));
    }
}

pub fn fold_tracking(repo: &Repository) -> Result<()> {
    let tips = tracking_tips(repo)?;
    if tips.is_empty() {
        return Ok(());
    }
    let state: String = tips.iter().map(|(r, o)| format!("{r} {o}\n")).collect();
    let file = repo.commondir().join("zippy").join("folded");
    // A plain 'git fetch' moves a tracking ref without zippy running, and
    // two of them in a row would leave the container in between unheld. Set
    // up keeps a ref log for these refs (setup::add_refspecs): every
    // container the ref has named since the last fold is folded.
    let logs: Vec<std::path::PathBuf> = tips
        .iter()
        .map(|(r, _)| repo.commondir().join("logs").join(r))
        .filter(|p| p.metadata().is_ok_and(|m| m.len() > 0))
        .collect();
    // armed again for a tracking ref that has no log (a new remote, a ref
    // deleted and fetched again)
    for (r, _) in &tips {
        keep_log(repo, r);
    }
    let mut tips = tips;
    let mut read: Vec<String> = Vec::new();
    for log in &logs {
        let text = std::fs::read_to_string(log).unwrap_or_default();
        read.push(text.clone());
        for line in text.lines().rev().take(MAX_PAST_TIPS) {
            let past = line.split(' ').nth(1).and_then(|o| Oid::from_str(o).ok());
            if let Some(o) = past.filter(|o| !o.is_zero() && !tips.iter().any(|(_, t)| t == o)) {
                tips.push((String::new(), o));
            }
        }
    }
    if logs.is_empty() && std::fs::read_to_string(&file).is_ok_and(|t| t == state) {
        return Ok(());
    }
    for attempt in 0..REF_ATTEMPTS {
        backoff(attempt);
        let current = commit_at(repo, REF);
        let mut acc = match &current {
            Some(c) => Some(c.tree()?),
            None => None,
        };
        let mut changed = false;
        for (_, tip) in &tips {
            // a past value may be a tag of a container
            let Ok(theirs) = repo.find_object(*tip, None).and_then(|o| o.peel_to_commit()).and_then(|c| c.tree())
            else {
                continue;
            };
            if let Some(id) = merged(repo, acc.as_ref(), &theirs)? {
                acc = Some(repo.find_tree(id)?);
                changed = true;
            }
        }
        if !changed || set_held(repo, current.as_ref(), acc.unwrap().id())? {
            let _ = std::fs::create_dir_all(file.parent().unwrap()).and_then(|_| std::fs::write(&file, &state));
            for (log, was) in logs.iter().zip(&read) {
                // emptied, not removed: git logs a ref outside refs/heads and
                // refs/remotes only while its log file exists. Not emptied
                // when a fetch added a line meanwhile: folded next time.
                if std::fs::read_to_string(log).is_ok_and(|now| &now == was) {
                    let _ = std::fs::OpenOptions::new().write(true).truncate(true).open(log);
                }
            }
            return Ok(());
        }
    }
    Err(Error(format!("could not update {REF}: it kept changing")))
}

/// Fetch the remote containers when a parts tree is missing; true if it is
/// there afterwards.
static FETCHED: std::sync::Mutex<BTreeSet<String>> = std::sync::Mutex::new(BTreeSet::new());

/// Set by the single-file smudge filter, which is one process per document:
/// "once per process" limits nothing there, so a fetch that did not bring
/// the tree is remembered in a file for a few seconds, and a checkout of
/// many documents with missing parts fetches every few seconds, not once
/// per document. 'git zippy checkout' always fetches (ZIPPY_FETCH_NOW).
pub static ONE_DOCUMENT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub const FETCH_NOW_ENV: &str = "ZIPPY_FETCH_NOW";
const FETCH_PAUSE: std::time::Duration = std::time::Duration::from_secs(5);

fn fetch_note(repo: &Repository) -> std::path::PathBuf {
    repo.commondir().join("zippy").join("fetched")
}

fn fetched_just_now(repo: &Repository) -> bool {
    ONE_DOCUMENT.load(std::sync::atomic::Ordering::Relaxed)
        && std::env::var_os(FETCH_NOW_ENV).is_none()
        && std::fs::symlink_metadata(fetch_note(repo))
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().is_ok_and(|e| e < FETCH_PAUSE))
}

pub fn fetch_for_tree(repo: &Repository, oid: &str) -> bool {
    if fetched_just_now(repo) {
        return false;
    }
    let found = fetch_for_tree_now(repo, oid);
    if !found && ONE_DOCUMENT.load(std::sync::atomic::Ordering::Relaxed) {
        let note = fetch_note(repo);
        let _ = std::fs::create_dir_all(note.parent().unwrap()).and_then(|_| std::fs::write(&note, b""));
    }
    found
}

fn fetch_for_tree_now(repo: &Repository, oid: &str) -> bool {
    let mut remotes = Vec::new();
    if let Ok(names) = repo.remotes() {
        for name in names.iter().flatten() {
            if let Ok(r) = repo.find_remote(name)
                && let Ok(specs) = r.fetch_refspecs()
                && specs.iter().flatten().any(|s| s.contains(REF))
            {
                remotes.push(name.to_string());
            }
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
        if !FETCHED.lock().unwrap().insert(name.clone()) {
            if Repository::open(&gd).map(|r| exists(&r, oid)).unwrap_or(false) {
                return true;
            }
            continue;
        }
        let spec = format!("+{REF}:{}", tracking_ref(&name));
        // the fetch may replace the tracking ref: keep what it holds now
        let _ = fold_tracking(repo);
        match git(&["fetch", "--quiet", "--no-tags", &name, &spec], &[]) {
            Ok(o) if !o.status.success() => {
                let e = text(&o.stderr);
                log(&format!("fetching {REF} from {name} failed: {}", e.trim().chars().take(200).collect::<String>()))
            }
            Err(e) => log(&format!("fetching {REF} from {name} failed: {e}")),
            _ => {}
        }
        if let Ok(fresh) = Repository::open(&gd)
            && exists(&fresh, oid)
        {
            log(&format!("parts tree {} fetched with the {name} container", &oid[..12.min(oid.len())]));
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
    Other,
}

fn is_oid(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn blob_kind(repo: &Repository, id: Oid, maybe_big: impl FnOnce() -> bool) -> BlobKind {
    let Ok(odb) = repo.odb() else { return BlobKind::Other };
    let Ok((size, kind)) = odb.read_header(id) else { return BlobKind::Other };
    if kind != ObjectType::Blob {
        return BlobKind::Other;
    }
    if size > crate::MAX_POINTER_BYTES {
        // Too large to be a pointer this extension reads. Only a file zippy
        // filters is opened to see whether it was meant as one.
        return if maybe_big() && repo.find_blob(id).is_ok_and(|b| crate::pointer::is_pointer(b.content())) {
            BlobKind::Unreadable(format!("larger than {} bytes", crate::MAX_POINTER_BYTES))
        } else {
            BlobKind::Other
        };
    }
    let Ok(obj) = odb.read(id) else { return BlobKind::Other };
    if !crate::pointer::is_pointer(obj.data()) {
        return BlobKind::Other;
    }
    match tree_of_pointer(obj.data()) {
        Some(t) if is_oid(&t) => BlobKind::Pointer(t.to_ascii_lowercase()),
        Some(t) => BlobKind::Unreadable(format!("bad TREE {}", crate::pointer::py_repr(&t))),
        None => BlobKind::Unreadable("no TREE line".into()),
    }
}

/// Why this build cannot read the pointer's PROFILE line, if it cannot: a
/// name instead of a description (a pointer from before format 1.0 was
/// final). For verify; the full parse happens at checkout.
fn profile_problem(repo: &Repository, id: Oid) -> Option<String> {
    let blob = repo.find_blob(id).ok()?;
    let line = blob.content().split(|&b| b == b'\n').take(8).find(|l| l.starts_with(b"PROFILE "))?;
    let text = String::from_utf8_lossy(&line[8..]);
    let text = text.trim_end_matches('\r');
    if text == crate::pointer::FALLBACK_PROFILE
        || text == crate::pointer::ORIGINAL_PROFILE
        || crate::profiles::parse_spec(text).is_some()
    {
        return None;
    }
    Some(crate::pointer::unknown_profile(text).0)
}

/// Whether `oid` is a tree in the object store (not merely an object).
fn is_tree(repo: &Repository, oid: &str) -> bool {
    match (Oid::from_str(oid), repo.odb()) {
        (Ok(o), Ok(odb)) => odb.read_header(o).map(|(_, k)| k == ObjectType::Tree).unwrap_or(false),
        _ => false,
    }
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
#[allow(clippy::type_complexity)]
fn scan_commit(repo: &Repository, commit: &Commit) -> Result<(Vec<(String, String)>, Vec<(String, String)>)> {
    let tree = commit.tree()?;
    let parent = commit.parent(0).ok().map(|p| p.tree()).transpose()?;
    let mut changed: Vec<(String, Oid)> = Vec::new();
    let mut left = VERIFY_ENTRIES;
    changed_blobs(repo, parent.as_ref(), &tree, "", &mut changed, 0, &mut left, &mut Default::default())
        .map_err(|e| Error(format!("commit {}: {}", commit.id(), e.0)))?;
    let (mut found, mut bad) = (Vec::new(), Vec::new());
    for (path, id) in changed {
        match blob_kind(repo, id, || zippy_filtered(repo, &path)) {
            BlobKind::Pointer(t) => match profile_problem(repo, id) {
                Some(why) => bad.push((path, why)),
                None => found.push((path, t)),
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
#[allow(clippy::too_many_arguments)]
fn changed_blobs(
    repo: &Repository,
    old: Option<&Tree>,
    new: &Tree,
    prefix: &str,
    out: &mut Vec<(String, Oid)>,
    depth: usize,
    left: &mut usize,
    seen: &mut std::collections::HashSet<(Oid, Oid)>,
) -> Result<()> {
    for e in new.iter() {
        if *left == 0 || depth > VERIFY_DEPTH {
            return Err(Error(format!(
                "it changes more than {VERIFY_ENTRIES} files or has more than {VERIFY_DEPTH} folder levels; not read"
            )));
        }
        let was = old.and_then(|t| t.get_name_bytes(e.name_bytes()));
        if was.as_ref().is_some_and(|w| w.id() == e.id() && w.filemode() == e.filemode()) {
            continue;
        }
        let path = format!("{prefix}{}", String::from_utf8_lossy(e.name_bytes()));
        *left = left.saturating_sub(1 + path.len() / 64);
        match e.kind() {
            Some(ObjectType::Tree) => {
                let before =
                    was.filter(|w| w.kind() == Some(ObjectType::Tree)).and_then(|w| repo.find_tree(w.id()).ok());
                if !seen.insert((before.as_ref().map(|t| t.id()).unwrap_or_else(Oid::zero), e.id())) {
                    continue;
                }
                changed_blobs(
                    repo,
                    before.as_ref(),
                    &repo.find_tree(e.id())?,
                    &format!("{path}/"),
                    out,
                    depth + 1,
                    left,
                    seen,
                )?;
            }
            Some(ObjectType::Blob) if matches!(e.filemode(), 0o100644 | 0o100755) => out.push((path, e.id())),
            _ => {}
        }
    }
    Ok(())
}

/// What verify finds in a whole tree.
#[derive(Default)]
struct Found {
    pointers: Vec<(String, String)>,
    unreadable: Vec<(String, String)>,
    /// filter=zippy files whose blob is not a pointer (committed without zippy)
    plain: Vec<String>,
}

/// verify reads a commit somebody else may have written: more entries or
/// folder levels than this is not a tree to walk to its end.
const VERIFY_ENTRIES: usize = 5_000_000;
const VERIFY_DEPTH: usize = 512;

fn pointers_at(repo: &Repository, tree: &Tree, prefix: &str, out: &mut Found) -> Result<()> {
    let mut left = VERIFY_ENTRIES;
    pointers_in(repo, tree, prefix, out, 0, &mut left, &mut Default::default())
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
    nothing: &mut std::collections::HashSet<Oid>,
) -> Result<()> {
    for e in tree.iter() {
        if *left == 0 || depth > VERIFY_DEPTH {
            return Err(Error(format!(
                "the revision has more than {VERIFY_ENTRIES} files or more than {VERIFY_DEPTH} folder levels; not verified"
            )));
        }
        // a long path costs what it takes to build and keep
        let path = format!("{prefix}{}", String::from_utf8_lossy(e.name_bytes()));
        *left = left.saturating_sub(1 + path.len() / 64);
        match e.kind() {
            Some(ObjectType::Tree) => {
                if nothing.contains(&e.id()) {
                    continue;
                }
                let before = out.pointers.len() + out.unreadable.len() + out.plain.len();
                pointers_in(repo, &repo.find_tree(e.id())?, &format!("{path}/"), out, depth + 1, left, nothing)?;
                if before == out.pointers.len() + out.unreadable.len() + out.plain.len() {
                    nothing.insert(e.id());
                }
            }
            Some(ObjectType::Blob) if e.filemode() != 0o120000 => match blob_kind(repo, e.id(), || false) {
                BlobKind::Pointer(t) => match profile_problem(repo, e.id()) {
                    Some(why) => out.unreadable.push((path, why)),
                    None => out.pointers.push((path, t)),
                },
                BlobKind::Unreadable(why) => out.unreadable.push((path, why)),
                BlobKind::Other => {
                    if zippy_filtered(repo, &path) {
                        // too large to be read as a pointer, but written as one
                        let big_pointer = repo.find_blob(e.id()).is_ok_and(|b| crate::pointer::is_pointer(b.content()));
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

fn keep_commits(repo: &Repository, commits: &[Commit], message: &str) -> Result<()> {
    let mut found = Vec::new();
    for c in commits {
        let (ok, bad) = scan_commit(repo, c)?;
        for (p, why) in bad.into_iter().filter(|(p, _)| zippy_filtered(repo, p)) {
            log(&format!(
                "{}: the committed pointer names no usable parts tree ({why}); nobody can check it out. Re-add the document and amend the commit",
                crate::util::q(&p)
            ));
        }
        found.extend(ok);
    }
    if found.is_empty() {
        return Ok(());
    }
    for (p, t) in &found {
        if !exists(repo, t) {
            log(&format!(
                "{}: parts tree {t} is missing; the document was not cleaned in this repository. Re-add it with: git add --renormalize -- {}",
                crate::util::q(p),
                crate::util::sh_quote(p)
            ));
        }
    }
    let trees: Vec<String> = found.into_iter().map(|(_, t)| t).collect();
    update_local(repo, &trees, None, message)?;
    Ok(())
}

pub fn post_commit(repo: &Repository) -> Result<()> {
    let _ = fold_tracking(repo);
    let commit = repo.head()?.peel_to_commit()?;
    keep_commits(repo, std::slice::from_ref(&commit), &format!("zippy local: after commit {}", commit.id()))?;
    tidy_staged(repo)?;
    Ok(())
}

fn is_race(stderr: &str) -> bool {
    ["non-fast-forward", "fetch first", "stale info", "cannot lock ref", "failed to update ref"]
        .iter()
        .any(|p| stderr.contains(p))
}

/// A push that failed over a "missing object": what git-lfs says, in this
/// process tree, when a background 'git gc' packs an object under it. Only
/// git's and git-lfs's own lines count, not what the remote sent ("remote:
/// ..."), and the id is not looked up: whether this clone has some object
/// is nothing a remote may learn from a second push.
fn moved_by_gc(stderr: &str) -> bool {
    stderr.lines().any(|l| !l.trim_start().starts_with("remote:") && l.contains("missing object"))
}

fn gc_wait_ms() -> u64 {
    std::env::var("ZIPPY_GC_WAIT_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(2000)
}

/// Where a push to `remote` goes and the ref that tracks that place's
/// container: (what to fetch it from, the tracking ref). With a pushurl that
/// differs from the url, the ref the fetch refspec fills belongs to another
/// repository, whose container must not be sent to this one.
fn push_target(remote: &str) -> (String, String) {
    match push_url(remote) {
        Some(u) => {
            let track = tracking_ref(&u);
            (u, track)
        }
        None => (remote.to_string(), tracking_ref(remote)),
    }
}

/// Fetch the container of the place `remote` pushes to into `track`.
/// Ok(false): that place has no container.
fn fetch_target(repo: &Repository, source: &str, track: &str) -> Result<bool> {
    // the fetch replaces the tracking ref: keep what it holds now
    let _ = fold_tracking(repo);
    let fetch = git(&["fetch", "--quiet", "--no-tags", source, &format!("+{REF}:{track}")], &[])?;
    if fetch.status.success() {
        return Ok(true);
    }
    let err = text(&fetch.stderr);
    if err.contains("couldn't find remote ref") || err.contains("could not find remote ref") {
        if let Ok(mut r) = repo.find_reference(track) {
            let _ = r.delete();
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
    if let Some(t) = tree_at(repo, REF) {
        pending.extend(leaves(repo, Some(&t))?);
    }
    for (name, tip) in tracking_tips(repo)? {
        if name != track
            && let Ok(t) = repo.find_commit(tip).and_then(|c| c.tree())
        {
            pending.extend(leaves(repo, Some(&t))?);
        }
    }
    let theirs = tree_at(repo, track);
    pending.retain(|t| !contains(theirs.as_ref(), t) && is_tree(repo, t));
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
    let seen = remote_tips(repo, Some(remote))?;
    type Tips = Vec<(String, Oid)>;
    let (tips, unseen): (Tips, Tips) = listed_tips(repo, &push_url(remote).unwrap_or_else(|| remote.to_string()))
        .into_iter()
        .partition(|(_, t)| seen.iter().any(|s| s == t || repo.graph_descendant_of(*s, *t).unwrap_or(false)));
    let tips: Vec<Oid> = tips.into_iter().map(|(_, t)| t).collect();
    let found = named_trees(repo, &tips, &pending)?;
    // 'git zippy sync' says which refs it left alone, so nobody takes the
    // remote for repaired: a tag or branch that lacks parts there, but
    // that this clone never saw on that remote.
    if SYNCING.load(std::sync::atomic::Ordering::Relaxed) {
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
            let branch = repo.branches(Some(git2::BranchType::Local)).ok().and_then(|bs| {
                bs.flatten().find_map(|(b, _)| {
                    let at = b.get().peel_to_commit().ok()?.id();
                    (at == *tip || repo.graph_descendant_of(at, *tip).unwrap_or(false))
                        .then(|| b.name().ok().flatten().map(str::to_string))?
                })
            });
            let r = crate::util::sh_quote(remote);
            let steps = match branch {
                Some(b) => format!(
                    "    1. git push {r} {}      (a branch that holds the commit; this sends its parts)\n    \
                     2. git zippy sync {r}      (checks again; this note is gone when it worked)",
                    crate::util::sh_quote(&b)
                ),
                None => format!(
                    "    1. git branch zippy-repair {tip}      (no local branch holds the commit: make one)\n    \
                     2. git push {r} zippy-repair      (this sends its parts)\n    \
                     3. git zippy sync {r}      (checks again; this note is gone when it worked)\n    \
                     4. git push {r} --delete zippy-repair && git branch -D zippy-repair      (optional: the parts stay)"
                ),
            };
            log(&format!(
                "note: {name} on {place} lacks document parts and was NOT repaired.\n  \
                 Why: this clone has not seen that commit on a branch of {place}, and a remote's own listing is not taken as proof.\n  \
                 To repair it:\n{steps}\n  \
                 Pushing {name} itself again does nothing: git skips a ref that is up to date.",
                name = crate::util::q(name),
                place = safe_remote(remote),
            ));
        }
    }
    Ok(found.into_iter().collect())
}

const MAX_SYNC_NOTES: usize = 10;

/// The branches and tags of the repository at `url` whose commit this
/// clone has: (ref name, commit).
fn listed_tips(repo: &Repository, url: &str) -> Vec<(String, Oid)> {
    let listed = match git(&["ls-remote", "--heads", "--tags", url], &[]) {
        Ok(o) if o.status.success() => text(&o.stdout),
        _ => {
            log(&format!("could not list the branches of {}; nothing is published for them", safe_remote(url)));
            return Vec::new();
        }
    };
    let mut tips: Vec<(String, Oid)> = listed
        .lines()
        .filter_map(|l| {
            let (oid, name) = l.split_once('\t')?;
            let c = repo.find_object(Oid::from_str(oid).ok()?, None).ok()?.peel_to_commit().ok()?;
            // "<tag>^{}" is the same tag, peeled
            Some((name.trim_end_matches("^{}").to_string(), c.id()))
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
    let mut needed: BTreeSet<String> = needed.iter().cloned().collect();
    for attempt in 1..=PUSH_ATTEMPTS {
        let fresh = Repository::open(&gd)?;
        let repo = &fresh;
        let theirs = commit_at(repo, &track);
        // The lease is on what the remote ref holds, which need not be a
        // commit: a tag of the container is built on, a tree or blob put
        // there is replaced. Leased on the peeled commit (or on "absent")
        // no push could ever match, and every push with a document failed.
        let held = repo.find_reference(&track).ok().and_then(|r| r.target());
        let theirs_tree = match &theirs {
            Some(c) => Some(c.tree()?),
            None => None,
        };
        let todo: Vec<String> = needed.iter().filter(|t| !contains(theirs_tree.as_ref(), t)).cloned().collect();
        if todo.is_empty() {
            update_local(repo, &[], None, "zippy local: after push")?;
            return Ok(0);
        }
        // held here first: checks that each is a tree, and keeps it from gc
        hold(repo, &todo)?;
        let tree = repo.find_tree(with_trees(repo, theirs_tree.as_ref(), &todo)?.expect("todo is not in theirs"))?;
        let sig = signature(repo)?;
        let parents: Vec<&Commit> = theirs.iter().collect();
        let commit = repo.commit(None, &sig, &sig, "zippy parts\n", &tree, &parents)?;
        let lease = format!("--force-with-lease={REF}:{}", held.map(|o| o.to_string()).unwrap_or_default());
        let spec = format!("{commit}:{REF}");
        let push = git(&["-c", "pack.useSparse=false", "push", "--quiet", &lease, remote, &spec], &[(SYNC_ENV, "1")])?;
        if push.status.success() {
            // the remote has it: a tracking ref that cannot be written must
            // not fail the push; the next fetch sets it
            if let Err(e) = repo.reference(&track, commit, true, "git-zippy") {
                log(&format!("warning: {track} was not updated ({e})"));
            }
            keep_log(repo, &track);
            update_local(repo, &[], None, "zippy local: after push")?;
            return Ok(todo.len());
        }
        let err = text(&push.stderr);
        if moved_by_gc(&err) {
            // git-lfs scans what is pushed with its own object reader, which
            // loses an object that a background 'git gc' packs meanwhile
            // (commits start one). The object is here: wait and push again.
            if attempt < PUSH_ATTEMPTS {
                log(&format!("the push of {REF} met a running 'git gc'; trying again (attempt {attempt})"));
                std::thread::sleep(std::time::Duration::from_millis(gc_wait_ms() * attempt as u64));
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
        let had = fetch_target(repo, &source, &track).map_err(|e| {
            Error(format!(
                "the remote {REF} moved, and fetching it failed{}:\n{}",
                no_branch(", so the branch was not pushed"),
                e.0
            ))
        })?;
        let fresh = Repository::open(&gd)?;
        // A container that was replaced or removed may have lost parts of
        // commits the remote still has: they go back with this push.
        needed.extend(lacking_on_remote(&fresh, remote, &track)?);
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
pub static SYNCING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `clause` when a branch push waits on this container push, else nothing.
fn no_branch(clause: &'static str) -> &'static str {
    if SYNCING.load(std::sync::atomic::Ordering::Relaxed) { "" } else { clause }
}

/// A remote for a message or a commit: a URL may carry a password.
fn safe_remote(remote: &str) -> String {
    match remote.split_once("://") {
        Some((scheme, rest)) => match rest.split_once('@') {
            Some((user, host)) if !user.contains('/') => format!("{scheme}://{host}"),
            _ => remote.to_string(),
        },
        None => remote.to_string(),
    }
}

/// The URL `git push <remote>` uses, when it is not the fetch URL.
fn push_url(remote: &str) -> Option<String> {
    let url = |args: &[&str]| {
        let o = git(args, &[]).ok()?;
        let t = text(&o.stdout).trim().to_string();
        (o.status.success() && !t.is_empty()).then_some(t)
    };
    let push = url(&["remote", "get-url", "--push", remote])?;
    (url(&["remote", "get-url", remote]).as_deref() != Some(push.as_str())).then_some(push)
}

/// Refs that stay in this clone: unpublished versions and remote trackers.
fn is_private_ref(name: &str) -> bool {
    name == LOCAL || name == STAGED || name.starts_with("refs/zippy-remotes/")
}

fn is_zero(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b == b'0')
}

/// Before git sends the branch: publish the pushed commits' trees, push the container.
pub fn pre_push(repo: &Repository, remote: &str, lines: &[String]) -> Result<()> {
    if std::env::var_os(SYNC_ENV).is_some_and(|v| !v.is_empty()) {
        return Ok(());
    }
    let wd = repo.workdir().map(|p| p.to_path_buf()).unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    crate::setup::add_refspecs(&wd);
    let mut tips = Vec::new();
    let mut hide = Vec::new();
    let mut needed: Vec<String> = Vec::new();
    let _ = fold_tracking(repo);
    // git's lines: <local ref> SP <local oid> SP <remote ref> SP <remote oid>.
    // Split on that one space: a ref name can hold other white space
    // (U+00A0), and a line this cannot read must not pass unchecked.
    let mut parsed: Vec<Vec<&str>> = Vec::new();
    for l in lines.iter().map(|l| l.trim_end_matches(['\n', '\r'])).filter(|l| !l.is_empty()) {
        let p: Vec<&str> = l.split(' ').collect();
        if p.len() != 4 {
            return Err(Error(format!(
                "not pushing: git zippy cannot read this line of the push: {}",
                crate::util::q(l)
            )));
        }
        parsed.push(p);
    }
    let private: Vec<&str> = parsed.iter().filter(|p| !is_zero(p[1]) && is_private_ref(p[0])).map(|p| p[0]).collect();
    if !private.is_empty() {
        return Err(Error(format!(
            "not pushing: {} belong(s) to this clone and must not be published (git push --mirror sends every ref). \
             Push branches and tags instead: git push {remote} --all && git push {remote} --tags",
            private.join(", "),
            remote = safe_remote(remote)
        )));
    }
    for parts in &parsed {
        if is_zero(parts[1]) || parts[2] == REF {
            continue;
        }
        // A tag may point at a tree or a blob: there are no commits to look through.
        let commit_of = |hex: &str| {
            Oid::from_str(hex).ok().and_then(|o| repo.find_object(o, None).ok()).and_then(|o| o.peel_to_commit().ok())
        };
        let Some(tip) = commit_of(parts[1]) else { continue };
        tips.push(tip.id().to_string());
        if !is_zero(parts[3])
            && let Some(old) = commit_of(parts[3])
        {
            hide.push(old.id().to_string());
        }
    }
    if !tips.is_empty() {
        let mut walk = repo.revwalk()?;
        for t in &tips {
            walk.push(Oid::from_str(t)?)?;
        }
        for h in &hide {
            let _ = walk.hide(Oid::from_str(h)?);
        }
        // refs/remotes/<remote>/* say what the fetch url has. With a pushurl
        // that names another place they say nothing about where this push
        // goes: every commit sent is looked at, and `publish` skips the
        // trees that place's container already holds.
        let prefix = format!("refs/remotes/{remote}/");
        let known = push_url(remote).is_none();
        for r in ref_names(repo)? {
            if known
                && r.starts_with(&prefix)
                && let Some(c) = commit_at(repo, &r)
            {
                let _ = walk.hide(c.id());
            }
        }
        let mut found: Vec<(String, String)> = Vec::new(); // (tree, path), first path wins
        let mut seen: HashSet<String> = HashSet::new();
        let mut unreadable: Vec<String> = Vec::new();
        for oid in walk {
            let c = repo.find_commit(oid?)?;
            let (ok, bad) = scan_commit(repo, &c)?;
            // Text that starts like a pointer at a path zippy does not filter
            // (a test fixture, documentation) is that project's own file.
            let bad: Vec<_> = bad.into_iter().filter(|(p, _)| zippy_filtered(repo, p)).collect();
            unreadable.extend(
                bad.into_iter()
                    .map(|(p, why)| format!("{} ({why}, commit {})", crate::util::q(&p), &c.id().to_string()[..12])),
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
        found.retain(|(t, p)| is_tree(repo, t) || zippy_filtered(repo, p));
        let missing: Vec<&(String, String)> = found.iter().filter(|(t, _)| !is_tree(repo, t)).collect();
        if !missing.is_empty() {
            return Err(Error(format!(
                "not pushing: these pointers name parts trees this repository does not have, so nobody could check them out: {}",
                missing
                    .iter()
                    .take(10)
                    .map(|(t, p)| format!("{} ({})", crate::util::q(p), &t[..12.min(t.len())]))
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        // `remote` must get every parts tree of the commits it is sent, and
        // only those: what this clone holds for other remotes stays here.
        needed = found.into_iter().map(|(t, _)| t).collect();
    }
    publish(repo, remote, &needed).map(|_| ())
}

// --- maintenance ---------------------------------------------------------------------

fn remote_tips(repo: &Repository, remote: Option<&str>) -> Result<Vec<Oid>> {
    let prefix = match remote {
        Some(r) => format!("refs/remotes/{r}/"),
        None => "refs/remotes/".to_string(),
    };
    let mut tips = Vec::new();
    for name in ref_names(repo)? {
        if name.starts_with(&prefix)
            && !name.ends_with("/HEAD")
            && let Some(c) = commit_at(repo, &name)
        {
            tips.push(c.id());
        }
    }
    Ok(tips)
}

fn named_trees(repo: &Repository, tips: &[Oid], wanted: &BTreeSet<String>) -> Result<BTreeSet<String>> {
    let mut found = BTreeSet::new();
    if tips.is_empty() || wanted.is_empty() {
        return Ok(found);
    }
    let mut walk = repo.revwalk()?;
    for t in tips {
        walk.push(*t)?;
    }
    for oid in walk {
        let c = repo.find_commit(oid?)?;
        for (_, t) in pointers_in_commit(repo, &c)? {
            if wanted.contains(&t) {
                found.insert(t);
            }
        }
        if &found == wanted {
            break;
        }
    }
    Ok(found)
}

pub fn sync_command(repo: &Repository, remote: &str) -> Result<()> {
    // The repair command: look at the remote's container as it is now, then
    // send every parts tree this clone keeps (committed, staged, held, or in
    // another remote's container) that commits on `remote` name and it lacks.
    let (source, track) = push_target(remote);
    fetch_target(repo, &source, &track)
        .map_err(|e| Error(format!("cannot read the parts container of {}: {}", safe_remote(remote), e.0)))?;
    let fresh = Repository::open(repo.path())?;
    let repo = &fresh;
    let _ = fold_tracking(repo);
    let on_remote = lacking_on_remote(repo, remote, &track)?;
    let n = publish(repo, remote, &on_remote)?;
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
        let Ok(r) = repo.find_reference(&name) else { continue };
        if let Ok(c) = r.peel_to_commit() {
            tips.insert(c.id());
        }
        if let Ok(log) = repo.reflog(&name) {
            for e in log.iter() {
                for oid in [e.id_new(), e.id_old()] {
                    if repo.find_commit(oid).is_ok() {
                        tips.insert(oid);
                    }
                }
            }
        }
    }
    let mut named: BTreeSet<String> = BTreeSet::new();
    for wt in worktree_repos(repo) {
        // other worktrees' HEADs (branches are shared refs, detached HEADs are not)
        if let Ok(c) = wt.head().and_then(|h| h.peel_to_commit()) {
            tips.insert(c.id());
        }
        if let Ok(log) = wt.reflog("HEAD") {
            for e in log.iter() {
                for oid in [e.id_new(), e.id_old()] {
                    if repo.find_commit(oid).is_ok() {
                        tips.insert(oid);
                    }
                }
            }
        }
        // a pointer that is staged (or left in the index by reset --soft) names its tree
        if let Ok(mut index) = wt.index() {
            let _ = index.read(false);
            for e in index.iter() {
                if let BlobKind::Pointer(t) = blob_kind(repo, e.id, || false)
                    && pending.contains(&t)
                {
                    named.insert(t);
                }
            }
        }
    }
    let tips: Vec<Oid> = tips.into_iter().collect();
    let rest: BTreeSet<String> = pending.difference(&named).cloned().collect();
    named.extend(named_trees(repo, &tips, &rest)?);
    // A tree that was not in the snapshot came from a commit made meanwhile: keep it.
    let keep = |o: &str| named.contains(o) || !pending.contains(o);
    let kept = update_local(repo, &[], Some(&keep), "zippy local: prune")?;
    Ok((kept, pending.iter().filter(|t| !named.contains(*t)).count()))
}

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
    let local_tree = match &local {
        Some(c) => Some(c.tree()?),
        None => None,
    };
    let staged: HashSet<String> = staged_entries(repo)?.into_values().collect();
    let kept_here = |t: &str| contains(local_tree.as_ref(), t) || staged.contains(t);
    // The remotes whose branches hold the commit: each must have the parts in
    // its own container (as last fetched or pushed), not merely some remote.
    let mut on_remotes: Vec<(String, Option<Tree>)> = Vec::new();
    if let Ok(names) = repo.remotes() {
        for name in names.iter().flatten() {
            let mut holds = false;
            for t in remote_tips(repo, Some(name))? {
                if t == commit.id() || repo.graph_descendant_of(t, commit.id())? {
                    holds = true;
                    break;
                }
            }
            if holds {
                on_remotes.push((name.to_string(), tree_at(repo, &tracking_ref(name))));
            }
        }
    }
    let pushed = !on_remotes.is_empty();
    let (mut bad, mut ok, mut unpublished, mut not_published) = (0, 0, 0, 0);
    let mut found = Found::default();
    pointers_at(repo, &tree, "", &mut found)?;
    // Text that starts like a pointer at a path zippy does not filter is the
    // project's own file (a test fixture, documentation), unless it works.
    let before = found.pointers.len() + found.unreadable.len();
    found.unreadable.retain(|(p, _)| zippy_filtered(repo, p));
    found.pointers.retain(|(p, t)| is_tree(repo, t) || zippy_filtered(repo, p));
    let total = found.pointers.len() + found.unreadable.len();
    let ignored = before - total;
    let mut out = String::new();
    // a file name is the repository's text: one line each, control characters visible
    let found = Found {
        pointers: found.pointers.into_iter().map(|(p, t)| (crate::util::q(&p).into_owned(), t)).collect(),
        unreadable: found.unreadable.into_iter().map(|(p, w)| (crate::util::q(&p).into_owned(), w)).collect(),
        plain: found.plain.iter().map(|p| crate::util::q(p).into_owned()).collect(),
    };
    for (path, why) in &found.unreadable {
        out.push_str(&format!("UNREADABLE POINTER  {path}  {why}\n"));
        bad += 1;
    }
    if found.unreadable.iter().any(|(_, why)| why.contains(crate::pointer::OTHER_FORMAT)) {
        out.push_str(&format!("  {}\n", crate::pointer::OTHER_FORMAT_HINT));
    }
    for path in &found.plain {
        out.push_str(&format!(
            "PLAIN DOCUMENT  {path}  (committed as the document itself; stored whole until it changes)\n"
        ));
    }
    for (path, t) in found.pointers {
        let lacking: Vec<&str> =
            on_remotes.iter().filter(|(_, c)| !contains(c.as_ref(), &t)).map(|(n, _)| n.as_str()).collect();
        if !exists(repo, &t) {
            out.push_str(&format!("MISSING OBJECT  {path}  {t}\n"));
            bad += 1;
        } else if !is_tree(repo, &t) {
            out.push_str(&format!("NOT A TREE  {path}  {t}\n"));
            bad += 1;
        } else if (pushed && lacking.is_empty()) || (!pushed && pubd.has(&t)) {
            ok += 1;
        } else if !pushed && kept_here(&t) {
            unpublished += 1;
            ok += 1;
        } else if pubd.has(&t) || kept_here(&t) {
            out.push_str(&format!("NOT PUBLISHED  {path}  {t}  (not in the container of: {})\n", lacking.join(", ")));
            not_published += 1;
            bad += 1;
        } else {
            out.push_str(&format!("NOT IN CONTAINER  {path}  {t}\n"));
            bad += 1;
        }
    }
    let note = if unpublished > 0 { format!(", {unpublished} not pushed yet ({LOCAL})") } else { String::new() };
    let plain = if found.plain.is_empty() {
        String::new()
    } else {
        format!("; {} document(s) stored whole", found.plain.len())
    };
    let other = if ignored > 0 {
        format!("; {ignored} file(s) that only look like pointers ignored (no filter=zippy)")
    } else {
        String::new()
    };
    out.push_str(&format!("{total} pointer(s) at {rev}: {ok} ok{note}, {bad} problem(s){plain}{other}\n"));
    if not_published > 0 {
        out.push_str(NOT_PUBLISHED_HELP);
        out.push('\n');
    }
    if !found.plain.is_empty() {
        out.push_str(PLAIN_HELP);
        out.push('\n');
    }
    print!("{out}");
    Ok(if bad > 0 { 1 } else { 0 })
}

#[cfg(test)]
mod tests {
    #[test]
    fn sha1_matches_known_digests() {
        assert_eq!(super::sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(super::sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        let long = vec![b'a'; 1000];
        assert_eq!(super::sha1_hex(&long), "291e9a6c66994949b57ba5e650361e98fc36b1ba");
    }
}
