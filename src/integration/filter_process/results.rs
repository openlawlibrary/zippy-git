//! Documents that were rebuilt before git asks for them.

use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::Mutex;
use std::time::Duration;

use crate::num::{to_i64, to_usize};
use crate::util::{self, Result};

/// Finished documents kept in memory until git asks for them; more go to files.
const MEMORY_BUDGET: u64 = 256 << 20;
/// Pointer text of delayed documents may take this much even when a test
/// sets the budget lower (0 writes every finished document to a file).
const PENDING_MIN: i64 = 64 << 20;

/// Finished rebuilds waiting for git: in memory within the budget,
/// otherwise in files of a temporary folder in the git dir.
pub struct Results {
    /// Where the folder for files is made.
    git_dir: PathBuf,
    /// The most bytes to keep in memory.
    budget: i64,
    /// What is held now; the worker threads add to it.
    state: Mutex<Held>,
}

/// What `Results` holds at the moment.
#[derive(Default)]
struct Held {
    /// Bytes of the documents kept in memory.
    in_memory: i64,
    /// The folder of the documents written to files, once there is one.
    folder: Option<PathBuf>,
    /// How many documents were written to files so far; names the next one.
    spilled: usize,
}

/// Where a finished document is.
pub enum Kept {
    /// In memory.
    Mem(Vec<u8>),
    /// In this file.
    Spilled(PathBuf),
}

impl Results {
    /// No documents yet; folders that a killed filter left in `git_dir` are removed.
    pub fn new(git_dir: &Path) -> Results {
        sweep_spills(git_dir);
        Results {
            git_dir: git_dir.to_path_buf(),
            budget: to_i64(to_usize(util::test_limit("ZIPPY_DELAY_MEMORY", MEMORY_BUDGET))),
            state: Mutex::default(),
        }
    }

    /// Whether `bytes` of pointer text may wait: they get as much room as finished documents.
    pub fn has_room_for(&self, bytes: i64) -> bool {
        bytes <= self.budget.max(PENDING_MIN)
    }

    /// Take a finished document, into memory or into a file.
    pub fn keep(&self, mut data: Vec<u8>) -> Result<Kept> {
        // The writer grows its buffer by doubling: without this a kept
        // document can hold 2-4x its length, past the budget.
        data.shrink_to_fit();
        let name = {
            let mut held = util::lock(&self.state);
            if held.in_memory + to_i64(data.len()) <= self.budget {
                held.in_memory += to_i64(data.len());
                return Ok(Kept::Mem(data));
            }
            held.spilled += 1;
            let number = held.spilled.to_string();
            let folder =
                held.folder.get_or_insert_with(|| self.git_dir.join(format!("zippy-delayed-{}", process::id())));
            fs::create_dir_all(&*folder)?;
            folder.join(number)
        };
        fs::write(&name, &data)?;
        Ok(Kept::Spilled(name))
    }

    /// Give a finished document back and free its place.
    pub fn take(&self, kept: Kept) -> Result<Vec<u8>> {
        match kept {
            Kept::Mem(bytes) => {
                util::lock(&self.state).in_memory -= to_i64(bytes.len());
                Ok(bytes)
            }
            Kept::Spilled(path) => {
                let bytes = fs::read(&path)?;
                util::best_effort(fs::remove_file(&path));
                Ok(bytes)
            }
        }
    }

    /// Remove the folder of files, if there is one.
    pub fn close(&self) {
        if let Some(dir) = &util::lock(&self.state).folder {
            util::best_effort(fs::remove_dir_all(dir));
        }
    }
}

/// Spill folders a killed filter left behind (whole documents inside):
/// those untouched for a day are removed.
fn sweep_spills(git_dir: &Path) {
    for entry in fs::read_dir(git_dir).into_iter().flatten().flatten() {
        let day = Duration::from_secs(24 * 3600);
        let old = |meta: Metadata| {
            meta.is_dir() && meta.modified().is_ok_and(|time| time.elapsed().is_ok_and(|age| age > day))
        };
        if entry.file_name().to_string_lossy().starts_with("zippy-delayed-") && entry.metadata().is_ok_and(old) {
            util::best_effort(fs::remove_dir_all(entry.path()));
        }
    }
}
