//! The pointers this clone has seen rebuild their document.
//!
//! Clean keeps the index's pointer for a document whose sha256 the pointer
//! names. The pointer may have come with a commit, and its HASH line is only
//! a claim: before the first time it is kept, the document is rebuilt from
//! it once. Pointers that have rebuilt here (at checkout, or when clean wrote
//! them) are listed in <git dir>/zippy/verified, 20 bytes each.

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::util;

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
pub fn contains(repo: &git2::Repository, pointer_blob: git2::Oid) -> bool {
    with_seen(repo, |_, seen| seen.contains(&id(pointer_blob)))
}

/// Add a pointer that has just rebuilt its document to the list.
pub fn add(repo: &git2::Repository, pointer_blob: git2::Oid) {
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
pub fn add_text(repo: &git2::Repository, pointer: &[u8]) {
    if let Ok(oid) = git2::Oid::hash_object(git2::ObjectType::Blob, pointer) {
        add(repo, oid);
    }
}
