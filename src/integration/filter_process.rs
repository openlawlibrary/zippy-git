//! The long-running filter (gitattributes(5) "Long
//! Running Filter Process", version 2: clean, smudge, delay). Delayed
//! documents are rebuilt by worker threads, each with its own repository.

mod packets;
mod pool;
mod results;
mod stdout;

use std::collections::{HashMap, HashSet};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::sync::Arc;

use git2::Repository;

use crate::document::clean::{self, Cleaned};
use crate::document::smudge::{self, Failure};
use crate::integration::filter_process::packets::{PacketReader, PacketWriter};
use crate::integration::filter_process::pool::{Done, Job, Pool};
use crate::integration::filter_process::results::{Kept, Results};
use crate::integration::filter_process::stdout::private_stdout;
use crate::integration::{hooks, setup};
use crate::num::to_i64;
use crate::pointer;
use crate::storage::container::{self, Fetching, StagedVersion};
use crate::text;
use crate::threads;
use crate::util::{self, Error, Result};
use crate::{git, log};

/// The `key=value` lines of a request.
fn keys(lines: &[String]) -> HashMap<String, String> {
    lines
        .iter()
        .filter_map(|line| line.split_once('=').map(|(key, value)| (key.to_owned(), value.to_owned())))
        .collect()
}

/// The conversation with one git command.
struct Filter<R: Read, W: Write> {
    /// git's requests.
    input: PacketReader<R>,
    /// The answers.
    output: PacketWriter<W>,
    /// The repository git is working on.
    repo: Repository,
    /// How many threads may rebuild documents.
    jobs: usize,
    /// The threads, started with the first delayed document.
    pool: Option<Pool>,
    /// Paths git was told to ask for later, not finished yet.
    delayed: HashSet<String>,
    /// Finished documents that git was told of and has not collected.
    ready: HashMap<String, Result<Kept>>,
    /// The pointer text of delayed documents, written in place of one that fails.
    pointers: HashMap<String, Vec<u8>>,
    /// bytes of pointer text held for delayed documents
    pending_bytes: i64,
    /// The documents that could not be rebuilt.
    failures: Vec<Failure>,
    /// The versions clean stored, recorded after the last request.
    new_versions: Vec<StagedVersion>,
    /// Whether git can wait for documents.
    can_delay: bool,
    /// Finished documents, kept until git collects them.
    results: Arc<Results>,
}

impl<R: Read, W: Write> Filter<R, W> {
    /// Agree on the protocol's version and on what both sides can do.
    fn handshake(&mut self) -> Result<()> {
        let hello = self.input.text_list()?.unwrap_or_default();
        if !hello.iter().any(|line| line == "git-filter-client") || !hello.iter().any(|line| line == "version=2") {
            return Err(Error::new(format!("unexpected handshake {hello:?}")));
        }
        self.output.text(&["git-filter-server".into(), "version=2".into()])?;
        self.output.end_list()?;
        self.output.done()?;
        let offered = self.input.text_list()?.unwrap_or_default();
        let mut mine = vec!["capability=clean".to_owned(), "capability=smudge".to_owned()];
        if self.jobs > 1 {
            mine.push("capability=delay".into());
        }
        let caps: Vec<String> = mine.into_iter().filter(|capability| offered.contains(capability)).collect();
        self.can_delay = caps.iter().any(|capability| capability == "capability=delay");
        self.output.text(&caps)?;
        self.output.end_list()?;
        self.output.done()
    }

    /// Answer with a status alone.
    fn status(&mut self, text: &str) -> Result<()> {
        self.output.text(&[format!("status={text}")])?;
        self.output.end_list()?;
        self.output.done()
    }

    /// Answer with a document.
    fn success(&mut self, data: &[u8]) -> Result<()> {
        self.output.text(&["status=success".into()])?;
        self.output.end_list()?;
        self.output.content(data)?;
        self.output.end_list()?;
        self.output.done()
    }

    /// Answer requests until git closes its end.
    fn run(&mut self) -> Result<()> {
        self.handshake()?;
        loop {
            let Some(lines) = self.input.text_list()? else { return Ok(()) };
            let request = keys(&lines);
            let command = request.get("command").cloned().unwrap_or_default();
            if command == "list_available_blobs" {
                self.list_available()?;
                continue;
            }
            let path = request.get("pathname").cloned().unwrap_or_else(|| "<unknown>".into());
            let data = self.input.content()?;
            match command.as_str() {
                "clean" => {
                    log::use_command("clean");
                    self.clean(&path, &data)?;
                }
                "smudge" => {
                    log::use_command("smudge");
                    self.smudge(&path, data, request.get("can-delay").is_some_and(|value| value == "1"))?;
                }
                _ => {
                    crate::error!("unknown command {}", text::quoted(&command));
                    self.status("error")?;
                }
            }
        }
    }

    /// Turn a document into its pointer.
    fn clean(&mut self, path: &str, data: &[u8]) -> Result<()> {
        if let Ok(mut index) = self.repo.index() {
            util::best_effort(index.read(false));
        }
        let cleaned = util::guard(|| Ok(clean::clean_bytes(&self.repo, path, data)))
            .unwrap_or_else(|err| Err(clean::CleanError::Failed(err)));
        match cleaned {
            Ok(Cleaned { data: content, new }) => {
                self.new_versions.extend(new);
                self.success(&content)
            }
            Err(err) => {
                let msg = match err {
                    clean::CleanError::Refused(message) => message,
                    clean::CleanError::Failed(cause) => cause.message,
                };
                crate::error!("{path}: {msg}");
                eprintln!("[zippy] failed to clean {}: {msg}", text::one_line(path));
                self.status("error")
            }
        }
    }

    /// Turn a pointer into its document, now or in the background.
    fn smudge(&mut self, path: &str, data: Vec<u8>, can_delay: bool) -> Result<()> {
        if let Some(result) = self.ready.remove(path) {
            let pointer = self.pointers.remove(path).unwrap_or_default();
            self.pending_bytes -= 2 * to_i64(pointer.len());
            return match result.and_then(|kept| self.results.take(kept)) {
                Ok(bytes) => self.success(&bytes),
                Err(err) => self.smudge_failed(path, &pointer, err),
            };
        }
        // git is given back the name it sent: one that is not UTF-8 cannot be
        // (it is kept in its lossy form), so such a document is not delayed
        // The pointer text of a delayed document is held (twice while it is
        // queued) until git collects it, and git collects after sending
        // every request: past the budget documents are rebuilt at once.
        let room = self.results.has_room_for(self.pending_bytes + 2 * to_i64(data.len()));
        if can_delay && self.can_delay && room && !path.contains('\u{FFFD}') && self.parts_are_here(&data) {
            let pool = match self.pool.take() {
                Some(pool) => pool,
                None => Pool::new(self.jobs, &self.results, self.repo.path())?,
            };
            self.pool
                .insert(pool)
                .jobs
                .send(Job { path: path.to_owned(), pointer: data.clone() })
                .map_err(|_err| Error::new("smudge threads are gone".into()))?;
            self.delayed.insert(path.to_owned());
            self.pending_bytes += 2 * to_i64(data.len());
            self.pointers.insert(path.to_owned(), data);
            return self.status("delayed");
        }
        match util::guard(|| smudge::smudge_bytes(&self.repo, path, &data, Fetching::OncePerProcess)) {
            Ok(out) => self.success(&out),
            Err(err) => self.smudge_failed(path, &data, err),
        }
    }

    /// git gets the pointer text in place of the document, and `finish` reports why.
    fn smudge_failed(&mut self, path: &str, pointer: &[u8], error: Error) -> Result<()> {
        crate::error!("{path}: {error}");
        self.failures.push(Failure { path: path.to_owned(), error });
        self.success(pointer)
    }

    /// Whether the document's parts tree is in this repository. One that has to
    /// be fetched first is rebuilt at once, and its fetch brings those of the others.
    fn parts_are_here(&self, data: &[u8]) -> bool {
        pointer::tree_of_pointer(data).is_some_and(|oid| self.repo.find_tree(oid).is_ok())
    }

    /// Tell git which delayed documents are finished.
    fn list_available(&mut self) -> Result<()> {
        let mut got = Vec::new();
        if let Some(pool) = &self.pool {
            // nothing to say yet: wait for one, git asks again until it has all
            if !self.delayed.is_empty() {
                got.push(pool.done.recv().map_err(|_err| Error::new("smudge threads are gone".into()))?);
            }
            got.extend(pool.done.try_iter());
        }
        let mut done: Vec<String> = Vec::new();
        for Done { path, result } in got {
            self.delayed.remove(&path);
            self.ready.insert(path.clone(), result);
            done.push(path);
        }
        let lines: Vec<String> = done.iter().map(|path| format!("pathname={path}")).collect();
        self.output.text(&lines)?;
        self.output.end_list()?;
        self.status("success")
    }

    /// Tidy up after the last request, and report the documents that failed.
    fn finish(&mut self) {
        self.pool = None;
        self.results.close();
        after_clean(&self.repo, &self.new_versions);
        if !self.failures.is_empty() {
            eprint!("{}", smudge::failure_report(&self.failures));
        }
    }
}

/// After the last document of a command: keep the parts that clean stored, and
/// say so when no hook is there to publish them.
pub fn after_clean(repo: &Repository, new_versions: &[StagedVersion]) {
    clean::record_new_versions(repo, new_versions);
    if !new_versions.is_empty()
        && let Some(folder) = repo.workdir()
    {
        hooks::warn_if_hooks_inactive(folder);
    }
    util::best_effort(container::fold_tracking(repo));
}

/// `git zippy filter-process`; returns the exit code.
pub fn main() -> i32 {
    log::use_command("smudge");
    let run = || -> Result<()> {
        // The protocol gets a private copy of stdout; stdout becomes stderr.
        let writer = PacketWriter { output: BufWriter::with_capacity(1 << 16, private_stdout()?) };
        let reader = PacketReader { input: BufReader::with_capacity(1 << 16, io::stdin().lock()) };
        let repo = git::discover()?;
        setup::ensure_repo(&git::workdir(&repo));
        let results = Arc::new(Results::new(repo.path()));
        let mut filter = Filter {
            input: reader,
            output: writer,
            repo,
            jobs: threads::jobs(),
            pool: None,
            delayed: HashSet::new(),
            ready: HashMap::new(),
            pointers: HashMap::new(),
            pending_bytes: 0,
            failures: Vec::new(),
            new_versions: Vec::new(),
            can_delay: false,
            results,
        };
        let result = filter.run();
        filter.finish();
        result
    };
    match run() {
        Ok(()) => 0,
        Err(err) => {
            crate::error!("filter process failed: {err}");
            eprintln!("[zippy] filter process failed: {err}");
            1
        }
    }
}
