//! One session: what a user does with a repository, in this order, each step
//! timed. Every session starts with new folders, so that no program finds what
//! an earlier one left.

use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::Instant;

use crate::framework::documents::Document;
use crate::framework::env::{EXE, put_program, remove_all};
use crate::framework::git::Cmd;
use crate::framework::scenario::file_url;
use crate::framework::{Repo, TestDir};

use super::compare::{Measured, STEPS};
use super::documents::{self, File};

/// What every session of a run stores.
pub struct Material {
    pub ordinary: Vec<File>,
    pub unknown: Vec<File>,
    pub edited: Vec<(String, Document)>,
}

impl Material {
    pub fn new(ordinary: Vec<File>) -> Self {
        Material { ordinary, unknown: documents::unknown(), edited: documents::edited(10) }
    }
}

/// A program with a home folder of its own, installed there.
pub struct Installed {
    dir: TestDir,
    home: Repo,
}

impl Installed {
    pub fn new(program: &Path) -> Self {
        let dir = TestDir::new();
        let home = Repo::new(dir.join("home"));
        let bin = home.path.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        put_program(program, &bin.join(EXE));
        let mut path = bin.into_os_string();
        path.push(if cfg!(windows) { ";" } else { ":" });
        path.push(std::env::var_os("PATH").unwrap_or_default());
        home.set_env("PATH", path);
        home.set_env("HOME", &home.path);
        home.set_env("USERPROFILE", &home.path);
        home.set_env("XDG_CONFIG_HOME", home.path.join(".config"));
        for (key, value) in [
            ("init.defaultBranch", "main"),
            ("core.autocrlf", "false"),
            ("core.longpaths", "true"),
            // it would start in the background, during a later step
            ("gc.auto", "0"),
            ("maintenance.auto", "false"),
        ] {
            home.run(&["config", "--global", key, value]);
        }
        home.run(&["zippy", "install"]);
        Installed { dir, home }
    }

    /// Runs one session. Also returns git's id of the tree it committed: the
    /// same for two programs that write the same pointers.
    pub fn session(&self, material: &Material) -> ([Measured; STEPS.len()], String) {
        let folder = self.dir.join("session");
        let result = self.session_in(&folder, material);
        remove_all(&folder);
        result
    }

    fn session_in(&self, folder: &Path, material: &Material) -> ([Measured; STEPS.len()], String) {
        std::fs::create_dir(folder).unwrap();
        let messages = folder.join("messages.txt");
        let measure = |command| measure(command, &messages);
        let origin = self.home.beside(folder.join("origin.git"));
        self.home.beside(folder).run(&["init", "-q", "--bare", "origin.git"]);
        let url = file_url(&origin.path);
        self.home.beside(folder).run(&["clone", "-q", &url, "work"]);
        let work = self.home.beside(folder.join("work"));
        work.run(&["zippy", "track", "*.docx", "*.odt", "*.epub"]);
        work.run(&["add", "-A"]);
        work.commit("track documents");
        work.run(&["branch", "empty"]);

        write(&work.path, &material.ordinary);
        let add = measure(work.cmd(&["add", "documents"]));

        write(&work.path, &material.unknown);
        // the last one without a search: the slowest way, preflate
        let (last, others) = material.unknown.split_last().expect("not empty");
        let others: Vec<&str> = others.iter().map(|(name, _)| name.as_str()).collect();
        let searched = measure(work.cmd(&["add", "--"]).args(&others));
        let unknown = searched.and(measure(work.cmd(&["add", "--", &last.0]).env("ZIPPY_DEDUCE", "0")));

        let mut edited = Vec::new();
        for (name, document) in &material.edited {
            write(&work.path, &[(name.clone(), document.bytes())]);
            work.run(&["add", "--", name]);
            edited.push((name.clone(), document.add_paragraph(1).bytes()));
        }
        work.commit("add documents");
        write(&work.path, &edited);
        let edit = edited
            .iter()
            .map(|(name, _)| measure(work.cmd(&["add", "--", name])))
            .reduce(Measured::and)
            .expect("not empty");
        work.commit("edit documents");

        work.run(&["checkout", "-q", "empty"]);
        assert!(!work.path.join(&material.ordinary[0].0).exists(), "the branch without documents has some");
        let checkout = measure(work.cmd(&["checkout", "-q", "main"]));
        // right after the checkout: on Windows, new files are slow to open the first time
        let verify = measure(work.cmd(&["zippy", "verify"]));
        work.touch_documents();
        let status = measure(work.cmd(&["status", "--porcelain"]));
        let push = measure(work.cmd(&["push", "-q", "origin", "main"]));
        let clone = measure(self.home.beside(folder).cmd(&["clone", "-q", &url, "clone"]));

        // last, because reading the files would make a later step faster
        assert_eq!(work.git(&["status", "--porcelain"]), "", "documents changed by themselves");
        for (name, data) in material.ordinary.iter().chain(&material.unknown).chain(&edited) {
            for copy in ["work", "clone"] {
                assert!(std::fs::read(folder.join(copy).join(name)).unwrap() == *data, "{name} differs in {copy}");
            }
        }
        ([add, unknown, edit, checkout, verify, status, push, clone], work.git(&["rev-parse", "HEAD^{tree}"]))
    }
}

fn write(folder: &Path, files: &[File]) {
    for (name, data) in files {
        let path: PathBuf = folder.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, data).unwrap();
    }
}

impl Measured {
    /// Two commands, one after the other.
    fn and(self, next: Measured) -> Measured {
        let memory = self.memory.zip(next.memory).map(|(a, b)| a.max(b));
        Measured { seconds: self.seconds + next.seconds, memory }
    }
}

/// Runs a command that has to succeed. Its messages go to a file: reading them
/// here would be part of the time.
fn measure(command: Cmd, messages: &Path) -> Measured {
    let mut command = command.into_command();
    let file = std::fs::File::create(messages).unwrap();
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(file);
    let start = Instant::now();
    let mut child = command.spawn().unwrap();
    let (ok, memory) = wait(&mut child);
    let seconds = start.elapsed().as_secs_f64();
    assert!(ok, "failed: {command:?}\n{}", std::fs::read_to_string(messages).unwrap_or_default());
    Measured { seconds, memory }
}

/// Waits; returns whether it succeeded, and the memory of its largest process:
/// git counts the filters it waited for.
#[cfg(target_os = "linux")]
#[expect(clippy::cast_precision_loss, reason = "Kilobytes, shown as megabytes")]
fn wait(child: &mut Child) -> (bool, Option<f64>) {
    let mut status = 0;
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    let pid = child.id() as libc::pid_t;
    let ended = unsafe { libc::wait4(pid, &raw mut status, 0, usage.as_mut_ptr()) };
    assert_eq!(ended, pid, "wait4: {}", std::io::Error::last_os_error());
    let kb = unsafe { usage.assume_init() }.ru_maxrss;
    (libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0, Some(kb as f64 / 1024.0))
}

#[cfg(not(target_os = "linux"))]
fn wait(child: &mut Child) -> (bool, Option<f64>) {
    (child.wait().unwrap().success(), None)
}
