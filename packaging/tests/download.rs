//! Tests of the packed download for the system they run on:
//!
//!     cargo downloads
//!     cargo test-downloads
//!
//! Each test unpacks the download into a temporary folder and installs from
//! there with a temporary home folder, so your own git settings and `PATH` are
//! not touched.

#![warn(clippy::pedantic)]

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use sha2::{Digest, Sha256};

const PROGRAM: &str = if cfg!(windows) { "git-zippy.exe" } else { "git-zippy" };

fn dist() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("dist")
}

/// The newest download for this system.
fn download() -> PathBuf {
    let ending = if cfg!(windows) { "-windows-x64.zip" } else { "-linux-x64.tar.gz" };
    fs::read_dir(dist())
        .into_iter()
        .flatten()
        .map(|e| e.unwrap().path())
        .filter(|p| p.to_string_lossy().ends_with(ending))
        .max_by_key(|p| p.metadata().unwrap().modified().unwrap())
        .expect("no download in dist/: run `cargo downloads` first")
}

/// A computer of its own for one test, as far as git and the installer see.
struct Computer {
    /// Everything of this test; deleted at the end.
    folder: PathBuf,
    /// Where the download was unpacked.
    unpacked: PathBuf,
    home: PathBuf,
    /// Where the installer puts the program unless told otherwise.
    default: PathBuf,
    path: Vec<PathBuf>,
    /// Stands for the registry key with the user's `PATH`.
    #[cfg(windows)]
    key: String,
}

impl Computer {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let id = format!("{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let folder = std::env::temp_dir().join(format!("zippy download {id}")); // a space, as in many user names
        let home = folder.join("home");
        fs::create_dir_all(&home).unwrap();
        let archive = File::open(download()).unwrap();
        #[cfg(windows)]
        zip::ZipArchive::new(archive).unwrap().extract(&folder).unwrap();
        #[cfg(not(windows))]
        tar::Archive::new(flate2::read::GzDecoder::new(archive)).unpack(&folder).unwrap();
        let unpacked = fs::read_dir(&folder).unwrap().map(|e| e.unwrap().path()).find(|p| *p != home).unwrap();
        let local = if cfg!(windows) { "AppData/Local/Programs/zippy-git" } else { ".local/bin" };
        let default = local.split('/').fold(home.clone(), |p, part| p.join(part));
        // No other git-zippy of this machine on PATH.
        let path = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .filter(|p| !p.as_os_str().is_empty() && !p.join(PROGRAM).exists())
            .collect();
        Self {
            #[cfg(windows)]
            key: format!(r"Software\zippy-git-test-{id}"),
            folder,
            unpacked,
            home,
            default,
            path,
        }
    }

    /// The program where the installer puts it.
    fn installed(&self) -> PathBuf {
        self.default.join(PROGRAM)
    }

    fn command(&self, program: impl Into<OsString>) -> Command {
        let mut command = Command::new(program.into());
        for (name, _) in std::env::vars_os() {
            let upper = name.to_string_lossy().to_uppercase();
            if upper.starts_with("GIT_") || upper.starts_with("ZIPPY_") {
                command.env_remove(name);
            }
        }
        command
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("LOCALAPPDATA", self.home.join("AppData").join("Local"))
            .env("XDG_CONFIG_HOME", self.home.join("xdg"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("ZIPPY_NO_PAUSE", "1")
            .env("PATH", std::env::join_paths(&self.path).unwrap())
            .current_dir(&self.home)
            .stdin(Stdio::null());
        command
    }

    fn try_install(&self, options: &[&str]) -> Output {
        let script = self.unpacked.join(if cfg!(windows) { "install.cmd" } else { "install.sh" });
        let mut command = self.command(script);
        #[cfg(windows)]
        command.args(["-EnvironmentKey", &self.key]);
        command.args(options).output().unwrap()
    }

    /// Installs and gives what the installer printed.
    fn install(&self, options: &[&str]) -> String {
        success(&self.try_install(options))
    }

    fn git(&self, folder: &Path, args: &[&str]) -> String {
        success(&self.command("git").args(args).current_dir(folder).output().unwrap())
    }

    fn put_first_on_path(&mut self, folder: &Path) {
        self.path.insert(0, folder.to_owned());
    }
}

impl Drop for Computer {
    fn drop(&mut self) {
        #[cfg(windows)]
        let _ = Command::new("reg").args(["delete", &format!(r"HKCU\{}", self.key), "/f"]).output();
        // Git marks its files read-only; what Windows then keeps is left to it.
        let _ = fs::remove_dir_all(&self.folder);
    }
}

/// Everything the command printed.
fn printed(out: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

fn success(out: &Output) -> String {
    assert!(out.status.success(), "{}", printed(out));
    printed(out)
}

fn names_in(folder: &Path) -> BTreeSet<String> {
    fs::read_dir(folder).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect()
}

fn same_file(one: &Path, two: &Path) -> bool {
    fs::read(one).unwrap() == fs::read(two).unwrap()
}

// What is in the download

#[test]
fn contents() {
    let scripts: &[&str] = if cfg!(windows) { &["install.cmd", "install.ps1"] } else { &["install.sh"] };
    let expected = [PROGRAM, "README.txt", "LICENSE.txt", "THIRD-PARTY-LICENSES.txt"];
    let expected: BTreeSet<String> = expected.iter().chain(scripts).map(|n| (*n).to_owned()).collect();
    assert_eq!(names_in(&Computer::new().unpacked), expected);
}

#[test]
fn licences_name_every_c_library_and_the_lgpl() {
    let text = fs::read_to_string(Computer::new().unpacked.join("THIRD-PARTY-LICENSES.txt")).unwrap();
    for wanted in [
        "libgit2, compiled in",
        "zlib, compiled in",
        "zlib-ng, compiled in",
        "preflate-rs",
        "(LGPL-3.0-or-later)",
        "GNU LESSER GENERAL PUBLIC LICENSE",
        "GNU GENERAL PUBLIC LICENSE",
        "LINKING EXCEPTION",
    ] {
        assert!(text.contains(wanted), "{wanted}");
    }
    assert!(!text.contains("zippy-git-packaging"), "what only builds the download is not in the program");
}

#[test]
fn no_paths_of_the_build_machine() {
    let data = fs::read(Computer::new().unpacked.join(PROGRAM)).unwrap().to_ascii_lowercase();
    for home in ["/home/", ":\\users\\", ":/users/"] {
        let found = data
            .windows(home.len() + 1)
            .any(|w| w.starts_with(home.as_bytes()) && (cfg!(windows) || w[home.len()].is_ascii_alphabetic()));
        assert!(!found, "{home}");
    }
}

#[test]
fn checksums() {
    let sums = fs::read_to_string(dist().join("SHA256SUMS")).unwrap();
    let archive = download();
    let sum = format!("{:x}  {}", Sha256::digest(fs::read(&archive).unwrap()), archive.file_name().unwrap().display());
    assert!(sums.lines().any(|line| line == sum), "{sum}");
}

// Installing

#[test]
fn install_then_store_and_restore_a_document() {
    let mut computer = Computer::new();
    computer.install(&[]);
    assert!(computer.installed().is_file());
    computer.put_first_on_path(&computer.default.clone());
    assert!(computer.git(&computer.home, &["zippy", "version"]).contains("git-zippy"));

    let repo = computer.home.join("repo");
    fs::create_dir(&repo).unwrap();
    computer.git(&repo, &["init", "-q"]);
    computer.git(&repo, &["config", "user.name", "Test"]);
    computer.git(&repo, &["config", "user.email", "test@example.com"]);
    let document = repo.join("report.docx");
    let mut zip = zip::ZipWriter::new(File::create(&document).unwrap());
    for (name, text) in [("[Content_Types].xml", "<Types/>"), ("word/document.xml", "<w:p>Hello</w:p>")] {
        zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(text.repeat(500).as_bytes()).unwrap();
    }
    zip.finish().unwrap();
    let before = fs::read(&document).unwrap();
    computer.git(&repo, &["zippy", "track", "*.docx"]);
    computer.git(&repo, &["add", "."]);
    computer.git(&repo, &["commit", "-qm", "Add report"]);
    assert!(computer.git(&repo, &["show", "HEAD:report.docx"]).starts_with("ZIPPY-POINTER"));
    fs::remove_file(&document).unwrap();
    computer.git(&repo, &["checkout", "--", "report.docx"]);
    assert!(fs::read(&document).unwrap() == before, "the document changed");
}

#[test]
fn install_twice_upgrades() {
    let computer = Computer::new();
    computer.install(&[]);
    fs::write(computer.installed(), b"an older version").unwrap();
    computer.install(&[]);
    assert!(same_file(&computer.installed(), &computer.unpacked.join(PROGRAM)));
    assert_eq!(names_in(&computer.default), BTreeSet::from([PROGRAM.to_owned()]));
}

#[test]
fn upgrade_while_the_program_is_running() {
    /// Stops the program also when the test fails.
    struct Running(Child);
    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let computer = Computer::new();
    computer.install(&[]);
    computer.git(&computer.home, &["init", "-q"]);
    let mut command = computer.command(computer.installed());
    command.arg("filter-process").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut running = Running(command.spawn().unwrap());
    std::thread::sleep(Duration::from_secs(1));
    assert!(running.0.try_wait().unwrap().is_none(), "it waits for git");
    computer.install(&[]);
    assert!(running.0.try_wait().unwrap().is_none(), "the upgrade left it alone");
    drop(running);
    computer.install(&[]); // removes the copy that was in use
    assert_eq!(names_in(&computer.default), BTreeSet::from([PROGRAM.to_owned()]));
}

#[test]
fn other_folder_and_no_configure() {
    let computer = Computer::new();
    let other = computer.folder.join("my tools");
    let dir = other.to_str().unwrap();
    if cfg!(windows) {
        computer.install(&["-Dir", dir, "-NoConfigure"]);
    } else {
        computer.install(&["--dir", dir, "--no-configure"]);
    }
    assert!(other.join(PROGRAM).is_file());
    assert!(!computer.default.exists());
    assert!(!computer.home.join(".gitconfig").exists());
}

#[test]
fn warns_about_another_copy_first_on_path() {
    let mut computer = Computer::new();
    let other = computer.folder.join("other");
    fs::create_dir(&other).unwrap();
    fs::copy(computer.unpacked.join(PROGRAM), other.join(PROGRAM)).unwrap();
    computer.put_first_on_path(&other);
    assert!(computer.install(&[]).contains("runs another copy"));
}

#[test]
fn without_the_program_next_to_it() {
    let computer = Computer::new();
    fs::remove_file(computer.unpacked.join(PROGRAM)).unwrap();
    let out = computer.try_install(&[]);
    assert!(!out.status.success());
    assert!(printed(&out).contains("unpack the whole download first"));
    assert!(!computer.default.exists());
}

#[cfg(not(windows))]
#[test]
fn says_when_the_folder_is_not_on_path() {
    let mut computer = Computer::new();
    assert!(computer.install(&[]).contains("is not on your PATH"));
    computer.put_first_on_path(&computer.default.clone());
    assert!(!computer.install(&[]).contains("PATH"));
}

#[cfg(not(windows))]
#[test]
fn a_link_to_a_build_is_replaced_not_written_through() {
    let computer = Computer::new();
    let build = computer.folder.join("build");
    fs::write(&build, b"build output").unwrap();
    fs::create_dir_all(&computer.default).unwrap();
    std::os::unix::fs::symlink(&build, computer.installed()).unwrap();
    computer.install(&[]);
    assert_eq!(fs::read(&build).unwrap(), b"build output");
    assert!(!computer.installed().is_symlink());
}

#[cfg(not(windows))]
#[test]
fn unknown_option() {
    let computer = Computer::new();
    let out = computer.try_install(&["--dirr"]);
    assert!(!out.status.success());
    assert!(printed(&out).contains("unknown option"));
    assert!(!computer.default.exists());
}

#[cfg(windows)]
#[test]
fn path_is_extended_once_and_kept_as_it_was() {
    let computer = Computer::new();
    let key = format!(r"HKCU\{}", computer.key);
    let before = r"%USERPROFILE%\bin;C:\Some Tools";
    let reg = |args: &[&str]| success(&Command::new("reg").args(args).output().unwrap());
    reg(&["add", &key, "/v", "Path", "/t", "REG_EXPAND_SZ", "/d", before, "/f"]);
    for _ in 0..2 {
        computer.install(&[]);
        let now = reg(&["query", &key, "/v", "Path"]);
        let (_, value) = now.split_once("REG_EXPAND_SZ").expect("the type stays");
        assert_eq!(value.trim(), format!("{before};{}", computer.default.display()));
    }
}
