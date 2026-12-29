//! Where the tests run: a HOME of their own with git, git-lfs and zippy set up
//! in it, and a temporary folder per test. Your own git configuration and
//! repositories are never touched.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::git::Repo;

pub struct Env {
    pub root: PathBuf,
    pub home: PathBuf,
    /// The folder the git-zippy under test is in.
    pub bin: PathBuf,
    pub vars: Vec<(OsString, OsString)>,
    pub install_output: String,
    watched: Vec<Watched>,
}

pub static ENV: LazyLock<Env> = LazyLock::new(set_up);

pub const EXE: &str = if cfg!(windows) { "git-zippy.exe" } else { "git-zippy" };

/// The program under test: ZIPPY_BIN, or the one cargo just built.
fn program() -> PathBuf {
    let path =
        std::env::var_os("ZIPPY_BIN").map(PathBuf::from).unwrap_or_else(|| env!("CARGO_BIN_EXE_git-zippy").into());
    assert!(path.is_file(), "ZIPPY_BIN: no such file: {}", path.display());
    std::path::absolute(path).unwrap()
}

/// `core.autocrlf` everywhere: ZIPPY_TEST_AUTOCRLF, default false.
pub fn autocrlf() -> String {
    std::env::var("ZIPPY_TEST_AUTOCRLF").unwrap_or_else(|_| "false".into())
}

/// A number from the environment, for the random scenarios.
pub fn setting(name: &str, default: u64) -> u64 {
    std::env::var(name).map(|v| v.parse().unwrap_or_else(|_| panic!("{name}: not a number: {v}"))).unwrap_or(default)
}

fn set_up() -> Env {
    let temp = std::env::temp_dir();
    remove_old_runs(&temp);
    let root = temp.join(format!("zippy-tests-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let root = plain(root.canonicalize().unwrap());
    let home = root.join("home");
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    put_program(&program(), &bin.join(EXE));

    let mut path = bin.clone().into_os_string();
    path.push(if cfg!(windows) { ";" } else { ":" });
    path.push(std::env::var_os("PATH").unwrap_or_default());
    let mut vars: Vec<(OsString, OsString)> = vec![
        ("HOME".into(), home.clone().into()),
        ("USERPROFILE".into(), home.clone().into()),
        ("XDG_CONFIG_HOME".into(), home.join(".config").into()),
        ("PATH".into(), path),
    ];
    for (k, v) in [
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_AUTHOR_NAME", "Test"),
        ("GIT_AUTHOR_EMAIL", "test@example.invalid"),
        ("GIT_COMMITTER_NAME", "Test"),
        ("GIT_COMMITTER_EMAIL", "test@example.invalid"),
    ] {
        vars.push((k.into(), v.into()));
    }
    let watched = [Path::new(env!("CARGO_MANIFEST_DIR")), &std::env::current_dir().unwrap()]
        .into_iter()
        .filter_map(Watched::new)
        .collect();
    let mut env = Env { root, home: home.clone(), bin, vars, install_output: String::new(), watched };

    let git = Repo::in_env(&home, env.vars.clone());
    let crlf = autocrlf();
    for (key, value) in [
        ("init.defaultBranch", "main"),
        ("pull.rebase", "false"),
        ("advice.detachedHead", "false"),
        ("core.autocrlf", crlf.as_str()),
        ("protocol.file.allow", "always"),
        ("gc.autoDetach", "false"),
        // Git for Windows needs it for paths over 260 characters; elsewhere it means nothing
        ("core.longpaths", "true"),
        ("user.name", "Test"),
        ("user.email", "test@example.invalid"),
    ] {
        git.run(&["config", "--global", key, value]);
    }
    git.run(&["lfs", "install", "--skip-repo"]);
    env.install_output = git.run(&["zippy", "install"]).stdout();
    env
}

/// Without Windows' `\\?\` prefix, which git does not take.
pub fn plain(path: PathBuf) -> PathBuf {
    match path.to_str().and_then(|p| p.strip_prefix(r"\\?\")) {
        Some(p) => PathBuf::from(p),
        None => path,
    }
}

pub fn put_program(from: &Path, to: &Path) {
    // Windows wants privileges for a link
    #[cfg(windows)]
    std::fs::copy(from, to).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(from, to).unwrap();
}

/// A run leaves its HOME and the folders of failed tests behind, to look at.
fn remove_old_runs(temp: &Path) {
    let day = std::time::Duration::from_secs(24 * 3600);
    for entry in std::fs::read_dir(temp).into_iter().flatten().flatten() {
        let ours = entry.file_name().to_str().is_some_and(|n| n.starts_with("zippy-tests-"));
        let old = entry.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e > day));
        if ours && old {
            remove_all(&entry.path());
        }
    }
}

/// Is the program a build with `--features fault-injection`? Only such a one
/// reads ZIPPY_DEBUG_FAIL. The tests that need it are ignored without the
/// feature; this catches a ZIPPY_BIN without it.
pub fn fault_injection_build() -> bool {
    let out = Command::new(ENV.bin.join(EXE)).arg("version").output().unwrap();
    String::from_utf8_lossy(&out.stdout).contains("fault injection")
}

/// Git marks its object files read-only, and Windows does not delete those.
pub fn remove_all(path: &Path) {
    #[cfg(windows)]
    fn writable(path: &Path) {
        for e in std::fs::read_dir(path).into_iter().flatten().flatten() {
            let Ok(m) = e.metadata() else { continue };
            if m.is_dir() {
                writable(&e.path());
            } else if m.permissions().readonly() {
                let mut p = m.permissions();
                #[allow(clippy::permissions_set_readonly_false)] // Windows only
                p.set_readonly(false);
                let _ = std::fs::set_permissions(e.path(), p);
            }
        }
    }
    #[cfg(windows)]
    writable(path);
    let _ = std::fs::remove_dir_all(path);
}

/// A folder for one test, removed when the test passes.
pub struct TestDir {
    pub path: PathBuf,
}

impl TestDir {
    pub fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let path = ENV.root.join(NEXT.fetch_add(1, Ordering::Relaxed).to_string());
        std::fs::create_dir(&path).unwrap();
        TestDir { path }
    }
}

impl std::ops::Deref for TestDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("the test's folder is kept: {}", self.path.display());
            return;
        }
        remove_all(&self.path);
        let changed: Vec<_> = ENV.watched.iter().filter(|w| w.state() != w.before).map(|w| &w.git_dir).collect();
        assert!(changed.is_empty(), "a test changed a repository outside its own folder: {changed:?}");
    }
}

/// A repository a test could reach by mistake (a filter or hook run in the
/// wrong folder): zippy's hooks, configuration and refs in it must not change.
struct Watched {
    git_dir: PathBuf,
    before: Vec<(PathBuf, Vec<u8>)>,
}

impl Watched {
    fn new(path: &Path) -> Option<Self> {
        let out = Command::new("git").arg("-C").arg(path).args(["rev-parse", "--git-common-dir"]).output().ok()?;
        if !out.status.success() {
            return None;
        }
        let mut w = Watched { git_dir: path.join(String::from_utf8(out.stdout).ok()?.trim()), before: Vec::new() };
        w.before = w.state();
        Some(w)
    }

    fn state(&self) -> Vec<(PathBuf, Vec<u8>)> {
        fn read(path: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
            if path.is_dir() {
                std::fs::read_dir(path).into_iter().flatten().flatten().for_each(|e| read(&e.path(), out));
            } else if let Ok(data) = std::fs::read(path) {
                out.push((path.to_path_buf(), data));
            }
        }
        let mut out = Vec::new();
        for name in ["hooks", "config", "refs/zippy", "refs/zippy-remotes"] {
            read(&self.git_dir.join(name), &mut out);
        }
        out.sort();
        out
    }
}
