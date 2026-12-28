//! Opt-in cache of deduce results (ZIPPY_CACHE=1). A new version of a document changes one or two parts, but clean
//! searches again for every part no profile reproduces - often unchanged
//! images of several MB. The cache answers for a part it has seen, keyed by
//! everything the search depends on: the compressed stream (which fixes the
//! plain bytes too), the hints, the number of fit candidates and this
//! build's version. So the answer is the one the search would give and
//! pointers do not depend on the cache. A cached model is still checked
//! against the stream before it is used.
//!
//! Files: <git dir>/zippy/deduce/<ab>/<rest of the key>, one per part, ~100 B.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use sha2::{Digest, Sha256};

use crate::deduce::{self, Deduced, Model};

const VERSION: &str = concat!("zippy deduce cache 1, git-zippy ", env!("CARGO_PKG_VERSION"));
static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Called by clean with its repository; the first call wins (one repository per process).
pub fn set_repo(git_dir: &Path) {
    DIR.get_or_init(|| {
        let on = std::env::var("ZIPPY_CACHE").map(|v| v.trim() == "1").unwrap_or(false);
        on.then(|| git_dir.join("zippy").join("deduce"))
    });
}

fn dir() -> Option<&'static PathBuf> {
    DIR.get().and_then(|d| d.as_ref())
}

fn model_line(tag: &str, m: &Model) -> String {
    let ev = if m.events.is_empty() { "-".to_string() } else { m.events_text() };
    format!("{tag} {} {ev}\n", m.params_text())
}

fn parse_line(rest: &str) -> Option<Model> {
    let (p, ev) = rest.split_once(' ')?;
    deduce::parse_model(p, if ev == "-" { "" } else { ev }).ok()
}

pub fn key(comp: &[u8], hints: &[Model], fit_candidates: usize) -> Option<String> {
    dir()?;
    let mut h = Sha256::new();
    h.update(VERSION.as_bytes());
    h.update(crate::util::sha256(comp));
    h.update((fit_candidates as u64).to_le_bytes());
    for m in hints {
        h.update(model_line("hint", m).as_bytes());
    }
    Some(crate::util::hex(&h.finalize()))
}

fn path(key: &str) -> Option<PathBuf> {
    Some(dir()?.join(&key[..2]).join(&key[2..]))
}

/// The cached result for `key`; a model only if it rebuilds `comp` from `raw`.
pub fn get(key: &str, raw: &[u8], comp: &[u8]) -> Option<Deduced> {
    let text = std::fs::read_to_string(path(key)?).ok()?;
    let mut r = Deduced::default();
    for line in text.lines() {
        let (tag, rest) = line.split_once(' ')?;
        match tag {
            "model" => r.model = Some(parse_line(rest)?),
            "near" => r.nearest.push(parse_line(rest)?),
            "tried" => r.tried = rest.parse().ok()?,
            _ => return None,
        }
    }
    if let Some(m) = &r.model
        && deduce::compress(raw, m).ok()? != comp
    {
        crate::warning!("deduce cache: entry {key} does not rebuild its part; searching again");
        return None;
    }
    Some(r)
}

const MAX_ENTRY: usize = 64 << 10;

pub fn put(key: &str, r: &Deduced) {
    let Some(p) = path(key) else { return };
    let mut text = format!("tried {}\n", r.tried);
    if let Some(m) = &r.model {
        text += &model_line("model", m);
    }
    for m in &r.nearest {
        text += &model_line("near", m);
    }
    // a stream with thousands of flush points makes megabytes of text;
    // nothing removes entries, so such a part is searched again instead
    if text.len() > MAX_ENTRY {
        return;
    }
    let write = || -> std::io::Result<()> {
        std::fs::create_dir_all(p.parent().unwrap())?;
        let tmp = p.with_extension(format!("tmp{}", std::process::id()));
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &p)
    };
    if let Err(e) = write() {
        crate::debug!("deduce cache: cannot write {}: {e}", p.display());
    }
}

// --- pointers this clone has seen rebuild their document ----------------------------
//
// Clean keeps the index's pointer for a document whose sha256 the pointer
// names. The pointer may have come with a commit, and its HASH line is only
// a claim: before the first time it is kept, the document is rebuilt from
// it once. Pointers that have rebuilt here (at checkout, or when clean wrote
// them) are listed in <git dir>/zippy/verified, 20 bytes each.

type Seen = std::collections::HashSet<[u8; 20]>;
static SEEN: std::sync::Mutex<Option<(PathBuf, Seen)>> = std::sync::Mutex::new(None);
/// Past this size the list starts again; the cost is one rebuild per document.
const VERIFIED_MAX: u64 = 8 << 20;

fn id(oid: git2::Oid) -> [u8; 20] {
    let mut k = [0u8; 20];
    k.copy_from_slice(&oid.as_bytes()[..20]);
    k
}

fn with_seen<T>(repo: &git2::Repository, f: impl FnOnce(&Path, &mut Seen) -> T) -> T {
    let file = repo.commondir().join("zippy").join("verified");
    let mut g = SEEN.lock().unwrap();
    if g.as_ref().is_none_or(|(p, _)| *p != file) {
        let set = std::fs::read(&file)
            .map(|d| d.chunks_exact(20).map(|c| c.try_into().unwrap()).collect())
            .unwrap_or_default();
        *g = Some((file.clone(), set));
    }
    f(&file, &mut g.as_mut().unwrap().1)
}

pub fn is_verified(repo: &git2::Repository, pointer_blob: git2::Oid) -> bool {
    with_seen(repo, |_, s| s.contains(&id(pointer_blob)))
}

pub fn mark_verified(repo: &git2::Repository, pointer_blob: git2::Oid) {
    with_seen(repo, |file, s| {
        if !s.insert(id(pointer_blob)) {
            return;
        }
        use std::io::Write;
        let _ = std::fs::create_dir_all(file.parent().unwrap());
        let fresh = std::fs::metadata(file).is_ok_and(|m| m.len() > VERIFIED_MAX || m.len() % 20 != 0);
        let mut o = std::fs::OpenOptions::new();
        o.create(true);
        if fresh {
            o.write(true).truncate(true)
        } else {
            o.append(true)
        };
        if let Ok(mut f) = o.open(file) {
            let _ = f.write_all(&id(pointer_blob));
        }
    });
}

/// The same, from the pointer's bytes.
pub fn mark_verified_text(repo: &git2::Repository, pointer: &[u8]) {
    if let Ok(oid) = git2::Oid::hash_object(git2::ObjectType::Blob, pointer) {
        mark_verified(repo, oid);
    }
}
