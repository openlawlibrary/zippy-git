//! `git zippy track`, `untrack` and `checkout`.

use crate::container;
use crate::filter_process;
use crate::lfs;
use crate::num::to_u64;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::fs::File;
use std::io::ErrorKind;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

use crate::util::{self, Error, Result};

/// What a line of .gitattributes needs for zippy.
pub const ATTRS: &str = "filter=zippy merge=binary -text";
/// The comment above our lines in .gitignore.
const IGNORE_HEADER: &str = "# Office lock files (added by git zippy track)";
/// The lock files that office programs put beside an open document.
const IGNORE_LINES: [&str; 2] = ["~$*", ".~lock.*#"];
/// Attributes without which git would try to merge or convert a pointer as text.
const REQUIRED: [&str; 2] = ["merge=binary", "-text"];

/// `pattern` as .gitattributes spells it: a space ends a pattern there and `#` starts a comment.
pub fn escape(pattern: &str) -> String {
    let path = pattern.replace(' ', "[[:space:]]");
    if path.starts_with('#') { format!("\\{path}") } else { path }
}

/// A text file as git reads it: lines end in \n (or \r\n), and bytes that
/// are not UTF-8 are part of a line like any other.
struct Lines {
    /// The lines without their ends.
    rows: Vec<Vec<u8>>,
    /// Whether to write lines with \r
    /// , as they were.
    crlf: bool,
    /// Whether the file was there.
    existed: bool,
}

impl Lines {
    /// A missing file is an empty one; a file that cannot be read is an
    /// error, never an empty file (writing it back would wipe it).
    fn read(path: &Path) -> Result<Lines> {
        regular_or_absent(path)?;
        let data = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Ok(Lines { rows: Vec::new(), crlf: false, existed: false });
            }
            Err(err) => return Err(Error(format!("cannot read {}: {err}", path.display()))),
        };
        let crlf = data.windows(2).any(|w| w == b"\r\n");
        let mut rows: Vec<Vec<u8>> = data
            .split(|&byte| byte == b'\n')
            .map(|bytes| bytes.strip_suffix(b"\r").unwrap_or(bytes).to_vec())
            .collect();
        if rows.last().is_some_and(Vec::is_empty) {
            rows.pop();
        }
        Ok(Lines { rows, crlf, existed: true })
    }
    /// The lines as text, for looking at; `rows` is what is written.
    fn texts(&self) -> Vec<String> {
        self.rows.iter().map(|row| String::from_utf8_lossy(row).into_owned()).collect()
    }
    /// Write the file back.
    fn write(&self, path: &Path) -> Result<()> {
        let eol: &[u8] = if self.crlf { b"\r\n" } else { b"\n" };
        let mut out = Vec::new();
        for bytes in &self.rows {
            out.extend_from_slice(bytes);
            out.extend_from_slice(eol);
        }
        regular_or_absent(path)?;
        fs::write(path, out).map_err(|err| Error(format!("cannot write {}: {err}", path.display())))
    }
}

/// .gitattributes and .gitignore come with the repository, and a commit can
/// make either a symbolic link to any file of the user's. git itself does
/// not follow such a link; neither does track.
fn regular_or_absent(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() => Err(Error(format!(
            "{} is a symbolic link or not a regular file; git zippy does not read or change it",
            path.display()
        ))),
        _ => Ok(()),
    }
}

/// The pattern of a .gitattributes line; None for an empty line and a comment.
fn pattern_of(line: &str) -> Option<String> {
    line.split_whitespace().next().filter(|word| !word.starts_with('#')).map(str::to_owned)
}

/// Pattern and line of everything .gitattributes gives to zippy.
pub fn zippy_lines(repo_dir: &Path) -> Vec<(String, String)> {
    Lines::read(&repo_dir.join(".gitattributes"))
        .map(|lines| lines.texts())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|line| {
            let path = pattern_of(&line)?;
            line.split_whitespace().any(|word| word == "filter=zippy").then_some((path, line))
        })
        .collect()
}

/// The attribute a token of a .gitattributes line sets: `name`, `-name`,
/// `!name` or `name=value`.
fn attr_name(token: &str) -> &str {
    let text = token.strip_prefix(['-', '!']).unwrap_or(token);
    text.split('=').next().unwrap_or(text)
}

/// The attributes zippy's line decides; every other one on a line is kept.
const OWNED: [&str; 4] = ["filter", "merge", "text", "zippy-lfs"];

/// The attributes this line needs and does not have.
pub fn problems(line: &str) -> Vec<&'static str> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    REQUIRED.iter().copied().filter(|attribute| !tokens.contains(attribute)).collect()
}

/// Give `pattern` its line in `rows`, and say in `report` what was done.
///
/// There is one line per pattern: ours, plus every attribute the old lines
/// set that is not zippy's to decide (diff=..., eol=..., linguist-...).
fn track_one(rows: &mut Vec<Vec<u8>>, pattern: &str, lfs: Option<&str>, report: &mut Vec<String>) {
    let esc = escape(pattern);
    let mut line = format!("{esc} {ATTRS}");
    if let Some(extensions) = lfs {
        line.push_str(" zippy-lfs=");
        line.push_str(extensions);
    }
    let mut place = None;
    let mut old: Vec<String> = Vec::new();
    let mut at = 0;
    rows.retain(|row| {
        let text = String::from_utf8_lossy(row).into_owned();
        if pattern_of(&text).as_deref() != Some(&esc) {
            at += 1;
            return true;
        }
        place.get_or_insert(at);
        old.push(text);
        false
    });
    let mut others: Vec<&str> = Vec::new();
    let mut had_lfs = false;
    for word in old.iter().flat_map(|text| text.split_whitespace().skip(1)) {
        let name = attr_name(word);
        had_lfs |= name == lfs::ATTRIBUTE;
        if !OWNED.contains(&name) {
            others.retain(|other| attr_name(other) != name);
            others.push(word);
        }
    }
    for word in others {
        line.push(' ');
        line.push_str(word);
    }
    match old.first() {
        None => report.push(format!("Tracking \"{pattern}\"")),
        Some(first) if first.trim() == line && old.len() == 1 => {
            report.push(format!("\"{pattern}\" already tracked"));
            // spaces around it stay too: the file does not change
            line.clone_from(first);
        }
        Some(first) => {
            if first.split_whitespace().any(|word| word == "filter=zippy") {
                report.push(format!("Updated \"{pattern}\"   (was: {})", first.trim()));
            } else {
                report.push(format!("Tracking \"{pattern}\" - replaced: {}", first.trim()));
            }
            if had_lfs && lfs.is_none() {
                report.push(format!(
                    "  \"{pattern}\": zippy-lfs removed, parts no longer go to LFS (to keep it, run track with --lfs or --lfs=EXT,...)"
                ));
            }
        }
    }
    rows.insert(place.unwrap_or(rows.len()), line.into_bytes());
}

/// `git zippy track`: write the patterns into .gitattributes, and the lock
/// files of office programs into .gitignore. Returns the lines to print.
pub fn track(repo_dir: &Path, patterns: &[String], lfs: Option<&str>) -> Result<Vec<String>> {
    let path = repo_dir.join(".gitattributes");
    let mut file = Lines::read(&path)?;
    let before = file.rows.clone();
    let mut report = Vec::new();
    for pattern in patterns {
        track_one(&mut file.rows, pattern, lfs, &mut report);
    }
    if file.rows != before || !file.existed {
        file.write(&path)?;
    }
    report.extend(ignore_lock_files(repo_dir)?);
    for pattern in patterns {
        let out = Command::new("git").args(["ls-files", "--", pattern]).current_dir(repo_dir).output()?;
        let n = String::from_utf8_lossy(&out.stdout).split_whitespace().count();
        if n > 0 {
            report.push(format!(
                "{n} file(s) matching \"{pattern}\" are already committed; they stay as they are until they change. To store them unpacked now: git zippy convert \"{pattern}\""
            ));
        }
    }
    report.push("Commit .gitattributes so every clone gets it: git add .gitattributes".into());
    Ok(report)
}

/// Add the missing `IGNORE_LINES` to .gitignore. Returns the lines to print.
fn ignore_lock_files(repo_dir: &Path) -> Result<Vec<String>> {
    let path = repo_dir.join(".gitignore");
    let mut file = Lines::read(&path)?;
    let texts = file.texts();
    let missing: Vec<&str> =
        IGNORE_LINES.into_iter().filter(|wanted| !texts.iter().any(|line| line.trim() == *wanted)).collect();
    if missing.is_empty() {
        return Ok(Vec::new());
    }
    if texts.last().is_some_and(|line| !line.trim().is_empty()) {
        file.rows.push(Vec::new());
    }
    if !texts.iter().any(|line| line == IGNORE_HEADER) {
        file.rows.push(IGNORE_HEADER.into());
    }
    file.rows.extend(missing.iter().map(|pattern| pattern.as_bytes().to_vec()));
    file.write(&path)?;
    Ok(vec![format!("Ignoring office lock files in .gitignore: {} (commit it: git add .gitignore)", missing.join(" "))])
}

/// `git zippy untrack`: take the patterns out of .gitattributes. Returns the lines to print.
pub fn untrack(repo_dir: &Path, patterns: &[String]) -> Result<Vec<String>> {
    let path = repo_dir.join(".gitattributes");
    let mut file = Lines::read(&path)?;
    let mut report = Vec::new();
    let mut changed = false;
    for pattern in patterns {
        let esc = escape(pattern);
        let before = file.rows.len();
        file.rows.retain(|row| {
            let line = String::from_utf8_lossy(row);
            !(pattern_of(&line).as_deref() == Some(&esc) && line.split_whitespace().any(|word| word == "filter=zippy"))
        });
        report.push(if file.rows.len() < before {
            changed = true;
            format!("Untracking \"{pattern}\"")
        } else {
            format!("\"{pattern}\" was not tracked")
        });
    }
    if changed {
        file.write(&path)?;
    }
    Ok(report)
}

/// The patterns and the LFS extensions among the arguments of `git zippy track`.
pub fn parse_args(args: &[String]) -> Result<(Vec<String>, Option<String>)> {
    let mut patterns = Vec::new();
    let mut lfs = None;
    for arg in args {
        if arg == "--lfs" {
            lfs = Some(lfs::DEFAULT_EXTENSIONS.join(","));
        } else if let Some(value) = arg.strip_prefix("--lfs=") {
            let list: Vec<String> = value
                .split(',')
                .map(str::trim)
                .filter(|extension| !extension.is_empty())
                .map(|extension| extension.trim_start_matches('.').to_lowercase())
                .collect();
            lfs = if list.is_empty() { None } else { Some(list.join(",")) };
        } else if arg == "--no-lfs" {
            lfs = None;
        } else if arg.starts_with('-') {
            return Err(Error(format!("unknown option {arg}")));
        } else {
            patterns.push(arg.clone());
        }
    }
    Ok((patterns, lfs))
}

// --- git zippy checkout ----------------------------------------------------------

/// Run git in `cwd` with `input` on its standard input; its output, or an error that says why it failed.
pub fn git_bytes(cwd: &Path, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>> {
    let mut command = Command::new("git");
    command.args(args).current_dir(cwd).stdout(Stdio::piped()).stderr(Stdio::piped());
    command.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() });
    let mut child = command.spawn()?;
    let stdin = child.stdin.take();
    // written while the output is read: git waits for its output to be taken
    // before it reads on
    let out = thread::scope(|scope| {
        if let (Some(mut pipe), Some(data)) = (stdin, input) {
            scope.spawn(move || util::best_effort(pipe.write_all(data)));
        }
        child.wait_with_output()
    })?;
    if !out.status.success() {
        return Err(Error(format!("git {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim())));
    }
    Ok(out.stdout)
}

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
    let listed = git_bytes(cwd.unwrap_or(top), &args, None)?;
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
    let attrs = split0(&git_bytes(top, &["check-attr", "-z", "--stdin", "filter"], Some(&input))?);
    // path, attribute, value
    let zippy = attrs.as_chunks::<3>().0.iter().filter(|[_, _, value]| value == "zippy").map(|[path, _, _]| path);
    let by_path: HashMap<&str, &String> = staged.iter().map(|(path, oid)| (path.as_str(), oid)).collect();
    // A file that is the index's pointer has the pointer's size. Only when
    // both sizes are known and differ is the file left unopened.
    let repo = filter_process::discover().or_else(|_| Ok::<_, Error>(git2::Repository::open(top)?)).ok();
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
            use std::io::Read as _;
            let mut head = [0_u8; 13];
            if file.read_exact(&mut head).is_ok() && &head == b"ZIPPY-POINTER" {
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
    lines.extend(paths.iter().take(limit).map(|path| format!("    {}", util::quote(path))));
    if paths.len() > limit {
        lines.push(format!("    ... and {} more", paths.len() - limit));
    }
    lines.push("  Restore them (only these files; your other changes are kept): git zippy checkout".into());
    lines
}

/// Of the NUL-separated repository paths in `listed`, those whose `filter`
/// attribute is zippy.
pub fn with_zippy_filter(repo: &Path, listed: &[u8]) -> Result<Vec<OsString>> {
    let said = git_bytes(repo, &["check-attr", "-z", "--stdin", "filter"], Some(listed))?;
    // path NUL attribute NUL value NUL
    let fields: Vec<&[u8]> = said.split(|byte| *byte == 0).collect();
    let zippy = fields.as_chunks::<3>().0.iter().filter(|[_, _, value]| *value == b"zippy");
    Ok(zippy.map(|[path, _, _]| util::os_from_bytes(path)).collect())
}

#[cfg(test)]
mod tests;
