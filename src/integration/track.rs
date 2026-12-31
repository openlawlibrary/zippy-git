//! `git zippy track` and `untrack`: the lines of .gitattributes.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use crate::git;
use crate::storage::lfs;
use crate::util::{Error, Result};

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
    /// Whether the lines end in CR LF; they are written back the same way.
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
            Err(err) => return Err(Error::new(format!("cannot read {}: {err}", path.display()))),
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
        fs::write(path, out).map_err(|err| Error::new(format!("cannot write {}: {err}", path.display())))
    }
}

/// .gitattributes and .gitignore come with the repository, and a commit can
/// make either a symbolic link to any file of the user's. git itself does
/// not follow such a link; neither does track.
fn regular_or_absent(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() => Err(Error::new(format!(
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
        let n = git::run(&["ls-files", "-z", "--", pattern], Some(repo_dir)).1.split_terminator('\0').count();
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

/// The extensions as `zippy-lfs=` holds them; None when no usable one is given.
pub fn lfs_value(extensions: &[String]) -> Option<String> {
    let list: Vec<String> = extensions
        .iter()
        .map(|extension| extension.trim().trim_start_matches('.').to_lowercase())
        .filter(|extension| !extension.is_empty())
        .collect();
    (!list.is_empty()).then(|| list.join(","))
}
