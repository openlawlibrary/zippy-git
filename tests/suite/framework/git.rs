//! A git repository, driven only through the command line.
//!
//! The one thing read directly is the pointer (`git cat-file blob REV:PATH`):
//! its format is documented (docs/reference/pointer-format.md).

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use sha2::{Digest, Sha256};

use super::env::{ENV, EXE, setting};

pub const POINTER_PREFIX: &[u8] = b"ZIPPY-POINTER";

pub fn sha256(data: impl AsRef<[u8]>) -> String {
    Sha256::digest(data.as_ref()).iter().map(|b| format!("{b:02x}")).collect()
}

/// What a command printed, and how it ended.
pub struct Output {
    pub command: String,
    pub code: i32,
    pub out: Vec<u8>,
    pub err: Vec<u8>,
}

fn as_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n")
}

impl Output {
    pub fn ok(&self) -> bool {
        self.code == 0
    }

    pub fn stdout(&self) -> String {
        as_text(&self.out)
    }

    pub fn stderr(&self) -> String {
        as_text(&self.err)
    }

    #[track_caller]
    pub fn check(self) -> Self {
        assert!(self.ok(), "failed: {self}");
        self
    }
}

impl std::fmt::Display for Output {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let (out, err) = (self.stdout(), self.stderr());
        write!(f, "{} -> exit {}\n--- stdout\n{}\n--- stderr\n{}", self.command, self.code, out.trim(), err.trim())
    }
}

/// A command about to run. `run` accepts any result; see `Output::check`.
pub struct Cmd {
    command: Command,
    input: Option<Vec<u8>>,
}

impl Cmd {
    /// Any program, in the tests' environment.
    pub fn new(program: impl AsRef<OsStr>, dir: &Path) -> Self {
        Self::in_env(program, dir, &ENV.vars)
    }

    fn in_env(program: impl AsRef<OsStr>, dir: &Path, vars: &[(OsString, OsString)]) -> Self {
        let mut command = Command::new(program);
        command.current_dir(dir);
        for (name, _) in std::env::vars_os() {
            if name.to_str().is_some_and(|n| n.starts_with("GIT_") || n.starts_with("ZIPPY_")) {
                command.env_remove(name);
            }
        }
        command.envs(vars.iter().map(|(k, v)| (k, v)));
        Cmd { command, input: None }
    }

    pub fn args(mut self, args: &[&str]) -> Self {
        self.command.args(args);
        self
    }

    pub fn arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.command.arg(arg);
        self
    }

    pub fn env(mut self, name: &str, value: impl AsRef<OsStr>) -> Self {
        self.command.env(name, value);
        self
    }

    pub fn envs(mut self, vars: &[(&str, &str)]) -> Self {
        self.command.envs(vars.iter().copied());
        self
    }

    pub fn input(mut self, data: impl AsRef<[u8]>) -> Self {
        self.input = Some(data.as_ref().to_vec());
        self
    }

    /// The command itself, for who talks to the running process or measures it.
    pub fn into_command(self) -> Command {
        self.command
    }

    /// Runs it to the end. stdin is closed unless given: a filter or hook that
    /// reads it must not wait. One that hangs anyway fails the test after
    /// `ZIPPY_TEST_TIMEOUT` seconds (600).
    #[track_caller]
    pub fn run(mut self) -> Output {
        let name = |s: &OsStr| s.to_string_lossy().into_owned();
        let command = std::iter::once(self.command.get_program())
            .chain(self.command.get_args())
            .map(name)
            .collect::<Vec<_>>()
            .join(" ");
        self.command.stdin(if self.input.is_some() { Stdio::piped() } else { Stdio::null() });
        self.command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = self.command.spawn().unwrap_or_else(|e| panic!("{command}: {e}"));
        if let Some(data) = self.input {
            let mut to = child.stdin.take().unwrap();
            // it may end without reading everything
            std::thread::spawn(move || drop(to.write_all(&data)));
        }
        let out = read_all(child.stdout.take().unwrap());
        let err = read_all(child.stderr.take().unwrap());
        let limit = Duration::from_secs(setting("ZIPPY_TEST_TIMEOUT", 600));
        let (Ok(out), Ok(err)) = (out.recv_timeout(limit), err.recv_timeout(limit)) else {
            let _ = child.kill();
            panic!("{command}: no end after {} s", limit.as_secs());
        };
        let status = child.wait().unwrap();
        Output { command, code: status.code().unwrap_or(-1), out, err }
    }
}

fn read_all(mut from: impl Read + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let mut data = Vec::new();
        let _ = from.read_to_end(&mut data);
        let _ = send.send(data);
    });
    receive
}

#[derive(Clone)]
pub struct Repo {
    pub path: PathBuf,
    pub name: String,
    vars: Option<Vec<(OsString, OsString)>>,
    /// More variables for every command here; a scenario's repositories share
    /// them.
    pub(super) extra: Extra,
}

pub(super) type Extra = Arc<Mutex<Vec<(String, OsString)>>>;

impl Repo {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        Repo { path, name, vars: None, extra: Extra::default() }
    }

    /// Another folder, with the same variables for its commands.
    pub fn beside(&self, path: impl Into<PathBuf>) -> Self {
        Repo { vars: self.vars.clone(), extra: self.extra.clone(), ..Repo::new(path) }
    }

    /// Before ENV is ready.
    pub(super) fn in_env(path: &Path, vars: Vec<(OsString, OsString)>) -> Self {
        Repo { vars: Some(vars), ..Repo::new(path) }
    }

    /// `git init` in a new folder.
    pub fn init(path: impl Into<PathBuf>) -> Self {
        let repo = Repo::new(path);
        std::fs::create_dir_all(&repo.path).unwrap();
        repo.run(&["init", "-q"]);
        repo
    }

    // --- running git ---

    /// `git ARGS`, to add an environment or input to.
    pub fn cmd(&self, args: &[&str]) -> Cmd {
        self.program("git").args(args)
    }

    /// The program itself, not through git.
    pub fn zippy(&self, args: &[&str]) -> Cmd {
        self.program(ENV.bin.join(EXE)).args(args)
    }

    pub fn program(&self, program: impl AsRef<OsStr>) -> Cmd {
        let mut cmd = match &self.vars {
            Some(vars) => Cmd::in_env(program, &self.path, vars),
            None => Cmd::new(program, &self.path),
        };
        cmd.command.envs(self.extra.lock().unwrap().iter().map(|(k, v)| (k, v)));
        cmd
    }

    /// From now on for every command here, and in every repository of the
    /// scenario.
    pub fn set_env(&self, name: &str, value: impl Into<OsString>) {
        self.extra.lock().unwrap().push((name.into(), value.into()));
    }

    /// Run git; it has to succeed.
    #[track_caller]
    pub fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).run().check()
    }

    /// Run git, whatever the result.
    #[track_caller]
    pub fn try_run(&self, args: &[&str]) -> Output {
        self.cmd(args).run()
    }

    /// Run git and return what it printed, trimmed.
    #[track_caller]
    pub fn git(&self, args: &[&str]) -> String {
        self.run(args).stdout().trim().to_string()
    }

    pub fn succeeds(&self, args: &[&str]) -> bool {
        self.try_run(args).ok()
    }

    // --- refs and objects ---

    pub fn rev_parse(&self, rev: &str) -> Option<String> {
        let out = self.try_run(&["rev-parse", "-q", "--verify", &format!("{rev}^{{object}}")]);
        out.ok().then(|| out.stdout().trim().to_string())
    }

    #[track_caller]
    pub fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }

    #[track_caller]
    pub fn current_branch(&self) -> String {
        self.git(&["symbolic-ref", "--short", "HEAD"])
    }

    pub fn branches(&self) -> Vec<String> {
        self.refs("refs/heads/")
    }

    /// Short names of the refs under a prefix.
    pub fn refs(&self, prefix: &str) -> Vec<String> {
        words(&self.git(&["for-each-ref", "--format=%(refname:short)", prefix]))
    }

    pub fn has_object(&self, oid: &str) -> bool {
        self.succeeds(&["cat-file", "-e", oid])
    }

    /// Every commit reachable from revs, oldest first.
    pub fn commits(&self, revs: &[&str]) -> Vec<String> {
        if revs.is_empty() {
            return Vec::new();
        }
        words(&self.git(&[&["rev-list", "--reverse", "--topo-order"], revs].concat()))
    }

    // --- documents and pointers ---

    /// Paths whose blob at rev is a pointer.
    #[track_caller]
    pub fn documents(&self, rev: &str) -> Vec<String> {
        let out = self.try_run(&["grep", "-l", "-z", "--full-name", "-e", "^ZIPPY-POINTER", rev, "--"]);
        assert!(out.code == 0 || out.code == 1, "{out}");
        let mut found: Vec<String> = String::from_utf8(out.out)
            .unwrap()
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(|p| p[rev.len() + 1..].to_string())
            .collect();
        found.sort();
        found
    }

    /// The blob as git stores it.
    #[track_caller]
    pub fn pointer_text(&self, rev: &str, path: &str) -> Vec<u8> {
        self.run(&["cat-file", "blob", &format!("{rev}:{path}")]).out
    }

    /// The first value of each line keyword: TREE, HASH, PROFILE, ...
    #[track_caller]
    pub fn pointer(&self, rev: &str, path: &str) -> BTreeMap<String, String> {
        let text = self.pointer_text(rev, path);
        assert!(is_pointer(&text), "{rev}:{path} is not a pointer: {:?}", head(&text));
        fields(&text)
    }

    #[track_caller]
    pub fn index_blob(&self, path: &str) -> Vec<u8> {
        self.pointer_text("", path)
    }

    /// The document as checkout writes it (the smudge filter runs), without
    /// touching the working tree.
    #[track_caller]
    pub fn checkout_bytes(&self, rev: &str, path: &str) -> Vec<u8> {
        self.run(&["cat-file", "--filters", &format!("{rev}:{path}")]).out
    }

    // --- working tree ---

    #[track_caller]
    pub fn write(&self, path: &str, data: impl AsRef<[u8]>) {
        let target = self.path.join(path);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(target, data).unwrap();
    }

    #[track_caller]
    pub fn read(&self, path: &str) -> Vec<u8> {
        std::fs::read(self.path.join(path)).unwrap_or_else(|e| panic!("{}: {path}: {e}", self.name))
    }

    #[track_caller]
    pub fn read_text(&self, path: &str) -> String {
        as_text(&self.read(path))
    }

    /// The file's text, or "" when there is none.
    pub fn text_or_empty(&self, path: &str) -> String {
        as_text(&std::fs::read(self.path.join(path)).unwrap_or_default())
    }

    pub fn exists(&self, path: &str) -> bool {
        self.path.join(path).exists()
    }

    #[track_caller]
    pub fn remove(&self, path: &str) {
        std::fs::remove_file(self.path.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"));
    }

    #[track_caller]
    pub fn status(&self) -> String {
        self.git(&["status", "--porcelain=v1", "--untracked-files=all"])
    }
}

pub fn is_pointer(data: &[u8]) -> bool {
    data.starts_with(POINTER_PREFIX)
}

pub fn fields(pointer: &[u8]) -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    for line in String::from_utf8_lossy(pointer).lines().skip(1) {
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        found.entry(key.to_string()).or_insert(value.to_string());
    }
    found
}

/// The start of some data, for a message.
pub fn head(data: &[u8]) -> String {
    String::from_utf8_lossy(&data[..data.len().min(60)]).into_owned()
}

pub fn words(s: &str) -> Vec<String> {
    s.split_whitespace().map(String::from).collect()
}
