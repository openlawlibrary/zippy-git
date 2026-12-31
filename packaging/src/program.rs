//! Checks the compiled program and separates its debug symbols.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::compile::GLIBC;
use crate::{Result, call, output, read};

#[cfg(test)]
mod tests;

/// The program as it is shipped, and the file with its debug symbols.
pub fn finish(built: &Path) -> Result<(PathBuf, PathBuf)> {
    if cfg!(windows) { finish_windows(built) } else { finish_linux(built) }
}

/// Windows has the symbols in a file of their own already.
fn finish_windows(built: &Path) -> Result<(PathBuf, PathBuf)> {
    let data = read(built)?.to_ascii_lowercase();
    for dll in ["vcruntime140", "api-ms-win-crt"] {
        if find(&data, dll.as_bytes()).is_some() {
            return Err(format!("the program still needs {dll}*.dll").into());
        }
    }
    Ok((built.to_owned(), built.with_file_name("git_zippy.pdb")))
}

/// Linux has them in the program, which would be several times as large.
fn finish_linux(built: &Path) -> Result<(PathBuf, PathBuf)> {
    let folder = built.ancestors().nth(2).ok_or("the program is in no folder")?;
    let (program, symbols) = (folder.join("git-zippy"), folder.join("git-zippy.debug"));
    call(Command::new("objcopy").arg("--only-keep-debug").args([built, &symbols]))?;
    // The link stores only the symbols' file name, not the folder.
    let link = format!("--add-gnu-debuglink={}", symbols.display());
    call(Command::new("objcopy").arg("--strip-all").arg(link).args([built, &program]))?;
    let needed = newest_glibc(&output(Command::new("objdump").arg("-T").arg(&program))?);
    if needed.as_slice() > numbers(GLIBC).as_slice() {
        let needed: Vec<String> = needed.iter().map(u32::to_string).collect();
        return Err(format!("the program needs glibc {}, newer than {GLIBC}", needed.join(".")).into());
    }
    Ok((program, symbols))
}

/// The highest version in the `GLIBC_2.28` marks of `objdump -T`.
fn newest_glibc(symbols: &str) -> Vec<u32> {
    symbols.split("GLIBC_").skip(1).map(numbers).max().unwrap_or_default()
}

/// The numbers of a version at the start of the text: `2.28) x` is 2 and 28.
fn numbers(text: &str) -> Vec<u32> {
    let end = text.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(text.len());
    text[..end].split('.').filter_map(|n| n.parse().ok()).collect()
}

/// Refuses a program that names the home folder of whoever built it.
pub fn check_no_private_paths(program: &[u8], home: &Path) -> Result<()> {
    let data = program.to_ascii_lowercase();
    let home = home.to_string_lossy().to_ascii_lowercase();
    for form in [home.replace('\\', "/"), home] {
        if let Some(at) = find(&data, form.as_bytes()) {
            let around = String::from_utf8_lossy(&data[at..data.len().min(at + 150)]).into_owned();
            return Err(format!("the program contains a path of this computer: {around:?}").into());
        }
    }
    Ok(())
}

/// Where the bytes occur first.
fn find(data: &[u8], wanted: &[u8]) -> Option<usize> {
    data.windows(wanted.len()).position(|w| w == wanted)
}
