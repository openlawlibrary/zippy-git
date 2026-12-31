//! `git zippy checkout`: files that still hold pointer text, and getting the
//! documents in their place.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::git;
use crate::num::to_u64;
use crate::pointer::POINTER_MAGIC;
use crate::storage::container;
use crate::text;
use crate::util::{self, Error, Result};

/// The items of a NUL-separated list.
fn split0(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|&byte| byte == 0)
        .filter(|item| !item.is_empty())
        .map(|item| String::from_utf8_lossy(item).into_owned())
        .collect()
}

/// Sizes of files as their folder lists them, without opening one: on
/// Windows the first open of a file written a moment ago can take 16 ms,
/// which is minutes after a checkout of 20,000 documents.
#[derive(Default)]
struct Sizes {
    /// The files of each folder seen so far, with their sizes.
    folders: HashMap<PathBuf, HashMap<OsString, u64>>,
}

impl Sizes {
    /// None when the listing does not say: a missing file, a link, or a name
    /// the file system spells differently.
    fn of(&mut self, file: &Path) -> Option<u64> {
        let folder = file.parent()?;
        if let Some(listed) = self.folders.get(folder) {
            return listed.get(file.file_name()?).copied();
        }
        let listed: HashMap<OsString, u64> = fs::read_dir(folder)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                // the entry's own data; for a link not its target's
                let meta = entry.metadata().ok()?;
                meta.is_file().then(|| (entry.file_name(), meta.len()))
            })
            .collect();
        let size = listed.get(file.file_name()?).copied();
        self.folders.insert(folder.to_path_buf(), listed);
        size
    }
}

/// Paths (from the top) of zippy files whose working copy is the index's
/// pointer, byte for byte.
pub fn pointer_files(top: &Path, pathspecs: &[String], cwd: Option<&Path>) -> Result<Vec<String>> {
    let mut args = vec!["ls-files", "-s", "-z", "--full-name", "--"];
    args.extend(pathspecs.iter().map(String::as_str));
    let listed = git::output(&args, cwd.unwrap_or(top), None)?;
    let mut staged: Vec<(String, String)> = Vec::new();
    for rec in split0(&listed) {
        let Some((info, path)) = rec.split_once('\t') else { continue };
        let mut fields = info.split_whitespace();
        if let (Some("100644" | "100755"), Some(oid), Some("0")) = (fields.next(), fields.next(), fields.next()) {
            staged.push((path.to_owned(), oid.to_owned()));
        }
    }
    if staged.is_empty() {
        return Ok(Vec::new());
    }
    let mut input = Vec::new();
    for (path, _) in &staged {
        input.extend_from_slice(path.as_bytes());
        input.push(0);
    }
    let attrs = split0(&git::output(&["check-attr", "-z", "--stdin", "filter"], top, Some(&input))?);
    // path, attribute, value
    let zippy = attrs.as_chunks::<3>().0.iter().filter(|[_, _, value]| value == "zippy").map(|[path, _, _]| path);
    let by_path: HashMap<&str, &String> = staged.iter().map(|(path, oid)| (path.as_str(), oid)).collect();
    // A file that is the index's pointer has the pointer's size. Only when
    // both sizes are known and differ is the file left unopened.
    let repo = git::discover().or_else(|_| Ok::<_, Error>(git2::Repository::open(top)?)).ok();
    let odb = repo.as_ref().and_then(|opened| opened.odb().ok());
    let pointer_size = |path: &str| {
        let oid = git2::Oid::from_str(by_path.get(path)?).ok()?;
        Some(to_u64(odb.as_ref()?.read_header(oid).ok()?.0))
    };
    let mut sizes = Sizes::default();
    let mut candidates = Vec::new();
    for path in zippy {
        if let (Some(here), Some(pointer)) = (sizes.of(&top.join(path)), pointer_size(path))
            && here != pointer
        {
            continue;
        }
        if let Ok(mut file) = File::open(top.join(path)) {
            let mut head = [0_u8; POINTER_MAGIC.len()];
            if file.read_exact(&mut head).is_ok() && head == *POINTER_MAGIC.as_bytes() {
                candidates.push(path.clone());
            }
        }
    }
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    // Hashed here, not with `git hash-object --stdin-paths`: that reads one
    // path per line, and a file name may hold a newline.
    let mut out = Vec::new();
    for path in candidates {
        let Ok(data) = fs::read(top.join(&path)) else { continue };
        let oid = git2::Oid::hash_object(git2::ObjectType::Blob, &data)?.to_string();
        if by_path.get(path.as_str()).is_some_and(|staged_oid| **staged_oid == oid) {
            out.push(path);
        }
    }
    Ok(out)
}

/// Delete `paths` and check them out again (smudge runs).
pub fn checkout(top: &Path, paths: &[String]) -> Result<i32> {
    for path in paths {
        util::best_effort(fs::remove_file(top.join(path)));
    }
    let mut child = Command::new("git")
        .args(["--literal-pathspecs", "checkout", "--pathspec-from-file=-", "--pathspec-file-nul"])
        .env(container::FETCH_NOW_ENV, "1")
        .current_dir(top)
        .stdin(Stdio::piped())
        .spawn()?;
    let mut input = Vec::new();
    for path in paths {
        input.extend_from_slice(path.as_bytes());
        input.push(0);
    }
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(&input)?;
    }
    Ok(child.wait()?.code().unwrap_or(1))
}

/// What to print about files that still hold pointer text.
pub fn report(paths: &[String]) -> Vec<String> {
    let limit = 10;
    let mut lines = vec![format!(
        "{} file(s) here still hold pointer text instead of the document (a rebuild failed, or checked out before zippy was installed):",
        paths.len()
    )];
    lines.extend(paths.iter().take(limit).map(|path| format!("    {}", text::one_line(path))));
    if paths.len() > limit {
        lines.push(format!("    ... and {} more", paths.len() - limit));
    }
    lines.push("  Restore them (only these files; your other changes are kept): git zippy checkout".into());
    lines
}

/// Of the NUL-separated repository paths in `listed`, those whose `filter`
/// attribute is zippy.
pub fn with_zippy_filter(repo: &Path, listed: &[u8]) -> Result<Vec<OsString>> {
    let said = git::output(&["check-attr", "-z", "--stdin", "filter"], repo, Some(listed))?;
    // path NUL attribute NUL value NUL
    let fields: Vec<&[u8]> = said.split(|byte| *byte == 0).collect();
    let zippy = fields.as_chunks::<3>().0.iter().filter(|[_, _, value]| *value == b"zippy");
    Ok(zippy.map(|[path, _, _]| git::path_from_bytes(path)).collect())
}

#[cfg(test)]
mod tests;
