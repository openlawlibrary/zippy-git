//! Reading the parts of a document from its parts tree, within limits.

use std::collections::{HashMap, HashSet};
use std::iter;
use std::sync::{Arc, Mutex, MutexGuard};

use git2::{Oid, Repository};

use crate::document::reuse;
use crate::git::MODE_TREE;
use crate::limits;
use crate::num::to_u64;
use crate::storage::lfs;
use crate::util::{self, Error, Result};

/// One file of a parts tree.
struct PartFile {
    /// its content, shared with the cache in `reuse`
    #[expect(clippy::rc_buffer, reason = "Shared with the cache in `reuse`; `Arc<[u8]>` would copy every part")]
    data: Arc<Vec<u8>>,
    /// its blob; None for content from LFS
    blob: Option<Oid>,
}

/// Documents with more bytes of parts than this are rebuilt one at a time,
/// whatever the number of checkout threads: each is in memory whole.
const LARGE_DOCUMENT: u64 = 64 << 20;
/// Held by the one large document that is being rebuilt.
static ONE_LARGE: Mutex<()> = Mutex::new(());

/// The parts a document is rebuilt from, by path.
pub struct Parts {
    /// the files read, by their path in the tree
    files: HashMap<String, PartFile>,
    /// held by a large document until its parts are dropped
    _large: Option<MutexGuard<'static, ()>>,
}

impl Parts {
    /// The bytes of the part at this path.
    pub fn get(&self, name: &str) -> Option<&[u8]> {
        self.files.get(name).map(|part| &part.data[..])
    }

    /// The same, with an error when the tree does not have it.
    pub fn need(&self, name: &str) -> Result<&[u8]> {
        self.get(name).ok_or_else(|| Error::new(format!("parts tree has no {name}")))
    }

    /// The blob of the part at this path; None for content from LFS.
    pub fn blob(&self, name: &str) -> Option<Oid> {
        self.files.get(name)?.blob
    }
}

/// The files of a parts tree that `wanted` names, in memory; LFS parts
/// resolved in one batch. Nothing else in the tree is opened: the tree is
/// whatever the pointer's author chose.
pub fn read_parts(repo: &Repository, tree: &git2::Tree, wanted: &HashSet<String>) -> Result<Parts> {
    if wanted.iter().any(|paths| paths.bytes().filter(|&byte| byte == b'/').count() > limits::MAX_NAME_DEPTH + 4) {
        return Err(Error::new("an entry name has more folder levels than a parts tree can".into()));
    }
    // every folder above a wanted path
    let folders: HashSet<&str> = wanted
        .iter()
        .flat_map(|path| iter::successors(path.rsplit_once('/'), |(folder, _)| folder.rsplit_once('/')))
        .map(|(folder, _)| folder)
        .collect();
    // every folder the entries name is entered once; a tree that lists one
    // name many times does not get more visits than that
    let budget = Budget { files: limits::MAX_PARTS, trees: folders.len(), bytes: limits::MAX_PARTS_BYTES };
    let mut reader = PartReader {
        repo,
        odb: repo.odb()?,
        wanted,
        folders,
        budget,
        parts: HashMap::new(),
        large: None,
        pending: Vec::new(),
        place: HashMap::new(),
    };
    reader.walk(tree, "")?;
    reader.finish()
}

/// What a document may still read. A parts tree is named by the pointer, so
/// by whoever wrote the commit: its depth, its number of files and its bytes
/// are all limited, and a subtree listed many times counts every time.
struct Budget {
    /// files it may still open
    files: usize,
    /// folders it may still enter
    trees: usize,
    /// bytes its parts may still take in memory
    bytes: u64,
}

/// The error for a tree that is past its budget of files or bytes.
fn too_big() -> Error {
    Error::new(format!(
        "its parts tree holds more than {} files or {} MiB, the most a document can need",
        limits::MAX_PARTS,
        limits::MAX_PARTS_BYTES >> 20
    ))
}

/// What an LFS pointer names: the object's sha256 and its size.
type LfsKey = (String, u64);

/// `read_parts` at work: what it looks for and what it has so far.
struct PartReader<'repo> {
    /// where the parts tree is stored
    repo: &'repo Repository,
    /// the same repository's objects
    odb: git2::Odb<'repo>,
    /// the paths to read
    wanted: &'repo HashSet<String>,
    /// the folders that lead to them
    folders: HashSet<&'repo str>,
    /// what may still be read
    budget: Budget,
    /// the parts read so far, by path
    parts: HashMap<String, PartFile>,
    /// taken once the document turns out to be a large one
    large: Option<MutexGuard<'static, ()>>,
    /// LFS objects still to fetch, each with the paths that hold it
    pending: Vec<(LfsKey, Vec<String>)>,
    /// where in `pending` an object is
    place: HashMap<LfsKey, usize>,
}

impl PartReader<'_> {
    /// Reads the wanted files of `tree`, whose own path is `prefix`, and of the folders in it.
    #[expect(clippy::indexing_slicing, reason = "`place` holds positions in `pending`, which only grows")]
    fn walk(&mut self, tree: &git2::Tree, prefix: &str) -> Result<()> {
        for entry in tree {
            let name = String::from_utf8_lossy(entry.name_bytes());
            let path = format!("{prefix}{name}");
            let is_dir = entry.filemode() == MODE_TREE;
            if (is_dir && !self.folders.contains(path.as_str())) || (!is_dir && !self.wanted.contains(&path)) {
                continue;
            }
            if is_dir {
                if self.budget.trees == 0 {
                    return Err(Error::new("its parts tree lists a folder more than once".into()));
                }
                self.budget.trees -= 1;
                let sub = self.repo.find_tree(entry.id())?;
                self.walk(&sub, &format!("{path}/"))?;
                continue;
            }
            let data = self.read_file(entry.id())?;
            match lfs::parse_pointer(&data) {
                Some(ptr) => {
                    if let Some(&i) = self.place.get(&ptr) {
                        self.pending[i].1.push(path);
                    } else {
                        self.place.insert(ptr.clone(), self.pending.len());
                        self.pending.push((ptr, vec![path]));
                    }
                }
                None => {
                    self.parts.insert(path, PartFile { data, blob: Some(entry.id()) });
                }
            }
        }
        Ok(())
    }

    /// The content of one blob, within the budget.
    #[expect(clippy::rc_buffer, reason = "Shared with the cache in `reuse`; `Arc<[u8]>` would copy every part")]
    fn read_file(&mut self, id: Oid) -> Result<Arc<Vec<u8>>> {
        let known = reuse::blob(id);
        let size = match &known {
            Some(bytes) => to_u64(bytes.len()),
            None => to_u64(self.odb.read_header(id)?.0),
        };
        if self.budget.files == 0 || size > self.budget.bytes {
            return Err(too_big());
        }
        self.budget.files -= 1;
        self.budget.bytes -= size;
        wait_if_large(self.budget.bytes, &mut self.large);
        if let Some(bytes) = known {
            return Ok(bytes);
        }
        let bytes = Arc::new(self.odb.read(id)?.data().to_vec());
        reuse::keep_blob(id, &bytes);
        Ok(bytes)
    }

    /// Fetches what is in LFS; then the parts are complete.
    fn finish(mut self) -> Result<Parts> {
        if !self.pending.is_empty() {
            let objects: Vec<LfsKey> = self.pending.iter().map(|(key, _)| key.clone()).collect();
            // an LFS part's bytes are counted where they are copied, once per path
            for ((_, size), paths) in &self.pending {
                let all = size.saturating_mul(to_u64(paths.len()));
                if all > self.budget.bytes {
                    return Err(too_big());
                }
                self.budget.bytes -= all;
            }
            wait_if_large(self.budget.bytes, &mut self.large);
            let mut contents = lfs::resolve_all(self.repo, &objects)?;
            for ((oid, _), paths) in self.pending {
                let content = contents
                    .remove(&oid)
                    .ok_or_else(|| Error::new(format!("LFS object {oid} could not be fetched")))?;
                let data = Arc::new(content);
                for path in paths {
                    self.parts.insert(path, PartFile { data: Arc::clone(&data), blob: None });
                }
            }
        }
        Ok(Parts { files: self.parts, _large: self.large })
    }
}

/// Called with the bytes a document may still use, before it reads more.
/// Nothing else is locked at that moment, so the wait always ends.
fn wait_if_large(left: u64, large: &mut Option<MutexGuard<'static, ()>>) {
    if large.is_none() && limits::MAX_PARTS_BYTES.saturating_sub(left) > LARGE_DOCUMENT {
        *large = Some(util::lock(&ONE_LARGE));
    }
}
