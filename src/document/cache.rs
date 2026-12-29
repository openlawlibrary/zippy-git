//! Opt-in cache of deduce results (`ZIPPY_CACHE=1`). A new version of a document changes one or two parts, but clean
//! searches again for every part no profile reproduces - often unchanged
//! images of several MB. The cache answers for a part it has seen, keyed by
//! everything the search depends on: the compressed stream (which fixes the
//! plain bytes too), the hints and this build's version. So the answer is the one the search would give and
//! pointers do not depend on the cache. A cached model is still checked
//! against the stream before it is used.
//!
//! Files: <git dir>/zippy/deduce/<ab>/<rest of the key>, one per part, ~100 B.

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::{env, process};

use sha2::{Digest as _, Sha256};

use crate::compression::deduce::{self, Deduced, Model};
use crate::util;

/// Hashed into every key, so that another build of zippy never reads this one's entries.
const VERSION: &str = concat!("zippy deduce cache 1, git-zippy ", env!("CARGO_PKG_VERSION"));
/// The folder of the cache; inner None when `ZIPPY_CACHE` does not turn it on.
static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Called by clean with its repository; the first call wins (one repository per process).
pub fn set_repo(git_dir: &Path) {
    DIR.get_or_init(|| {
        let on = env::var("ZIPPY_CACHE").is_ok_and(|value| value.trim() == "1");
        on.then(|| git_dir.join("zippy").join("deduce"))
    });
}

/// The folder of the cache, if it is on.
fn dir() -> Option<&'static PathBuf> {
    let dir = DIR.get()?;
    dir.as_ref()
}

/// One line of an entry: `tag`, the parameters and the flush points (`-` for none).
fn model_line(tag: &str, model: &Model) -> String {
    let ev = if model.events.is_empty() { "-".to_owned() } else { model.events_text() };
    format!("{tag} {} {ev}\n", model.params_text())
}

/// The model in a line of an entry, read after its tag.
fn parse_line(rest: &str) -> Option<Model> {
    let (path, ev) = rest.split_once(' ')?;
    deduce::parse_model(path, if ev == "-" { "" } else { ev }).ok()
}

/// The name of the entry for the stream `comp` searched with `hints`; None when the cache is off.
pub fn key(comp: &[u8], hints: &[Model]) -> Option<String> {
    dir()?;
    let mut hasher = Sha256::new();
    hasher.update(VERSION.as_bytes());
    hasher.update(util::sha256(comp));
    for model in hints {
        hasher.update(model_line("hint", model).as_bytes());
    }
    Some(util::hex(&hasher.finalize()))
}

/// Where the entry for `key` is kept: its folder and the file itself.
fn place(key: &str) -> Option<(PathBuf, PathBuf)> {
    let (start, rest) = key.split_at(2);
    let folder = dir()?.join(start);
    let file = folder.join(rest);
    Some((folder, file))
}

/// The cached result for `key`; a model only if it rebuilds `comp` from `raw`.
pub fn get(key: &str, raw: &[u8], comp: &[u8]) -> Option<Deduced> {
    let text = fs::read_to_string(place(key)?.1).ok()?;
    let mut deduced = Deduced::default();
    for line in text.lines() {
        let (tag, rest) = line.split_once(' ')?;
        match tag {
            "model" => deduced.model = Some(parse_line(rest)?),
            "near" => deduced.nearest.push(parse_line(rest)?),
            "tried" => deduced.tried = rest.parse().ok()?,
            _ => return None,
        }
    }
    if let Some(model) = &deduced.model
        && deduce::compress(raw, model).ok()? != comp
    {
        crate::warning!("deduce cache: entry {key} does not rebuild its part; searching again");
        return None;
    }
    Some(deduced)
}

/// A longer entry is not written (see `put`).
const MAX_ENTRY: usize = 64 << 10;

/// Keep what the search found for `key`. A cache that cannot be written costs only time.
pub fn put(key: &str, deduced: &Deduced) {
    let Some((folder, file)) = place(key) else { return };
    let mut text = format!("tried {}\n", deduced.tried);
    if let Some(model) = &deduced.model {
        text += &model_line("model", model);
    }
    for model in &deduced.nearest {
        text += &model_line("near", model);
    }
    // a stream with thousands of flush points makes megabytes of text;
    // nothing removes entries, so such a part is searched again instead
    if text.len() > MAX_ENTRY {
        return;
    }
    let write = || -> io::Result<()> {
        fs::create_dir_all(&folder)?;
        let tmp = file.with_extension(format!("tmp{}", process::id()));
        fs::write(&tmp, text)?;
        fs::rename(&tmp, &file)
    };
    if let Err(err) = write() {
        crate::debug!("deduce cache: cannot write {}: {err}", file.display());
    }
}

// --- pointers this clone has seen rebuild their document ----------------------------
//
// Clean keeps the index's pointer for a document whose sha256 the pointer
// names. The pointer may have come with a commit, and its HASH line is only
// a claim: before the first time it is kept, the document is rebuilt from
// it once. Pointers that have rebuilt here (at checkout, or when clean wrote
// them) are listed in <git dir>/zippy/verified, 20 bytes each.

/// Ids of the pointer blobs in the list.
type Seen = HashSet<[u8; 20]>;
/// The list in memory, with the file it was read from.
static SEEN: Mutex<Option<(PathBuf, Seen)>> = Mutex::new(None);
/// Past this size the list starts again; the cost is one rebuild per document.
const VERIFIED_MAX: u64 = 8 << 20;

/// The bytes of an object id, as the list stores them.
fn id(oid: git2::Oid) -> [u8; 20] {
    let mut hash = [0_u8; 20];
    hash.copy_from_slice(oid.as_bytes());
    hash
}

/// Runs `action` on the list of this repository and its file; the file is read the first time.
fn with_seen<T>(repo: &git2::Repository, action: impl FnOnce(&Path, &mut Seen) -> T) -> T {
    let file = repo.commondir().join("zippy").join("verified");
    let mut guard = util::lock(&SEEN);
    let known = guard.take().filter(|(path, _)| *path == file);
    let (_, seen) = guard.insert(known.unwrap_or_else(|| {
        let set = fs::read(&file).map(|bytes| bytes.as_chunks::<20>().0.iter().copied().collect()).unwrap_or_default();
        (file.clone(), set)
    }));
    action(&file, seen)
}

/// Whether this pointer has rebuilt its document in this clone before.
pub fn is_verified(repo: &git2::Repository, pointer_blob: git2::Oid) -> bool {
    with_seen(repo, |_, seen| seen.contains(&id(pointer_blob)))
}

/// Add a pointer that has just rebuilt its document to the list.
pub fn mark_verified(repo: &git2::Repository, pointer_blob: git2::Oid) {
    with_seen(repo, |file, seen| {
        if !seen.insert(id(pointer_blob)) {
            return;
        }
        util::best_effort(fs::create_dir_all(repo.commondir().join("zippy")));
        let fresh = fs::metadata(file).is_ok_and(|meta| meta.len() > VERIFIED_MAX || meta.len() % 20 != 0);
        let mut options = OpenOptions::new();
        options.create(true);
        if fresh {
            options.write(true).truncate(true)
        } else {
            options.append(true)
        };
        if let Ok(mut list) = options.open(file) {
            util::best_effort(list.write_all(&id(pointer_blob)));
        }
    });
}

/// The same, from the pointer's bytes.
pub fn mark_verified_text(repo: &git2::Repository, pointer: &[u8]) {
    if let Ok(oid) = git2::Oid::hash_object(git2::ObjectType::Blob, pointer) {
        mark_verified(repo, oid);
    }
}
