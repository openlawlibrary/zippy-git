//! Collects the licences of everything compiled into the program.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::compile::TARGET;
use crate::{Result, file_name, output, text};

#[cfg(test)]
mod tests;

/// C libraries compiled into the program: the package that carries each one,
/// its name, and its licence file inside that package.
const C_LIBRARIES: [(&str, &str, &str); 3] = [
    ("libgit2-sys", "libgit2", "libgit2/COPYING"),
    ("libz-sys", "zlib", "src/zlib/LICENSE"),
    ("libz-ng-sys", "zlib-ng", "src/zlib-ng/LICENSE.md"),
];

/// What `cargo metadata` says about a package.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Package {
    /// Its name on crates.io.
    name: String,
    /// Its version.
    pub version: String,
    /// The licence it names in `Cargo.toml`.
    licence: String,
    /// The folder with its source.
    folder: PathBuf,
}

/// zippy-git itself, and the packages that end up in the program: no build
/// tools, no macros.
pub fn packages() -> Result<(Package, Vec<Package>)> {
    let printed = output(
        Command::new("cargo")
            .args(["metadata", "--format-version", "1", "--locked", "--filter-platform", TARGET])
            .stdout(Stdio::piped()),
    )?;
    linked(&serde_json::from_str(&printed)?)
}

/// Follows the dependencies from zippy-git on.
fn linked(metadata: &Value) -> Result<(Package, Vec<Package>)> {
    let by_id = |list: &'static str, value: &Value| -> HashMap<String, Value> {
        items(&value[list]).map(|v| (string(&v["id"]), v.clone())).collect()
    };
    let packages = by_id("packages", metadata);
    let nodes = by_id("nodes", &metadata["resolve"]);
    let root = string(&metadata["resolve"]["root"]);
    let mut seen = BTreeSet::new();
    let mut todo = vec![root.clone()];
    while let Some(id) = todo.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        let node = nodes.get(&id).ok_or_else(|| format!("cargo metadata has no node {id}"))?;
        for dependency in items(&node["deps"]) {
            let id = string(&dependency["pkg"]);
            let package = packages.get(&id).ok_or_else(|| format!("cargo metadata has no package {id}"))?;
            let is_macro = items(&package["targets"]).any(|t| items(&t["kind"]).any(|k| k == "proc-macro"));
            // no kind: an ordinary dependency, not one for tests or build scripts
            if !is_macro && items(&dependency["dep_kinds"]).any(|k| k["kind"].is_null()) {
                todo.push(id);
            }
        }
    }
    seen.remove(&root);
    let mut linked: Vec<Package> = seen.iter().map(|id| package(&packages[id])).collect();
    linked.sort();
    let zippy = packages.get(&root).ok_or("cargo metadata does not name zippy-git")?;
    Ok((package(zippy), linked))
}

/// The entries of a JSON list; none for anything else.
fn items(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

/// A JSON text; empty for anything else.
fn string(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

/// The parts of a package's description that are used here.
fn package(value: &Value) -> Package {
    let manifest = PathBuf::from(string(&value["manifest_path"]));
    Package {
        name: string(&value["name"]),
        version: string(&value["version"]),
        licence: string(&value["license"]),
        folder: manifest.parent().unwrap_or(Path::new("")).to_owned(),
    }
}

/// The text of `THIRD-PARTY-LICENSES.txt`. `extra` is a folder with licences
/// that the packages mention but do not carry.
pub fn text_of_all(version: &str, packages: &[Package], extra: &Path) -> Result<String> {
    let mut sections = Sections::default();
    let mut copyleft = String::new();
    for package in packages {
        let title = format!("{} {}", package.name, package.version);
        let names = files_in(&package.folder)?.into_iter().filter(|p| is_licence_file(&file_name(p)));
        sections.add(&title, &package.licence, &names.collect::<Vec<_>>())?;
        if is_copyleft(&package.licence) {
            writeln!(copyleft, "  {title} ({})", package.licence)?;
        }
        if let Some((_, library, path)) = C_LIBRARIES.iter().find(|(name, ..)| *name == package.name) {
            let title = format!("{library}, compiled in by {title}");
            sections.add(&title, "see the text", &[package.folder.join(path)])?;
        }
    }
    for path in files_in(extra)? {
        let title = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        sections.add(&title, "see the text", &[path])?;
    }
    if copyleft.is_empty() {
        copyleft.push_str("  none\n");
    }
    Ok(format!(
        "Licences of the software compiled into git-zippy {version}

zippy-git itself is under the Apache License 2.0 (LICENSE). The program also
contains the Rust standard library (MIT or Apache-2.0,
https://github.com/rust-lang/rust) and the packages below.

Under the GNU Lesser General Public License, statically linked:
{copyleft}You may replace such a library with a modified version: the complete source of
git-zippy {version}, with the exact version of every package in Cargo.lock and
the build steps, is at https://github.com/openlawlibrary/zippy-git. Point Cargo
at your version with a [patch.crates-io] section and build again.

{}",
        sections.text
    ))
}

/// The licence texts so far. One that many packages share is there once.
#[derive(Default)]
struct Sections {
    /// The finished part of the file.
    text: String,
    /// Which package had a licence text first.
    first_with: BTreeMap<String, String>,
}

impl Sections {
    /// Adds a package with its licence files.
    fn add(&mut self, title: &str, licence: &str, files: &[PathBuf]) -> Result<()> {
        let line = "=".repeat(78);
        write!(self.text, "{line}\n{title}\nLicence: {licence}\n{line}\n\n")?;
        if files.is_empty() {
            self.text.push_str("The package has no licence file of its own.\n\n");
        }
        for path in files {
            let (name, text) = (file_name(path), text(path)?.trim().to_owned());
            if let Some(first) = self.first_with.get(&text) {
                write!(self.text, "{name}: same text as in {first}, above.\n\n")?;
            } else {
                write!(self.text, "--- {name} ---\n\n{text}\n\n")?;
                self.first_with.insert(text, title.to_owned());
            }
        }
        Ok(())
    }
}

/// The files of a folder by name, without its subfolders.
fn files_in(folder: &Path) -> Result<Vec<PathBuf>> {
    let entries = std::fs::read_dir(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let mut files = entries.map(|e| e.map(|e| e.path())).collect::<std::io::Result<Vec<_>>>()?;
    files.retain(|p| p.is_file());
    files.sort();
    Ok(files)
}

/// Whether a file has a name that licence files have.
fn is_licence_file(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    ["licence", "license", "copying", "notice", "copyright", "unlicense"].iter().any(|start| name.starts_with(start))
}

/// Whether the GPL or LGPL is the only choice.
fn is_copyleft(licence: &str) -> bool {
    licence.contains("GPL") && !licence.contains(" OR ")
}
