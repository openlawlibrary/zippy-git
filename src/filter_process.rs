//! The long-running filter (gitattributes(5) "Long
//! Running Filter Process", version 2: clean, smudge, delay). Delayed
//! documents are rebuilt by worker threads, each with its own repository.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use git2::Repository;

use crate::util::{Error, Result, env_int};
use crate::{clean, log, setup, smudge};

const MAX_PKT_DATA: usize = 65516;
const MEMORY_BUDGET: i64 = 256 << 20;
/// Rebuilding even small documents in parallel is faster from ten on, and no
/// slower for one (measured with 1, 10, 100 and 20,000 documents).
const DELAY_MIN_BYTES: i64 = 0;
/// More threads made a checkout of 20,000 documents slower on 12 CPUs:
/// they wait for libgit2's lock on the pack files.
const MAX_DEFAULT_JOBS: usize = 8;

fn default_jobs() -> i64 {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(MAX_DEFAULT_JOBS)) as i64
}

enum Pkt {
    Data(Vec<u8>),
    Flush,
    Eof,
}

struct PktReader<R: Read> {
    r: R,
}

impl<R: Read> PktReader<R> {
    fn packet(&mut self) -> Result<Pkt> {
        let mut head = [0u8; 4];
        let mut got = 0;
        while got < 4 {
            let n = self.r.read(&mut head[got..])?;
            if n == 0 {
                break;
            }
            got += n;
        }
        if got == 0 {
            return Ok(Pkt::Eof);
        }
        if got < 4 {
            return Err(Error("truncated pkt-line header".into()));
        }
        let n = usize::from_str_radix(std::str::from_utf8(&head).map_err(|_| Error("bad pkt-line header".into()))?, 16)
            .map_err(|_| Error("bad pkt-line header".into()))?;
        if n == 0 {
            return Ok(Pkt::Flush);
        }
        if n < 4 {
            return Err(Error(format!("bad pkt-line length {n}")));
        }
        let mut data = vec![0u8; n - 4];
        self.r.read_exact(&mut data).map_err(|_| Error("truncated pkt-line".into()))?;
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
                Pkt::Data(d) => {
                    // exactly the line's own LF: a name may end in one
                    let d = d.strip_suffix(b"\n").unwrap_or(&d);
                    out.push(String::from_utf8_lossy(d).into_owned())
                }
            }
        }
    }

    fn content(&mut self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        loop {
            match self.packet()? {
                Pkt::Eof => return Err(Error("unexpected end of input".into())),
                Pkt::Flush => return Ok(out),
                Pkt::Data(d) => out.extend_from_slice(&d),
            }
        }
    }
}

struct PktWriter<W: Write> {
    w: W,
}

impl<W: Write> PktWriter<W> {
    fn text(&mut self, lines: &[String]) -> Result<()> {
        for l in lines {
            let data = format!("{l}\n");
            write!(self.w, "{:04x}", data.len() + 4)?;
            self.w.write_all(data.as_bytes())?;
        }
        Ok(())
    }
    fn flush_pkt(&mut self) -> Result<()> {
        self.w.write_all(b"0000")?;
        Ok(())
    }
    fn content(&mut self, data: &[u8]) -> Result<()> {
        for chunk in data.chunks(MAX_PKT_DATA) {
            write!(self.w, "{:04x}", chunk.len() + 4)?;
            self.w.write_all(chunk)?;
        }
        self.flush_pkt()
    }
    fn done(&mut self) -> Result<()> {
        self.w.flush()?;
        Ok(())
    }
}

fn keys(lines: &[String]) -> HashMap<String, String> {
    lines.iter().filter_map(|l| l.split_once('=').map(|(k, v)| (k.to_string(), v.to_string()))).collect()
}

/// Finished rebuilds waiting for git: in memory within the budget,
/// otherwise in files of a temporary folder in the git dir.
struct Results {
    git_dir: PathBuf,
    budget: i64,
    state: Mutex<(i64, Option<PathBuf>, usize)>,
}

/// Pointer text of delayed documents may take this much even when the
/// result budget is set lower (ZIPPY_DELAY_MEMORY=0 spills every result).
const PENDING_MIN: i64 = 64 << 20;

enum Kept {
    Mem(Vec<u8>),
    Spilled(PathBuf),
}

impl Results {
    fn keep(&self, mut data: Vec<u8>) -> Result<Kept> {
        // The writer grows its buffer by doubling: without this a kept
        // document can hold 2-4x its length, past the budget.
        data.shrink_to_fit();
        let name = {
            let mut s = self.state.lock().unwrap();
            if s.0 + data.len() as i64 <= self.budget {
                s.0 += data.len() as i64;
                return Ok(Kept::Mem(data));
            }
            if s.1.is_none() {
                let dir = self.git_dir.join(format!("zippy-delayed-{}", std::process::id()));
                std::fs::create_dir_all(&dir)?;
                s.1 = Some(dir);
            }
            s.2 += 1;
            s.1.as_ref().unwrap().join(s.2.to_string())
        };
        std::fs::write(&name, &data)?;
        Ok(Kept::Spilled(name))
    }
    fn take(&self, k: Kept) -> Result<Vec<u8>> {
        match k {
            Kept::Mem(d) => {
                self.state.lock().unwrap().0 -= d.len() as i64;
                Ok(d)
            }
            Kept::Spilled(p) => {
                let d = std::fs::read(&p)?;
                let _ = std::fs::remove_file(&p);
                Ok(d)
            }
        }
    }
    fn close(&self) {
        if let Some(d) = &self.state.lock().unwrap().1 {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

type Done = (String, std::result::Result<Kept, String>);

struct Pool {
    jobs: Sender<(String, Vec<u8>)>,
    done: Receiver<Done>,
}

impl Pool {
    fn new(n: usize, results: Arc<Results>, repo_path: PathBuf) -> Pool {
        let (jtx, jrx) = channel::<(String, Vec<u8>)>();
        let (dtx, drx) = channel::<Done>();
        let jrx = Arc::new(Mutex::new(jrx));
        for _ in 0..n {
            let jrx = Arc::clone(&jrx);
            let dtx = dtx.clone();
            let results = Arc::clone(&results);
            let repo_path = repo_path.clone();
            std::thread::Builder::new()
                .name("zippy-smudge".into())
                .spawn(move || {
                    crate::util::set_serial();
                    let repo = Repository::open(&repo_path);
                    loop {
                        let job = jrx.lock().unwrap().recv();
                        let Ok((path, data)) = job else { break };
                        let r = match &repo {
                            Ok(repo) => crate::util::guard(|| smudge::smudge_bytes(Some(repo), &path, &data))
                                .and_then(|d| results.keep(d))
                                .map_err(|e| e.0),
                            Err(e) => Err(e.message().to_string()),
                        };
                        if dtx.send((path, r)).is_err() {
                            break;
                        }
                    }
                })
                .expect("cannot start a smudge thread");
        }
        Pool { jobs: jtx, done: drx }
    }
}

fn parts_size(repo: &Repository, odb: &git2::Odb, tree: &git2::Tree, limit: u64) -> Result<u64> {
    let mut left = crate::util::MAX_PARTS;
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
    if depth > crate::util::MAX_NAME_DEPTH + 4 {
        return Ok(0);
    }
    let mut total = 0u64;
    for e in tree.iter() {
        if *left == 0 {
            break;
        }
        if let Some(size) = known.get(&e.id()) {
            total = total.saturating_add(*size);
        } else if e.filemode() == 0o040000 {
            *left -= 1;
            let before = *left;
            let want = limit.saturating_sub(total);
            let size = parts_size_at(repo, odb, &repo.find_tree(e.id())?, want, depth + 1, left, known)?;
            // whole only when neither limit cut the walk short
            if size < want && (*left > 0 || before == 0) && depth + 1 <= crate::util::MAX_NAME_DEPTH + 4 {
                known.insert(e.id(), size);
            }
            total = total.saturating_add(size);
        } else {
            *left -= 1;
            let size = odb.read_header(e.id())?.0 as u64;
            known.insert(e.id(), size);
            total = total.saturating_add(size);
        }
        if total >= limit {
            break;
        }
    }
    Ok(total)
}

struct Filter<R: Read, W: Write> {
    r: PktReader<R>,
    w: PktWriter<W>,
    repo: Repository,
    jobs: usize,
    pool: Option<Pool>,
    delayed: HashMap<String, ()>,
    finished: HashMap<String, std::result::Result<Kept, String>>,
    ready: HashMap<String, std::result::Result<Kept, String>>,
    pointers: HashMap<String, Vec<u8>>,
    /// bytes of pointer text held for delayed documents
    pending_bytes: i64,
    failures: Vec<(String, String)>,
    can_delay: bool,
    delay_min: i64,
    results: Arc<Results>,
}

impl<R: Read, W: Write> Filter<R, W> {
    fn handshake(&mut self) -> Result<()> {
        let hello = self.r.text_list()?.unwrap_or_default();
        if !hello.iter().any(|l| l == "git-filter-client") || !hello.iter().any(|l| l == "version=2") {
            return Err(Error(format!("unexpected handshake {hello:?}")));
        }
        self.w.text(&["git-filter-server".into(), "version=2".into()])?;
        self.w.flush_pkt()?;
        self.w.done()?;
        let offered = self.r.text_list()?.unwrap_or_default();
        let mut mine = vec!["capability=clean".to_string(), "capability=smudge".to_string()];
        if self.jobs > 1 {
            mine.push("capability=delay".into());
        }
        let caps: Vec<String> = mine.into_iter().filter(|c| offered.contains(c)).collect();
        self.can_delay = caps.iter().any(|c| c == "capability=delay");
        self.w.text(&caps)?;
        self.w.flush_pkt()?;
        self.w.done()
    }

    fn status(&mut self, s: &str) -> Result<()> {
        self.w.text(&[format!("status={s}")])?;
        self.w.flush_pkt()?;
        self.w.done()
    }

    fn success(&mut self, data: &[u8]) -> Result<()> {
        self.w.text(&["status=success".into()])?;
        self.w.flush_pkt()?;
        self.w.content(data)?;
        self.w.flush_pkt()?;
        self.w.done()
    }

    fn run(&mut self) -> Result<()> {
        self.handshake()?;
        loop {
            let Some(lines) = self.r.text_list()? else { return Ok(()) };
            let k = keys(&lines);
            let command = k.get("command").cloned().unwrap_or_default();
            if command == "list_available_blobs" {
                self.list_available()?;
                continue;
            }
            let path = k.get("pathname").cloned().unwrap_or_else(|| "<unknown>".into());
            let data = self.r.content()?;
            match command.as_str() {
                "clean" => {
                    log::use_command("clean");
                    self.clean(&path, &data)?;
                }
                "smudge" => {
                    log::use_command("smudge");
                    self.smudge(&path, data, k.get("can-delay").map(|v| v == "1").unwrap_or(false))?;
                }
                _ => {
                    crate::error!("unknown command {}", crate::pointer::py_repr(&command));
                    self.status("error")?;
                }
            }
        }
    }

    fn clean(&mut self, path: &str, data: &[u8]) -> Result<()> {
        if let Ok(mut idx) = self.repo.index() {
            let _ = idx.read(false);
        }
        let cleaned =
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| clean::clean_bytes(&self.repo, path, data)))
            {
                Ok(r) => r,
                Err(_) => Err(clean::CleanError::Failed(Error("internal error while cleaning (see above)".into()))),
            };
        match cleaned {
            Ok(out) => self.success(&out),
            Err(e) => {
                let msg = match e {
                    clean::CleanError::Refused(m) => m,
                    clean::CleanError::Failed(e) => e.0,
                };
                crate::error!("{path}: {msg}");
                eprintln!("[zippy] failed to clean {}: {msg}", crate::util::q(path));
                self.status("error")
            }
        }
    }

    fn smudge(&mut self, path: &str, data: Vec<u8>, can_delay: bool) -> Result<()> {
        if let Some(r) = self.ready.remove(path) {
            let pointer = self.pointers.remove(path).unwrap_or_default();
            self.pending_bytes -= 2 * pointer.len() as i64;
            let out = r.and_then(|k| self.results.take(k).map_err(|e| e.0));
            return match out {
                Ok(d) => self.success(&d),
                Err(e) => self.smudge_failed(path, &pointer, e),
            };
        }
        // git is given back the name it sent: one that is not UTF-8 cannot be
        // (it is kept in its lossy form), so such a document is not delayed
        // The pointer text of a delayed document is held (twice while it is
        // queued) until git collects it, and git collects after sending
        // every request: past the budget documents are rebuilt at once.
        let room = self.pending_bytes + 2 * data.len() as i64 <= self.results.budget.max(PENDING_MIN);
        if can_delay && self.can_delay && room && !path.contains('\u{FFFD}') && self.worth_delaying(&data) {
            if self.pool.is_none() {
                self.pool = Some(Pool::new(self.jobs, Arc::clone(&self.results), self.repo.path().to_path_buf()));
            }
            self.pool
                .as_ref()
                .unwrap()
                .jobs
                .send((path.to_string(), data.clone()))
                .map_err(|_| Error("smudge threads are gone".into()))?;
            self.delayed.insert(path.to_string(), ());
            self.pending_bytes += 2 * data.len() as i64;
            self.pointers.insert(path.to_string(), data);
            return self.status("delayed");
        }
        match crate::util::guard(|| smudge::smudge_bytes(Some(&self.repo), path, &data)) {
            Ok(out) => self.success(&out),
            Err(e) => self.smudge_failed(path, &data, e.0),
        }
    }

    fn smudge_failed(&mut self, path: &str, pointer: &[u8], e: String) -> Result<()> {
        crate::error!("{path}: {e}");
        self.failures.push((path.to_string(), e));
        self.success(pointer)
    }

    fn worth_delaying(&self, data: &[u8]) -> bool {
        let Some(t) = crate::pointer::tree_of_pointer(data) else { return false };
        let Ok(oid) = git2::Oid::from_str(&t) else { return false };
        let Ok(tree) = self.repo.find_tree(oid) else { return false };
        let Ok(odb) = self.repo.odb() else { return false };
        let limit = self.delay_min.max(0) as u64;
        parts_size(&self.repo, &odb, &tree, limit).map(|s| s >= limit).unwrap_or(false)
    }

    fn list_available(&mut self) -> Result<()> {
        let mut done: Vec<String> = Vec::new();
        // Results that came in while git was sending more requests.
        for (p, r) in self.finished.drain() {
            self.delayed.remove(&p);
            self.ready.insert(p.clone(), r);
            done.push(p);
        }
        if done.is_empty() && !self.delayed.is_empty() {
            let pool = self.pool.as_ref().unwrap();
            let first = pool.done.recv().map_err(|_| Error("smudge threads are gone".into()))?;
            let mut got = vec![first];
            while let Ok(more) = pool.done.try_recv() {
                got.push(more);
            }
            for (p, r) in got {
                self.delayed.remove(&p);
                self.ready.insert(p.clone(), r);
                done.push(p);
            }
        } else if let Some(pool) = &self.pool {
            while let Ok((p, r)) = pool.done.try_recv() {
                self.delayed.remove(&p);
                self.ready.insert(p.clone(), r);
                done.push(p);
            }
        }
        let lines: Vec<String> = done.iter().map(|p| format!("pathname={p}")).collect();
        self.w.text(&lines)?;
        self.w.flush_pkt()?;
        self.status("success")
    }

    fn finish(&mut self) {
        self.pool = None;
        self.results.close();
        clean::record_new_trees(&self.repo);
        let _ = crate::container::fold_tracking(&self.repo);
        if !self.failures.is_empty() {
            eprint!("{}", smudge::failure_report(&self.failures));
        }
    }
}

/// The repository git is working on. git runs filters and hooks with
/// GIT_DIR set when the repository is not simply above the current folder
/// (`git --git-dir=X --work-tree=Y`, `git -C`, some worktree set-ups).
/// Spill folders a killed filter left behind (whole documents inside):
/// those untouched for a day are removed. Returns `git_dir`.
fn sweep_spills(git_dir: &std::path::Path) -> PathBuf {
    if let Ok(list) = std::fs::read_dir(git_dir) {
        for e in list.flatten() {
            let old = e
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age.as_secs() > 24 * 3600);
            if old
                && e.file_name().to_string_lossy().starts_with("zippy-delayed-")
                && e.file_type().is_ok_and(|t| t.is_dir())
            {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
    git_dir.to_path_buf()
}

pub fn discover() -> Result<Repository> {
    if std::env::var_os("GIT_DIR").is_some_and(|v| !v.is_empty()) {
        return Ok(Repository::open_from_env()?);
    }
    Ok(Repository::discover(std::env::current_dir()?)?)
}

/// A private copy of stdout for the protocol, with stdout itself pointed at
/// stderr so that stray prints cannot corrupt the pkt-line stream.
#[cfg(unix)]
fn private_stdout() -> Option<File> {
    let proto_fd = unsafe { libc::dup(1) };
    if proto_fd < 0 {
        return None;
    }
    unsafe { libc::dup2(2, 1) };
    Some(unsafe { std::os::fd::FromRawFd::from_raw_fd(proto_fd) })
}

/// Windows: duplicate the standard output handle, then make stderr's handle
/// the process's standard output (std's stdout looks it up on every write),
/// and point the C runtime's fd 1 at stderr too for the C libraries.
#[cfg(windows)]
fn private_stdout() -> Option<File> {
    use std::os::windows::io::{AsHandle, AsRawHandle, RawHandle};
    const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetStdHandle(which: u32, handle: RawHandle) -> i32;
    }
    let proto = std::io::stdout().as_handle().try_clone_to_owned().ok()?;
    let err = std::io::stderr().as_handle().as_raw_handle();
    if unsafe { SetStdHandle(STD_OUTPUT_HANDLE, err) } == 0 {
        return None;
    }
    unsafe { libc::dup2(2, 1) };
    Some(File::from(proto))
}

pub fn main() -> i32 {
    log::use_command("smudge");
    // The protocol gets a private copy of stdout; stdout becomes stderr.
    let Some(proto) = private_stdout() else {
        eprintln!("[zippy] filter process failed: cannot duplicate stdout");
        return 1;
    };
    let reader = PktReader { r: BufReader::with_capacity(1 << 16, std::io::stdin().lock()) };
    let writer = PktWriter { w: BufWriter::with_capacity(1 << 16, proto) };
    let run = || -> Result<()> {
        let repo = discover()?;
        let wd = repo.workdir().map(Path::to_path_buf).unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        setup::ensure_repo(&wd);
        let results = Arc::new(Results {
            git_dir: sweep_spills(repo.path()),
            budget: env_int("ZIPPY_DELAY_MEMORY", MEMORY_BUDGET),
            state: Mutex::new((0, None, 0)),
        });
        let mut f = Filter {
            r: reader,
            w: writer,
            repo,
            jobs: env_int("ZIPPY_JOBS", default_jobs()).max(1) as usize,
            pool: None,
            delayed: HashMap::new(),
            finished: HashMap::new(),
            ready: HashMap::new(),
            pointers: HashMap::new(),
            pending_bytes: 0,
            failures: Vec::new(),
            can_delay: false,
            delay_min: env_int("ZIPPY_DELAY_MIN", DELAY_MIN_BYTES),
            results,
        };
        let r = f.run();
        f.finish();
        r
    };
    match run() {
        Ok(()) => 0,
        Err(e) => {
            crate::error!("filter process failed: {e}");
            eprintln!("[zippy] filter process failed: {e}");
            1
        }
    }
}
