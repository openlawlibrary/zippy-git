//! `cargo downloads`: builds the download for the system this runs on, into
//! `dist/`. See docs/how-to/build-the-downloads.md.
//!
//! - Linux: `dist/zippy-git-VERSION-linux-x64.tar.gz`
//! - Windows: `dist/zippy-git-VERSION-windows-x64.zip`
//!
//! Both also get the debug symbols as a separate `-symbols` file, and every
//! file of this version found in `dist/` is listed in `SHA256SUMS`.

#![warn(clippy::pedantic)]

mod archive;
mod compile;
mod licences;
mod program;

use std::error::Error;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use clap::Parser;
use sha2::{Digest, Sha256};

use archive::Packed;

/// What can go wrong is told to the person who builds, nothing handles it.
type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// The name of this system's downloads, and how they are packed.
const SYSTEM: &str = if cfg!(windows) { "windows-x64.zip" } else { "linux-x64.tar.gz" };

/// Build the download for this system into dist/
#[derive(Parser)]
#[command(name = "cargo downloads")]
struct Options {
    /// Pack what was built before
    #[arg(long)]
    no_build: bool,
}

fn main() -> ExitCode {
    match run(&Options::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("cargo downloads: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Builds, checks and packs the program.
fn run(options: &Options) -> Result<()> {
    if !options.no_build {
        compile::compile()?;
    }
    let (package, linked) = licences::packages()?;
    let version = &package.version;
    let built = compile::built_program();
    let said = output(Command::new(&built).arg("version"))?;
    if said.trim() != format!("git-zippy {version}") {
        return Err(format!("the program says '{}', expected 'git-zippy {version}'", said.trim()).into());
    }
    let (program, symbols) = program::finish(&built)?;
    program::check_no_private_paths(&read(&program)?, &home()?)?;

    let dist = root().join("dist");
    std::fs::create_dir_all(&dist)?;
    let folder = format!("zippy-git-{version}");
    let (system, ending) = SYSTEM.split_once('.').ok_or("SYSTEM has no ending")?;
    let files = contents(&program, version, system, &linked)?;
    archive::pack(&dist.join(format!("{folder}-{system}.{ending}")), &folder, &files)?;
    let symbols = Packed::file(file_name(&symbols), read(&symbols)?);
    archive::pack(&dist.join(format!("{folder}-{system}-symbols.{ending}")), &folder, &[symbols])?;
    write_checksums(&dist, &folder)
}

/// Everything in the download, in the order it is packed.
fn contents(program: &Path, version: &str, system: &str, linked: &[licences::Package]) -> Result<Vec<Packed>> {
    let here = root().join("packaging");
    let scripts: &[&str] = if cfg!(windows) { &["install.cmd", "install.ps1"] } else { &["install.sh"] };
    let mut files = vec![Packed::program(file_name(program), read(program)?)];
    for script in scripts {
        files.push(Packed::program((*script).to_owned(), native_lines(&text(&here.join(script))?)));
    }
    let readme = text(&here.join(format!("README-{system}.txt")))?;
    files.push(Packed::file("README.txt".to_owned(), native_lines(&readme)));
    files.push(Packed::file("LICENSE.txt".to_owned(), native_lines(&text(&root().join("LICENSE"))?)));
    let licences = licences::text_of_all(version, linked, &here.join("licenses"))?;
    files.push(Packed::file("THIRD-PARTY-LICENSES.txt".to_owned(), native_lines(&licences)));
    Ok(files)
}

/// Lists every download of this version in `SHA256SUMS`, also the ones copied
/// here from the other system.
fn write_checksums(dist: &Path, folder: &str) -> Result<()> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dist)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if name.starts_with(&format!("{folder}-")) && [".zip", ".tar.gz"].iter().any(|e| name.ends_with(e)) {
            names.push(name);
        }
    }
    names.sort();
    let mut sums = String::new();
    for name in &names {
        let data = read(&dist.join(name))?;
        writeln!(sums, "{:x}  {name}", Sha256::digest(&data))?;
        println!("{:>8} KB  dist/{name}", data.len() / 1000);
    }
    std::fs::write(dist.join("SHA256SUMS"), sums)?;
    Ok(())
}

/// The folder of the repository.
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap_or(Path::new(".")).to_owned()
}

/// The home folder of whoever builds.
fn home() -> Result<PathBuf> {
    std::env::home_dir().filter(|p| !p.as_os_str().is_empty()).ok_or_else(|| "no home folder".into())
}

/// The last part of a path.
fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// A file's bytes; the error names the file.
fn read(path: &Path) -> Result<Vec<u8>> {
    std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()).into())
}

/// A text file with `\n` line ends, whatever git checked out.
fn text(path: &Path) -> Result<String> {
    Ok(String::from_utf8_lossy(&read(path)?).replace("\r\n", "\n"))
}

/// The text with the line ends of the system the download is for.
fn native_lines(text: &str) -> Vec<u8> {
    if cfg!(windows) { text.replace('\n', "\r\n") } else { text.to_owned() }.into_bytes()
}

/// Runs a command in the repository; an error when it fails.
fn call(command: &mut Command) -> Result<()> {
    let status = command.current_dir(root()).status().map_err(|e| not_started(command, &e))?;
    if status.success() { Ok(()) } else { Err(failed(command)) }
}

/// Like [`call`], and gives what the command printed.
fn output(command: &mut Command) -> Result<String> {
    let done = command.current_dir(root()).stderr(Stdio::inherit()).output().map_err(|e| not_started(command, &e))?;
    if done.status.success() { Ok(String::from_utf8_lossy(&done.stdout).into_owned()) } else { Err(failed(command)) }
}

/// The error for a program that is not installed.
fn not_started(command: &Command, error: &std::io::Error) -> Box<dyn Error> {
    format!("{} does not start: {error}", command.get_program().display()).into()
}

/// The error for a command that ended with one.
fn failed(command: &Command) -> Box<dyn Error> {
    format!("{} failed", command.get_program().display()).into()
}
