//! Parts that many documents share, kept in memory during one git command:
//! a theme, a content types list or a style sheet is often the same in
//! thousands of documents. A checkout then reads and compresses it once.
//!
//! Reading less matters most with several threads: libgit2 takes one lock
//! for the whole process each time it reads from a pack.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, Mutex};

use git2::Oid;

use crate::profiles::Profile;

/// Each of the two caches holds at most this much.
const MAX_BYTES: usize = 32 << 20;
/// A larger part is hardly ever shared, and would push many others out.
const MAX_PART: usize = 256 << 10;

/// Entries go in `new`; when that is half full it becomes `old`, and what
/// `old` held is dropped. An entry found in `old` moves to `new`, so what is
/// asked for often stays.
struct Recent<K> {
    new: HashMap<K, Arc<Vec<u8>>>,
    old: HashMap<K, Arc<Vec<u8>>>,
    /// bytes in `new`
    bytes: usize,
}

impl<K: Eq + Hash> Recent<K> {
    fn new() -> Self {
        Recent { new: HashMap::new(), old: HashMap::new(), bytes: 0 }
    }

    fn get(&mut self, k: &K) -> Option<Arc<Vec<u8>>> {
        if let Some(v) = self.new.get(k) {
            return Some(Arc::clone(v));
        }
        let (k, v) = self.old.remove_entry(k)?;
        self.put(k, Arc::clone(&v));
        Some(v)
    }

    fn put(&mut self, k: K, v: Arc<Vec<u8>>) {
        // what the map itself needs per entry counts too: a part can be empty
        let size = |v: &Vec<u8>| v.len() + 128;
        if self.bytes + size(&v) > MAX_BYTES / 2 {
            self.old = std::mem::take(&mut self.new);
            self.bytes = 0;
        }
        self.bytes += size(&v);
        if let Some(before) = self.new.insert(k, v) {
            self.bytes -= size(&before);
        }
    }
}

type Shared<K> = Mutex<Option<Recent<K>>>;
static BLOBS: Shared<Oid> = Mutex::new(None);
static STREAMS: Shared<(Oid, Profile)> = Mutex::new(None);

fn get<K: Eq + Hash>(cache: &Shared<K>, k: &K) -> Option<Arc<Vec<u8>>> {
    cache.lock().unwrap_or_else(|e| e.into_inner()).as_mut()?.get(k)
}

fn put<K: Eq + Hash>(cache: &Shared<K>, k: K, v: &Arc<Vec<u8>>) {
    if v.len() <= MAX_PART {
        cache.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Recent::new).put(k, Arc::clone(v));
    }
}

/// The content of a blob read earlier in this command.
pub fn blob(id: Oid) -> Option<Arc<Vec<u8>>> {
    get(&BLOBS, &id)
}

pub fn keep_blob(id: Oid, data: &Arc<Vec<u8>>) {
    put(&BLOBS, id, data);
}

/// What `make` returns for this blob and compressor: the plain stream, with
/// no flush points or breaks of its own.
pub fn stream<E>(id: Oid, p: &Profile, make: impl FnOnce() -> Result<Vec<u8>, E>) -> Result<Arc<Vec<u8>>, E> {
    if let Some(v) = get(&STREAMS, &(id, *p)) {
        return Ok(v);
    }
    let v = Arc::new(make()?);
    put(&STREAMS, (id, *p), &v);
    Ok(v)
}

#[cfg(test)]
mod tests;
