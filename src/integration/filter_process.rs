//! The long-running filter (gitattributes(5) "Long
//! Running Filter Process", version 2: clean, smudge, delay). Delayed
//! documents are rebuilt by worker threads, each with its own repository.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, Metadata};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, Builder};
use std::time::Duration;
use std::{env, process, result, str};

use git2::Repository;

use crate::document::{clean, pointer, smudge};
use crate::integration::setup;
use crate::log;
use crate::num::{to_i64, to_u64, to_usize};
use crate::storage::container;
use crate::util::{self, Error, Result, env_int};

/// The most bytes git accepts in one packet.
const MAX_PKT_DATA: usize = 65516;
/// Finished documents kept in memory until git asks for them; more go to files.
const MEMORY_BUDGET: i64 = 256 << 20;
/// Rebuilding even small documents in parallel is faster from ten on, and no
/// slower for one (measured with 1, 10, 100 and 20,000 documents).
const DELAY_MIN_BYTES: i64 = 0;
/// More threads made a checkout of 20,000 documents slower on 12 CPUs:
/// they wait for libgit2's lock on the pack files.
const MAX_DEFAULT_JOBS: usize = 8;

/// How many threads rebuild documents unless `ZIPPY_JOBS` says otherwise.
fn default_jobs() -> i64 {
    to_i64(thread::available_parallelism().map_or(1, |n| n.get().min(MAX_DEFAULT_JOBS)))
}

/// One packet of git's pkt-line format.
enum Pkt {
    /// Its content.
    Data(Vec<u8>),
    /// The packet `0000`, which ends a list.
    Flush,
    /// git has closed its end.
    Eof,
}

/// Reads what git sends.
struct PktReader<R: Read> {
    /// This program's standard input; bytes in the tests.
    input: R,
}

impl<R: Read> PktReader<R> {
    /// The next packet.
    fn packet(&mut self) -> Result<Pkt> {
        let mut head = Vec::with_capacity(4);
        self.input.by_ref().take(4).read_to_end(&mut head)?;
        if head.is_empty() {
            return Ok(Pkt::Eof);
        }
        if head.len() < 4 {
            return Err(Error("truncated pkt-line header".into()));
        }
        let n = usize::from_str_radix(str::from_utf8(&head).map_err(|_err| Error("bad pkt-line header".into()))?, 16)
            .map_err(|_err| Error("bad pkt-line header".into()))?;
        if n == 0 {
            return Ok(Pkt::Flush);
        }
        if n < 4 {
            return Err(Error(format!("bad pkt-line length {n}")));
        }
        let mut data = vec![0_u8; n - 4];
        self.input.read_exact(&mut data).map_err(|_err| Error("truncated pkt-line".into()))?;
        Ok(Pkt::Data(data))
    }

    /// Text packets up to the next flush; None at the end of input.
    fn text_list(&mut self) -> Result<Option<Vec<String>>> {
        let mut out = Vec::new();
        loop {
            match self.packet()? {
                Pkt::Eof => {
                    return if out.is_empty() { Ok(None) } else { Err(Error("unexpected end of input".into())) };
                }
                Pkt::Flush => return Ok(Some(out)),
                // A file name need not be UTF-8; the name is used for messages
                // and attribute and index lookups, never to open the file.
                Pkt::Data(line) => {
                    // exactly the line's own LF: a name may end in one
                    let text = line.strip_suffix(b"\n").unwrap_or(&line);
                    out.push(String::from_utf8_lossy(text).into_owned());
                }
            }
        }
    }

    /// The document that follows, up to the next flush.
    fn content(&mut self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        loop {
            match self.packet()? {
                Pkt::Eof => return Err(Error("unexpected end of input".into())),
                Pkt::Flush => return Ok(out),
                Pkt::Data(bytes) => out.extend_from_slice(&bytes),
            }
        }
    }
}

/// Writes what git reads.
struct PktWriter<W: Write> {
    /// What standard output was at the start; bytes in the tests.
    output: W,
}

impl<W: Write> PktWriter<W> {
    /// One packet per line, each with its LF.
    fn text(&mut self, lines: &[String]) -> Result<()> {
        for line in lines {
            let data = format!("{line}\n");
            write!(self.output, "{:04x}", data.len() + 4)?;
            self.output.write_all(data.as_bytes())?;
        }
        Ok(())
    }
    /// The packet that ends a list.
    fn flush_pkt(&mut self) -> Result<()> {
        self.output.write_all(b"0000")?;
        Ok(())
    }
    /// A document, in packets as large as git takes, and the flush after it.
    fn content(&mut self, data: &[u8]) -> Result<()> {
        for chunk in data.chunks(MAX_PKT_DATA) {
            write!(self.output, "{:04x}", chunk.len() + 4)?;
            self.output.write_all(chunk)?;
        }
        self.flush_pkt()
    }
    /// Hand everything written so far to git, which waits for it.
    fn done(&mut self) -> Result<()> {
        self.output.flush()?;
        Ok(())
    }
}

/// The `key=value` lines of a request.
fn keys(lines: &[String]) -> HashMap<String, String> {
    lines
        .iter()
        .filter_map(|line| line.split_once('=').map(|(key, value)| (key.to_owned(), value.to_owned())))
        .collect()
}

/// Finished rebuilds waiting for git: in memory within the budget,
/// otherwise in files of a temporary folder in the git dir.
struct Results {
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

/// Pointer text of delayed documents may take this much even when the
/// result budget is set lower (`ZIPPY_DELAY_MEMORY=0` spills every result).
const PENDING_MIN: i64 = 64 << 20;

/// Where a finished document is.
enum Kept {
    /// In memory.
    Mem(Vec<u8>),
    /// In this file.
    Spilled(PathBuf),
}

impl Results {
    /// Take a finished document, into memory or into a file.
    fn keep(&self, mut data: Vec<u8>) -> Result<Kept> {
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
    fn take(&self, kept: Kept) -> Result<Vec<u8>> {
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
    fn close(&self) {
        if let Some(dir) = &util::lock(&self.state).folder {
            util::best_effort(fs::remove_dir_all(dir));
        }
    }
}

/// A finished document: its path, and where it is or why the rebuild failed.
type Done = (String, result::Result<Kept, String>);

/// A document to rebuild: its path and its pointer text.
type Job = (String, Vec<u8>);

/// The threads that rebuild delayed documents.
struct Pool {
    /// Documents to rebuild; dropping it ends the threads.
    jobs: Sender<Job>,
    /// Documents that are finished.
    done: Receiver<Done>,
}

impl Pool {
    /// Start `threads` threads.
    fn new(threads: usize, results: &Arc<Results>, repo_path: &Path) -> Result<Pool> {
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
        util::set_serial();
        let opened = Repository::open(&self.repo_path).map_err(|err| err.message().to_owned());
        loop {
            let job = util::lock(&self.queue).recv();
            let Ok((path, data)) = job else { break };
            let result = opened.as_ref().map_err(String::clone).and_then(|repo| {
                util::guard(|| smudge::smudge_bytes(Some(repo), &path, &data))
                    .and_then(|bytes| self.results.keep(bytes))
                    .map_err(|err| err.0)
            });
            if self.finished.send((path, result)).is_err() {
                break;
            }
        }
    }
}

/// The bytes of all parts in `tree`, or some number of at least `limit`.
fn parts_size(repo: &Repository, odb: &git2::Odb, tree: &git2::Tree, limit: u64) -> Result<u64> {
    let mut left = util::MAX_PARTS;
    parts_size_at(repo, odb, tree, limit, 0, &mut left, &mut HashMap::new())
}

/// `known`: sizes of the blobs and of the subtrees walked to their end. A
/// tree that lists one subtree many times costs one walk (a quarter of a
/// million object reads took over a minute on Windows).
fn parts_size_at(
    repo: &Repository,
    odb: &git2::Odb,
    tree: &git2::Tree,
    limit: u64,
    depth: usize,
    left: &mut usize,
    known: &mut HashMap<git2::Oid, u64>,
) -> Result<u64> {
    // no parts tree is this deep or has this many entries; the rebuild itself
    // decides what to do with one that is
    if depth > util::MAX_NAME_DEPTH + 4 {
        return Ok(0);
    }
    let mut total = 0_u64;
    for entry in tree {
        if *left == 0 {
            break;
        }
        if let Some(size) = known.get(&entry.id()) {
            total = total.saturating_add(*size);
        } else if entry.filemode() == 0o040_000 {
            *left -= 1;
            let before = *left;
            let want = limit.saturating_sub(total);
            let size = parts_size_at(repo, odb, &repo.find_tree(entry.id())?, want, depth + 1, left, known)?;
            // whole only when neither limit cut the walk short
            if size < want && (*left > 0 || before == 0) && depth < util::MAX_NAME_DEPTH + 4 {
                known.insert(entry.id(), size);
            }
            total = total.saturating_add(size);
        } else {
            *left -= 1;
            let size = to_u64(odb.read_header(entry.id())?.0);
            known.insert(entry.id(), size);
            total = total.saturating_add(size);
        }
        if total >= limit {
            break;
        }
    }
    Ok(total)
}

/// The conversation with one git command.
struct Filter<R: Read, W: Write> {
    /// git's requests.
    input: PktReader<R>,
    /// The answers.
    output: PktWriter<W>,
    /// The repository git is working on.
    repo: Repository,
    /// How many threads may rebuild documents.
    jobs: usize,
    /// The threads, started with the first delayed document.
    pool: Option<Pool>,
    /// Paths git was told to ask for later, not finished yet.
    delayed: HashSet<String>,
    /// Finished documents that git was told of and has not collected.
    ready: HashMap<String, result::Result<Kept, String>>,
    /// The pointer text of delayed documents, written in place of one that fails.
    pointers: HashMap<String, Vec<u8>>,
    /// bytes of pointer text held for delayed documents
    pending_bytes: i64,
    /// Path and reason of every document that could not be rebuilt.
    failures: Vec<(String, String)>,
    /// Whether git can wait for documents.
    can_delay: bool,
    /// Documents with fewer bytes of parts than this are rebuilt at once.
    delay_min: i64,
    /// Finished documents, kept until git collects them.
    results: Arc<Results>,
}

impl<R: Read, W: Write> Filter<R, W> {
    /// Agree on the protocol's version and on what both sides can do.
    fn handshake(&mut self) -> Result<()> {
        let hello = self.input.text_list()?.unwrap_or_default();
        if !hello.iter().any(|line| line == "git-filter-client") || !hello.iter().any(|line| line == "version=2") {
            return Err(Error(format!("unexpected handshake {hello:?}")));
        }
        self.output.text(&["git-filter-server".into(), "version=2".into()])?;
        self.output.flush_pkt()?;
        self.output.done()?;
        let offered = self.input.text_list()?.unwrap_or_default();
        let mut mine = vec!["capability=clean".to_owned(), "capability=smudge".to_owned()];
        if self.jobs > 1 {
            mine.push("capability=delay".into());
        }
        let caps: Vec<String> = mine.into_iter().filter(|capability| offered.contains(capability)).collect();
        self.can_delay = caps.iter().any(|capability| capability == "capability=delay");
        self.output.text(&caps)?;
        self.output.flush_pkt()?;
        self.output.done()
    }

    /// Answer with a status alone.
    fn status(&mut self, text: &str) -> Result<()> {
        self.output.text(&[format!("status={text}")])?;
        self.output.flush_pkt()?;
        self.output.done()
    }

    /// Answer with a document.
    fn success(&mut self, data: &[u8]) -> Result<()> {
        self.output.text(&["status=success".into()])?;
        self.output.flush_pkt()?;
        self.output.content(data)?;
        self.output.flush_pkt()?;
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
                    crate::error!("unknown command {}", pointer::py_repr(&command));
                    self.status("error")?;
                }
            }
        }
    }

    /// Turn a document into its pointer.
    fn clean(&mut self, path: &str, data: &[u8]) -> Result<()> {
        if let Ok(mut idx) = self.repo.index() {
            util::best_effort(idx.read(false));
        }
        let cleaned = util::guard(|| Ok(clean::clean_bytes(&self.repo, path, data)))
            .unwrap_or_else(|err| Err(clean::CleanError::Failed(err)));
        match cleaned {
            Ok(out) => self.success(&out),
            Err(err) => {
                let msg = match err {
                    clean::CleanError::Refused(message) => message,
                    clean::CleanError::Failed(cause) => cause.0,
                };
                crate::error!("{path}: {msg}");
                eprintln!("[zippy] failed to clean {}: {msg}", util::quote(path));
                self.status("error")
            }
        }
    }

    /// Turn a pointer into its document, now or in the background.
    fn smudge(&mut self, path: &str, data: Vec<u8>, can_delay: bool) -> Result<()> {
        if let Some(result) = self.ready.remove(path) {
            let pointer = self.pointers.remove(path).unwrap_or_default();
            self.pending_bytes -= 2 * to_i64(pointer.len());
            let out = result.and_then(|kept| self.results.take(kept).map_err(|err| err.0));
            return match out {
                Ok(bytes) => self.success(&bytes),
                Err(message) => self.smudge_failed(path, &pointer, message),
            };
        }
        // git is given back the name it sent: one that is not UTF-8 cannot be
        // (it is kept in its lossy form), so such a document is not delayed
        // The pointer text of a delayed document is held (twice while it is
        // queued) until git collects it, and git collects after sending
        // every request: past the budget documents are rebuilt at once.
        let room = self.pending_bytes + 2 * to_i64(data.len()) <= self.results.budget.max(PENDING_MIN);
        if can_delay && self.can_delay && room && !path.contains('\u{FFFD}') && self.worth_delaying(&data) {
            let pool = match self.pool.take() {
                Some(pool) => pool,
                None => Pool::new(self.jobs, &self.results, self.repo.path())?,
            };
            self.pool
                .insert(pool)
                .jobs
                .send((path.to_owned(), data.clone()))
                .map_err(|_err| Error("smudge threads are gone".into()))?;
            self.delayed.insert(path.to_owned());
            self.pending_bytes += 2 * to_i64(data.len());
            self.pointers.insert(path.to_owned(), data);
            return self.status("delayed");
        }
        match util::guard(|| smudge::smudge_bytes(Some(&self.repo), path, &data)) {
            Ok(out) => self.success(&out),
            Err(err) => self.smudge_failed(path, &data, err.0),
        }
    }

    /// git gets the pointer text in place of the document, and `finish` reports why.
    fn smudge_failed(&mut self, path: &str, pointer: &[u8], message: String) -> Result<()> {
        crate::error!("{path}: {message}");
        self.failures.push((path.to_owned(), message));
        self.success(pointer)
    }

    /// Whether the document's parts are large enough for the background.
    fn worth_delaying(&self, data: &[u8]) -> bool {
        let Some(text) = pointer::tree_of_pointer(data) else { return false };
        let Ok(oid) = git2::Oid::from_str(&text) else { return false };
        let Ok(tree) = self.repo.find_tree(oid) else { return false };
        let Ok(odb) = self.repo.odb() else { return false };
        let limit = to_u64(self.delay_min.max(0));
        parts_size(&self.repo, &odb, &tree, limit).is_ok_and(|start| start >= limit)
    }

    /// Tell git which delayed documents are finished.
    fn list_available(&mut self) -> Result<()> {
        let mut got = Vec::new();
        if let Some(pool) = &self.pool {
            // nothing to say yet: wait for one, git asks again until it has all
            if !self.delayed.is_empty() {
                got.push(pool.done.recv().map_err(|_err| Error("smudge threads are gone".into()))?);
            }
            got.extend(pool.done.try_iter());
        }
        let mut done: Vec<String> = Vec::new();
        for (path, result) in got {
            self.delayed.remove(&path);
            self.ready.insert(path.clone(), result);
            done.push(path);
        }
        let lines: Vec<String> = done.iter().map(|path| format!("pathname={path}")).collect();
        self.output.text(&lines)?;
        self.output.flush_pkt()?;
        self.status("success")
    }

    /// Tidy up after the last request, and report the documents that failed.
    fn finish(&mut self) {
        self.pool = None;
        self.results.close();
        clean::record_new_trees(&self.repo);
        util::best_effort(container::fold_tracking(&self.repo));
        if !self.failures.is_empty() {
            eprint!("{}", smudge::failure_report(&self.failures));
        }
    }
}

/// Spill folders a killed filter left behind (whole documents inside):
/// those untouched for a day are removed. Returns `git_dir`.
fn sweep_spills(git_dir: &Path) -> PathBuf {
    for entry in fs::read_dir(git_dir).into_iter().flatten().flatten() {
        let day = Duration::from_secs(24 * 3600);
        let old = |meta: Metadata| {
            meta.is_dir() && meta.modified().is_ok_and(|time| time.elapsed().is_ok_and(|age| age > day))
        };
        if entry.file_name().to_string_lossy().starts_with("zippy-delayed-") && entry.metadata().is_ok_and(old) {
            util::best_effort(fs::remove_dir_all(entry.path()));
        }
    }
    git_dir.to_path_buf()
}

/// The repository git is working on. git runs filters and hooks with
/// `GIT_DIR` set when the repository is not simply above the current folder
/// (`git --git-dir=X --work-tree=Y`, `git -C`, some worktree set-ups).
pub fn discover() -> Result<Repository> {
    if env::var_os("GIT_DIR").is_some_and(|value| !value.is_empty()) {
        return Ok(Repository::open_from_env()?);
    }
    Ok(Repository::discover(env::current_dir()?)?)
}

/// A private copy of stdout for the protocol, with stdout itself pointed at
/// stderr so that stray prints cannot corrupt the pkt-line stream.
#[cfg(unix)]
fn private_stdout() -> io::Result<File> {
    use std::os::fd::AsFd as _;
    let proto = io::stdout().as_fd().try_clone_to_owned()?;
    // SAFETY: dup2 takes two numbers and touches no memory of ours; what
    // stdout was lives on in `proto`.
    unsafe {
        libc::dup2(2, 1);
    }
    Ok(File::from(proto))
}

/// Windows: duplicate the standard output handle, then make stderr's handle
/// the process's standard output (std's stdout looks it up on every write),
/// and point the C runtime's fd 1 at stderr too for the C libraries.
#[cfg(windows)]
fn private_stdout() -> io::Result<File> {
    use std::os::windows::io::{AsHandle as _, AsRawHandle as _, RawHandle};
    /// `STD_OUTPUT_HANDLE`, which Windows defines as the DWORD of -11.
    const STD_OUTPUT_HANDLE: u32 = (-11_i32).cast_unsigned();
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetStdHandle(which: u32, handle: RawHandle) -> i32;
    }
    let proto = io::stdout().as_handle().try_clone_to_owned()?;
    let err = io::stderr().as_handle().as_raw_handle();
    // SAFETY: `err` is this process's own stderr, which stays open; what
    // stdout was lives on in `proto`.
    if unsafe { SetStdHandle(STD_OUTPUT_HANDLE, err) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: dup2 takes two numbers and touches no memory of ours.
    unsafe {
        libc::dup2(2, 1);
    }
    Ok(File::from(proto))
}

/// `git zippy filter-process`; returns the exit code.
pub fn main() -> i32 {
    log::use_command("smudge");
    let run = || -> Result<()> {
        // The protocol gets a private copy of stdout; stdout becomes stderr.
        let writer = PktWriter { output: BufWriter::with_capacity(1 << 16, private_stdout()?) };
        let reader = PktReader { input: BufReader::with_capacity(1 << 16, io::stdin().lock()) };
        let repo = discover()?;
        let wd = repo.workdir().map_or_else(|| env::current_dir().unwrap_or_default(), Path::to_path_buf);
        setup::ensure_repo(&wd);
        let results = Arc::new(Results {
            git_dir: sweep_spills(repo.path()),
            budget: env_int("ZIPPY_DELAY_MEMORY", MEMORY_BUDGET),
            state: Mutex::default(),
        });
        let mut filter = Filter {
            input: reader,
            output: writer,
            repo,
            jobs: to_usize(env_int("ZIPPY_JOBS", default_jobs()).max(1)),
            pool: None,
            delayed: HashSet::new(),
            ready: HashMap::new(),
            pointers: HashMap::new(),
            pending_bytes: 0,
            failures: Vec::new(),
            can_delay: false,
            delay_min: env_int("ZIPPY_DELAY_MIN", DELAY_MIN_BYTES),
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

#[cfg(test)]
mod tests;
