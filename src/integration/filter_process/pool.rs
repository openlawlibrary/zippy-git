//! The threads that rebuild delayed documents, each with its own repository.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::Builder;

use git2::Repository;

use crate::document::smudge;
use crate::integration::filter_process::results::{Kept, Results};
use crate::storage::container::Fetching;
use crate::threads;
use crate::util::{self, Error, Result};

/// A document to rebuild.
pub struct Job {
    /// its path
    pub path: String,
    /// the text of its pointer
    pub pointer: Vec<u8>,
}

/// A document the threads are done with.
pub struct Done {
    /// its path
    pub path: String,
    /// where it is, or why the rebuild failed
    pub result: Result<Kept>,
}

/// The threads that rebuild delayed documents.
pub struct Pool {
    /// Documents to rebuild; dropping it ends the threads.
    pub jobs: Sender<Job>,
    /// Documents that are finished.
    pub done: Receiver<Done>,
}

impl Pool {
    /// Start `threads` threads.
    pub fn new(threads: usize, results: &Arc<Results>, repo_path: &Path) -> Result<Pool> {
        let (jobs, queue) = channel::<Job>();
        let (finished, done) = channel::<Done>();
        let shared_queue = Arc::new(Mutex::new(queue));
        for _ in 0..threads {
            let worker = Worker {
                queue: Arc::clone(&shared_queue),
                finished: finished.clone(),
                results: Arc::clone(results),
                repo_path: repo_path.to_path_buf(),
            };
            Builder::new().name("zippy-smudge".into()).spawn(move || worker.run())?;
        }
        Ok(Pool { jobs, done })
    }
}

/// One thread of the pool.
struct Worker {
    /// The documents to rebuild, shared by all workers.
    queue: Arc<Mutex<Receiver<Job>>>,
    /// Where finished documents go.
    finished: Sender<Done>,
    /// Keeps the rebuilt documents until git asks for them.
    results: Arc<Results>,
    /// The git dir: a repository cannot be shared between threads.
    repo_path: PathBuf,
}

impl Worker {
    /// Rebuild documents until the pool is dropped.
    fn run(self) {
        threads::set_serial();
        let opened = Repository::open(&self.repo_path).map_err(Error::from);
        loop {
            let job = util::lock(&self.queue).recv();
            let Ok(Job { path, pointer }) = job else { break };
            let result = opened.as_ref().map_err(Error::clone).and_then(|repo| {
                let bytes = util::guard(|| smudge::smudge_bytes(repo, &path, &pointer, Fetching::OncePerProcess))?;
                self.results.keep(bytes)
            });
            if self.finished.send(Done { path, result }).is_err() {
                break;
            }
        }
    }
}
