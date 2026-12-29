//! `cargo perf`: did zippy become slower? Measures an older version and this
//! one in turn, on the same computer and the same documents, and fails when a
//! step takes clearly longer. See tests/README.md, "Performance".

#![warn(clippy::pedantic)]
#![allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap, reason = "Sizes in tests are small")]
#![allow(clippy::format_collect, reason = "Shorter, and not part of what is measured")]

#[path = "../../tests/suite/framework/mod.rs"]
#[allow(dead_code, unused_imports, reason = "Most of it is for the test suite")]
#[allow(clippy::pedantic, reason = "Checked with the test suite")]
mod framework;

mod compare;
mod documents;
mod session;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Instant;

use clap::Parser;

use compare::Runs;
use framework::env::EXE;
use session::{Installed, Material};

/// Compare the speed of this version with an older one
#[derive(Parser)]
#[command(name = "cargo perf")]
struct Options {
    /// The older version: a commit, tag or branch, or a git-zippy program
    #[arg(long, value_name = "VERSION", default_value = "origin/main")]
    old: String,
    /// Measure this version or program instead of the code as it is now
    #[arg(long, value_name = "VERSION")]
    new: Option<String>,
    /// How often each version is measured; doubled when a step looks slower
    #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u32).range(1..))]
    rounds: u32,
    /// How many ordinary documents
    #[arg(long, default_value_t = 200, value_parser = clap::value_parser!(u32).range(1..))]
    documents: u32,
    /// Percent a step may be slower, or need more memory
    #[arg(long, default_value_t = 20.0)]
    limit: f64,
    /// Show a slower step, but do not fail
    #[arg(long)]
    report_only: bool,
    /// `cargo bench` adds it
    #[arg(long, hide = true)]
    bench: bool,
}

fn main() -> ExitCode {
    let options = Options::parse();
    let (old, old_name) = program(&options.old);
    let (new, new_name) = options.new.as_deref().map_or_else(this_version, program);
    let corpus = std::env::var_os("ZIPPY_CORPUS").map(PathBuf::from);
    let count = options.documents as usize;
    eprintln!("preparing the documents");
    let material = Material::new(
        corpus.as_deref().map_or_else(|| documents::ordinary(count), |folder| documents::from_folder(folder, count)),
    );
    assert!(!material.ordinary.is_empty(), "no documents in ZIPPY_CORPUS");

    let mut race = Race::new(&old, &new);
    race.run(options.rounds, &material);
    let mut lines = compare::compare(&race.old_runs, &race.new_runs);
    if compare::regressed(&lines, options.limit) {
        eprintln!("something looks slower: measuring again, to be sure");
        race.run(options.rounds, &material);
        lines = compare::compare(&race.old_runs, &race.new_runs);
    }

    let system = std::env::consts::OS;
    let source = if corpus.is_some() { "own" } else { "generated" };
    let used = material.ordinary.len();
    println!("### Speed on {system}: {new_name} compared with {old_name}\n");
    println!("{}", compare::table(&lines, options.limit));
    println!(
        "{used} {source} documents, the fastest of {} runs each. {}",
        race.old_runs.len(),
        if race.same_pointers { "Both versions write the same pointers." } else { "**The pointers differ.**" }
    );
    let about = [
        ("old", old_name),
        ("new", new_name),
        ("system", system.to_string()),
        ("documents", format!("{used} {source}")),
    ];
    let results = target().join("results.jsonl");
    std::fs::write(&results, compare::json(&lines, &about)).unwrap();
    eprintln!("saved as {}", results.display());

    if !compare::regressed(&lines, options.limit) {
        return ExitCode::SUCCESS;
    }
    println!("\nMarked steps are more than {}% worse.", options.limit);
    if options.report_only { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// The two versions, and what was measured so far.
struct Race {
    old: Installed,
    new: Installed,
    old_runs: Runs,
    new_runs: Runs,
    same_pointers: bool,
}

impl Race {
    fn new(old: &Path, new: &Path) -> Self {
        Race {
            old: Installed::new(old),
            new: Installed::new(new),
            old_runs: Runs::new(),
            new_runs: Runs::new(),
            same_pointers: true,
        }
    }

    /// In turn, so that whatever else the computer does slows both down. Who
    /// goes first changes each time.
    fn run(&mut self, rounds: u32, material: &Material) {
        for round in 0..rounds {
            let start = Instant::now();
            let old_first = round % 2 == 0;
            let first = if old_first { &self.old } else { &self.new }.session(material);
            let second = if old_first { &self.new } else { &self.old }.session(material);
            self.same_pointers &= first.1 == second.1;
            let (old, new) = if old_first { (first.0, second.0) } else { (second.0, first.0) };
            self.old_runs.push(old);
            self.new_runs.push(new);
            eprintln!("round {} of {rounds}: {:.0} s", round + 1, start.elapsed().as_secs_f64());
        }
    }
}

/// The program cargo just built, and the commit it is from.
fn this_version() -> (PathBuf, String) {
    let changed = !git(&["status", "--porcelain", "--", "src", "Cargo.toml", "Cargo.lock"]).is_empty();
    let commit = git(&["rev-parse", "--short=9", "HEAD"]);
    let name = if changed { format!("{commit} with changes") } else { commit };
    (env!("CARGO_BIN_EXE_git-zippy").into(), name)
}

/// A program as it is; anything else names a commit, which is built.
fn program(version: &str) -> (PathBuf, String) {
    let path = Path::new(version);
    if path.is_file() {
        return (std::path::absolute(path).unwrap(), "a given program".into());
    }
    let commit = git(&["rev-parse", "--verify", "--short=9", &format!("{version}^{{commit}}")]);
    let folder = target().join("versions").join(&commit);
    let built = folder.join(EXE);
    if !built.is_file() {
        eprintln!("building {commit}");
        build(&commit, &folder, &built);
    }
    (built, commit)
}

/// Builds a commit in a clone of its own: your files stay as they are.
fn build(commit: &str, folder: &Path, to: &Path) {
    let _ = std::fs::remove_dir_all(folder);
    let source = folder.join("source");
    git(&["clone", "-q", "--shared", "--no-checkout", ".", source.to_str().unwrap()]);
    git(&["-C", source.to_str().unwrap(), "checkout", "-q", "--detach", commit]);
    // shared by all versions, so that the libraries are compiled once
    let target = target().join("versions").join("target");
    let status = Command::new(env!("CARGO"))
        .current_dir(&source)
        .args(["build", "--release", "--locked", "--target-dir"])
        .arg(&target)
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "cannot build {commit}");
    std::fs::copy(target.join("release").join(EXE), to).unwrap();
    let _ = std::fs::remove_dir_all(source);
}

/// target-perf: ignored by git.
fn target() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("target-perf")
}

/// git in this repository.
fn git(args: &[&str]) -> String {
    let out = Command::new("git").current_dir(env!("CARGO_MANIFEST_DIR")).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}
