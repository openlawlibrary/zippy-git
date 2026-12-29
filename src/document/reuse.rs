//! Parts that many documents share, kept in memory during one git command:
//! a theme, a content types list or a style sheet is often the same in
//! thousands of documents. A checkout then reads and compresses it once.
//!
//! Reading less matters most with several threads: libgit2 takes one lock
//! for the whole process each time it reads from a pack.

use std::collections::HashMap;
use std::hash::Hash;
use std::mem;
use std::sync::{Arc, Mutex};

use git2::Oid;

use crate::compression::profiles::Profile;
use crate::util;

/// The bytes of a part, shared by whoever uses them. They arrive in a `Vec`,
/// and an `Arc<[u8]>` would copy each part once more.
type Bytes = Arc<Vec<u8>>;

/// Each of the two caches holds at most this much.
const MAX_BYTES: usize = 32 << 20;
/// A larger part is hardly ever shared, and would push many others out.
const MAX_PART: usize = 256 << 10;

/// Entries go in `new`; when that is half full it becomes `old`, and what
/// `old` held is dropped. An entry found in `old` moves to `new`, so what is
/// asked for often stays.
struct Recent<K> {
    /// what was put in or asked for lately
    new: HashMap<K, Bytes>,
    /// what was `new` before; dropped at the next change unless asked for
    old: HashMap<K, Bytes>,
    /// bytes in `new`
    bytes: usize,
}

impl<K: Eq + Hash> Recent<K> {
    /// An empty cache.
    fn new() -> Self {
        Recent { new: HashMap::new(), old: HashMap::new(), bytes: 0 }
    }

    /// The bytes kept for `key`, which count as recent again.
    fn get(&mut self, key: &K) -> Option<Bytes> {
        if let Some(bytes) = self.new.get(key) {
            return Some(Arc::clone(bytes));
        }
        let (kept_key, bytes) = self.old.remove_entry(key)?;
        self.put(kept_key, Arc::clone(&bytes));
        Some(bytes)
    }

    /// Keep `bytes` for `key`, and drop the oldest entries when there is no room.
    fn put(&mut self, key: K, bytes: Bytes) {
        // what the map itself needs per entry counts too: a part can be empty
        let size = |part: &Vec<u8>| part.len() + 128;
        if self.bytes + size(&bytes) > MAX_BYTES / 2 {
            self.old = mem::take(&mut self.new);
            self.bytes = 0;
        }
        self.bytes += size(&bytes);
        if let Some(before) = self.new.insert(key, bytes) {
            self.bytes -= size(&before);
        }
    }
}

/// A cache for all threads, made when the first entry is put in.
type Shared<K> = Mutex<Option<Recent<K>>>;
/// Contents of blobs, by the id of the blob.
static BLOBS: Shared<Oid> = Mutex::new(None);
/// Compressed streams, by the blob with the plain bytes and the compressor.
static STREAMS: Shared<(Oid, Profile)> = Mutex::new(None);

/// The bytes `cache` has for `key`.
fn get<K: Eq + Hash>(cache: &Shared<K>, key: &K) -> Option<Bytes> {
    util::lock(cache).as_mut()?.get(key)
}

/// Keep `bytes` in `cache`, unless they are too many to be worth it.
fn put<K: Eq + Hash>(cache: &Shared<K>, key: K, bytes: &Bytes) {
    if bytes.len() <= MAX_PART {
        util::lock(cache).get_or_insert_with(Recent::new).put(key, Arc::clone(bytes));
    }
}

/// The content of a blob read earlier in this command.
pub fn blob(id: Oid) -> Option<Bytes> {
    get(&BLOBS, &id)
}

/// Keep the content of a blob for the documents that follow.
pub fn keep_blob(id: Oid, data: &Bytes) {
    put(&BLOBS, id, data);
}

/// What `make` returns for this blob and compressor: the plain stream, with
/// no flush points or breaks of its own.
#[expect(clippy::impl_trait_in_params, reason = "A caller may have to name E, and cannot name a closure's type")]
pub fn stream<E>(id: Oid, profile: &Profile, make: impl FnOnce() -> Result<Vec<u8>, E>) -> Result<Bytes, E> {
    if let Some(bytes) = get(&STREAMS, &(id, *profile)) {
        return Ok(bytes);
    }
    let bytes = Arc::new(make()?);
    put(&STREAMS, (id, *profile), &bytes);
    Ok(bytes)
}

#[cfg(test)]
mod tests;
