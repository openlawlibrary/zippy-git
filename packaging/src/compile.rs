//! Compiles git-zippy so that it runs on other computers than this one.

use std::path::PathBuf;
use std::process::Command;

use crate::{Result, call, home, root};

/// What the program is compiled for.
pub const TARGET: &str = if cfg!(windows) { "x86_64-pc-windows-msvc" } else { "x86_64-unknown-linux-gnu" };

/// The oldest glibc the Linux program runs with.
pub const GLIBC: &str = "2.28";

/// The folder of this build, apart from the one people work with.
fn target_dir() -> PathBuf {
    root().join("target-dist")
}

/// The program as cargo leaves it.
pub fn built_program() -> PathBuf {
    let name = if cfg!(windows) { "git-zippy.exe" } else { "git-zippy" };
    target_dir().join(TARGET).join("release").join(name)
}

/// Runs cargo with the settings of a download.
pub fn compile() -> Result<()> {
    let home = home()?;
    let cargo_home = std::env::var_os("CARGO_HOME").map_or_else(|| home.join(".cargo"), PathBuf::from);
    // Messages name source files. Without this they would carry the folders,
    // and so the user name, of whoever built the download.
    let mut flags: Vec<String> = [(&home, "home"), (&cargo_home, "cargo"), (&root(), "zippy-git")] // the last match wins
        .iter()
        .map(|(folder, name)| format!("--remap-path-prefix={}={name}", folder.display()))
        .collect();

    let mut cargo = Command::new("cargo");
    if cfg!(windows) {
        // The C++ runtime goes into the program: not every PC has VCRUNTIME140.dll.
        flags.push("-Ctarget-feature=+crt-static".to_owned());
        flags.push("-Clink-arg=/PDBALTPATH:%_PDB%".to_owned());
        // The same for the C libraries' messages (Linux needs nothing here).
        cargo.env(format!("CFLAGS_{}", TARGET.replace('-', "_")), format!("/d1trimfile:{}\\", home.display()));
        cargo.env("CMAKE_TOOLCHAIN_FILE", root().join("packaging").join("static-crt.cmake"));
        cargo.args(["build", "--target", TARGET]);
    } else {
        cargo.args(["zigbuild", "--target", &format!("{TARGET}.{GLIBC}")]);
    }
    if flags.iter().any(|f| f.contains(' ')) {
        return Err("build in a folder without spaces in its path".into());
    }
    cargo.env_remove("CARGO_ENCODED_RUSTFLAGS").env("RUSTFLAGS", flags.join(" "));
    call(cargo.args(["--release", "--locked", "--package", "zippy-git", "--target-dir"]).arg(target_dir()))
}
