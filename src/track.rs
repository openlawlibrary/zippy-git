//! `git zippy track`, `untrack` and `checkout`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::util::{Error, Result};

pub const ATTRS: &str = "filter=zippy merge=binary -text";
const IGNORE_HEADER: &str = "# Office lock files (added by git zippy track)";
const IGNORE_LINES: [&str; 2] = ["~$*", ".~lock.*#"];
const REQUIRED: [&str; 2] = ["merge=binary", "-text"];

pub fn escape(pattern: &str) -> String {
    let p = pattern.replace(' ', "[[:space:]]");
    if p.starts_with('#') { format!("\\{p}") } else { p }
}

/// A text file as git reads it: lines end in \n (or \r\n), and bytes that
/// are not UTF-8 are part of a line like any other.
struct Lines {
    lines: Vec<Vec<u8>>,
    crlf: bool,
    existed: bool,
}

impl Lines {
    /// A missing file is an empty one; a file that cannot be read is an
    /// error, never an empty file (writing it back would wipe it).
    fn read(path: &Path) -> Result<Lines> {
        regular_or_absent(path)?;
        let data = match std::fs::read(path) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Lines { lines: Vec::new(), crlf: false, existed: false });
            }
            Err(e) => return Err(Error(format!("cannot read {}: {e}", path.display()))),
        };
        let crlf = data.windows(2).any(|w| w == b"\r\n");
        let mut lines: Vec<Vec<u8>> = data
            .split(|&b| b == b'\n')
            .map(|l| l.strip_suffix(b"\r").unwrap_or(l).to_vec())
            .collect();
        if lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        Ok(Lines { lines, crlf, existed: true })
    }
    fn text(&self, i: usize) -> String {
        String::from_utf8_lossy(&self.lines[i]).into_owned()
    }
    fn texts(&self) -> Vec<String> {
        (0..self.lines.len()).map(|i| self.text(i)).collect()
    }
    fn write(&self, path: &Path) -> Result<()> {
        let eol: &[u8] = if self.crlf { b"\r\n" } else { b"\n" };
        let mut out = Vec::new();
        for l in &self.lines {
            out.extend_from_slice(l);
            out.extend_from_slice(eol);
        }
        regular_or_absent(path)?;
        std::fs::write(path, out).map_err(|e| Error(format!("cannot write {}: {e}", path.display())))
    }
}

/// .gitattributes and .gitignore come with the repository, and a commit can
/// make either a symbolic link to any file of the user's. git itself does
/// not follow such a link; neither does track.
fn regular_or_absent(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if !m.file_type().is_file() => Err(Error(format!(
            "{} is a symbolic link or not a regular file; git zippy does not read or change it",
            path.display()
        ))),
        _ => Ok(()),
    }
}

fn pattern_of(line: &str) -> Option<String> {
    let s = line.trim();
    if s.is_empty() || s.starts_with('#') { None } else { s.split_whitespace().next().map(str::to_string) }
}

pub fn zippy_lines(repo_dir: &Path) -> Vec<(String, String)> {
    Lines::read(&repo_dir.join(".gitattributes"))
        .map(|l| l.texts())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|l| {
            let p = pattern_of(&l)?;
            if l.split_whitespace().any(|t| t == "filter=zippy") { Some((p, l)) } else { None }
        })
        .collect()
}

/// The attribute a token of a .gitattributes line sets: `name`, `-name`,
/// `!name` or `name=value`.
fn attr_name(token: &str) -> &str {
    let t = token.strip_prefix(['-', '!']).unwrap_or(token);
    t.split('=').next().unwrap_or(t)
}

/// The attributes zippy's line decides; every other one on a line is kept.
const OWNED: [&str; 4] = ["filter", "merge", "text", "zippy-lfs"];

pub fn problems(line: &str) -> Vec<&'static str> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    REQUIRED.iter().copied().filter(|a| !tokens.contains(a)).collect()
}

pub fn track(repo_dir: &Path, patterns: &[String], lfs: Option<&str>) -> Result<Vec<String>> {
    let path = repo_dir.join(".gitattributes");
    let mut file = Lines::read(&path)?;
    let before = file.lines.clone();
    let mut report = Vec::new();
    for pattern in patterns {
        let esc = escape(pattern);
        let base = format!("{esc} {ATTRS}") + &lfs.map(|l| format!(" zippy-lfs={l}")).unwrap_or_default();
        let idx: Vec<usize> =
            (0..file.lines.len()).filter(|&i| pattern_of(&file.text(i)).as_deref() == Some(&esc)).collect();
        if idx.is_empty() {
            file.lines.push(base.into_bytes());
            report.push(format!("Tracking \"{pattern}\""));
            continue;
        }
        // One line per pattern: ours, plus every attribute the old line(s)
        // set that is not zippy's to decide (diff=..., eol=..., linguist-...).
        let old = file.text(idx[0]);
        let mut others: Vec<String> = Vec::new();
        for &i in &idx {
            for t in file.text(i).split_whitespace().skip(1) {
                if !OWNED.contains(&attr_name(t)) {
                    others.retain(|o| attr_name(o) != attr_name(t));
                    others.push(t.to_string());
                }
            }
        }
        let new = if others.is_empty() { base } else { format!("{base} {}", others.join(" ")) };
        let was_zippy = old.split_whitespace().any(|t| t == "filter=zippy");
        let had_lfs = idx.iter().any(|&i| file.text(i).split_whitespace().any(|t| attr_name(t) == "zippy-lfs"));
        for &i in idx[1..].iter().rev() {
            file.lines.remove(i);
        }
        if old.trim() == new && idx.len() == 1 {
            report.push(format!("\"{pattern}\" already tracked"));
            continue;
        }
        file.lines[idx[0]] = new.into_bytes();
        if was_zippy {
            report.push(format!("Updated \"{pattern}\"   (was: {})", old.trim()));
        } else {
            report.push(format!("Tracking \"{pattern}\" - replaced: {}", old.trim()));
        }
        if had_lfs && lfs.is_none() {
            report.push(format!(
                "  \"{pattern}\": zippy-lfs removed, parts no longer go to LFS (to keep it, run track with --lfs or --lfs=EXT,...)"
            ));
        }
    }
    if file.lines != before || !file.existed {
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

fn ignore_lock_files(repo_dir: &Path) -> Result<Vec<String>> {
    let path = repo_dir.join(".gitignore");
    let mut file = Lines::read(&path)?;
    let texts = file.texts();
    let missing: Vec<&str> = IGNORE_LINES.iter().copied().filter(|p| !texts.iter().any(|l| l.trim() == *p)).collect();
    if missing.is_empty() {
        return Ok(Vec::new());
    }
    if texts.last().is_some_and(|l| !l.trim().is_empty()) {
        file.lines.push(Vec::new());
    }
    if !texts.iter().any(|l| l == IGNORE_HEADER) {
        file.lines.push(IGNORE_HEADER.into());
    }
    file.lines.extend(missing.iter().map(|s| s.as_bytes().to_vec()));
    file.write(&path)?;
    Ok(vec![format!(
        "Ignoring office lock files in .gitignore: {} (commit it: git add .gitignore)",
        missing.join(" ")
    )])
}

pub fn untrack(repo_dir: &Path, patterns: &[String]) -> Result<Vec<String>> {
    let path = repo_dir.join(".gitattributes");
    let mut file = Lines::read(&path)?;
    let mut report = Vec::new();
    let mut changed = false;
    for pattern in patterns {
        let esc = escape(pattern);
        let n = file.lines.len();
        let texts = file.texts();
        let mut i = 0;
        file.lines.retain(|_| {
            let l = &texts[i];
            i += 1;
            !(pattern_of(l).as_deref() == Some(&esc) && l.split_whitespace().any(|t| t == "filter=zippy"))
        });
        report.push(if file.lines.len() < n {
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

pub fn parse_args(args: &[String]) -> Result<(Vec<String>, Option<String>)> {
    let mut patterns = Vec::new();
    let mut lfs = None;
    for a in args {
        if a == "--lfs" {
            lfs = Some(crate::lfs::DEFAULT_EXTENSIONS.join(","));
        } else if let Some(v) = a.strip_prefix("--lfs=") {
            let l: Vec<String> = v
                .split(',')
                .map(|e| e.trim())
                .filter(|e| !e.is_empty())
                .map(|e| e.trim_start_matches('.').to_lowercase())
                .collect();
            lfs = if l.is_empty() { None } else { Some(l.join(",")) };
        } else if a == "--no-lfs" {
            lfs = None;
        } else if a.starts_with('-') {
            return Err(Error(format!("unknown option {a}")));
        } else {
            patterns.push(a.clone());
        }
    }
    Ok((patterns, lfs))
}

// --- git zippy checkout ----------------------------------------------------------

fn git_bytes(cwd: &Path, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>> {
    let mut c = Command::new("git");
    c.args(args).current_dir(cwd).stdout(Stdio::piped()).stderr(Stdio::piped());
    c.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() });
    let mut child = c.spawn()?;
    let writer = input.map(|i| {
        let mut stdin = child.stdin.take().unwrap();
        let data = i.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&data);
        })
    });
    let out = child.wait_with_output()?;
    if let Some(w) = writer {
        let _ = w.join();
    }
    if !out.status.success() {
        return Err(Error(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(out.stdout)
}

fn split0(b: &[u8]) -> Vec<String> {
    b.split(|&c| c == 0).filter(|p| !p.is_empty()).map(|p| String::from_utf8_lossy(p).into_owned()).collect()
}

/// Sizes of files as their folder lists them, without opening one: on
/// Windows the first open of a file written a moment ago can take 16 ms,
/// which is minutes after a checkout of 20,000 documents.
#[derive(Default)]
struct Sizes {
    folders: std::collections::HashMap<PathBuf, std::collections::HashMap<std::ffi::OsString, u64>>,
}

impl Sizes {
    /// None when the listing does not say: a missing file, a link, or a name
    /// the file system spells differently.
    fn of(&mut self, file: &Path) -> Option<u64> {
        let folder = file.parent()?;
        if !self.folders.contains_key(folder) {
            let listed = std::fs::read_dir(folder)
                .map(|d| {
                    d.flatten()
                        .filter_map(|e| {
                            // the entry's own data; for a link not its target's
                            let m = e.metadata().ok()?;
                            m.is_file().then(|| (e.file_name(), m.len()))
                        })
                        .collect()
                })
                .unwrap_or_default();
            self.folders.insert(folder.to_path_buf(), listed);
        }
        self.folders[folder].get(file.file_name()?).copied()
    }
}

/// Paths (from the top) of zippy files whose working copy is the index's
/// pointer, byte for byte.
pub fn pointer_files(top: &Path, pathspecs: &[String], cwd: Option<&Path>) -> Result<Vec<String>> {
    let mut args = vec!["ls-files", "-s", "-z", "--full-name", "--"];
    args.extend(pathspecs.iter().map(|s| s.as_str()));
    let out = git_bytes(cwd.unwrap_or(top), &args, None)?;
    let mut staged: Vec<(String, String)> = Vec::new();
    for rec in split0(&out) {
        let Some((info, path)) = rec.split_once('\t') else { continue };
        let f: Vec<&str> = info.split_whitespace().collect();
        if f.len() == 3 && f[2] == "0" && (f[0] == "100644" || f[0] == "100755") {
            staged.push((path.to_string(), f[1].to_string()));
        }
    }
    if staged.is_empty() {
        return Ok(Vec::new());
    }
    let mut input = Vec::new();
    for (p, _) in &staged {
        input.extend_from_slice(p.as_bytes());
        input.push(0);
    }
    let attrs = split0(&git_bytes(top, &["check-attr", "-z", "--stdin", "filter"], Some(&input))?);
    let zippy: Vec<&String> = attrs.chunks(3).filter(|c| c.len() == 3 && c[2] == "zippy").map(|c| &c[0]).collect();
    let by_path: std::collections::HashMap<&str, &String> = staged.iter().map(|(p, o)| (p.as_str(), o)).collect();
    // A file that is the index's pointer has the pointer's size. Only when
    // both sizes are known and differ is the file left unopened.
    let repo = crate::filter_process::discover().or_else(|_| Ok::<_, Error>(git2::Repository::open(top)?)).ok();
    let odb = repo.as_ref().and_then(|r| r.odb().ok());
    let pointer_size = |path: &str| {
        let oid = git2::Oid::from_str(by_path.get(path)?).ok()?;
        Some(odb.as_ref()?.read_header(oid).ok()?.0 as u64)
    };
    let mut sizes = Sizes::default();
    let mut candidates = Vec::new();
    for path in zippy {
        if let (Some(here), Some(pointer)) = (sizes.of(&top.join(path)), pointer_size(path))
            && here != pointer
        {
            continue;
        }
        if let Ok(mut f) = std::fs::File::open(top.join(path)) {
            use std::io::Read;
            let mut head = [0u8; 13];
            if f.read_exact(&mut head).is_ok() && &head == b"ZIPPY-POINTER" {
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
    for p in candidates {
        let Ok(data) = std::fs::read(top.join(&p)) else { continue };
        let oid = git2::Oid::hash_object(git2::ObjectType::Blob, &data)?.to_string();
        if by_path.get(p.as_str()).is_some_and(|so| **so == oid) {
            out.push(p);
        }
    }
    Ok(out)
}

/// Delete `paths` and check them out again (smudge runs).
pub fn checkout(top: &Path, paths: &[String]) -> Result<i32> {
    for p in paths {
        let _ = std::fs::remove_file(top.join(p));
    }
    let mut child = Command::new("git")
        .args(["--literal-pathspecs", "checkout", "--pathspec-from-file=-", "--pathspec-file-nul"])
        .env(crate::container::FETCH_NOW_ENV, "1")
        .current_dir(top)
        .stdin(Stdio::piped())
        .spawn()?;
    let mut input = Vec::new();
    for p in paths {
        input.extend_from_slice(p.as_bytes());
        input.push(0);
    }
    child.stdin.take().unwrap().write_all(&input)?;
    Ok(child.wait()?.code().unwrap_or(1))
}

pub fn report(paths: &[String]) -> Vec<String> {
    let limit = 10;
    let mut lines = vec![format!(
        "{} file(s) here still hold pointer text instead of the document (a rebuild failed, or checked out before zippy was installed):",
        paths.len()
    )];
    lines.extend(paths.iter().take(limit).map(|p| format!("    {}", crate::util::q(p))));
    if paths.len() > limit {
        lines.push(format!("    ... and {} more", paths.len() - limit));
    }
    lines.push("  Restore them (only these files; your other changes are kept): git zippy checkout".into());
    lines
}

/// Of the NUL-separated repository paths in `listed`, those whose `filter`
/// attribute is zippy.
pub fn with_zippy_filter(repo: &Path, listed: &[u8]) -> Vec<std::ffi::OsString> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut out = Vec::new();
    if listed.is_empty() {
        return out;
    }
    let Ok(mut child) = Command::new("git")
        .args(["check-attr", "-z", "--stdin", "filter"])
        .current_dir(repo)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
    else {
        return out;
    };
    let mut stdin = child.stdin.take().unwrap();
    let input = listed.to_vec();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let Ok(res) = child.wait_with_output() else { return out };
    let _ = writer.join();
    // path NUL attribute NUL value NUL
    let fields: Vec<&[u8]> = res.stdout.split(|b| *b == 0).collect();
    for rec in fields.chunks(3) {
        if rec.len() == 3 && rec[2] == b"zippy" {
            out.push(crate::util::os_from_bytes(rec[0]));
        }
    }
    out
}

#[cfg(test)]
mod size_tests {
    use super::Sizes;

    #[test]
    fn sizes_come_from_the_listing_and_doubt_gives_none() {
        let d = std::env::temp_dir().join(format!("zippy-sizes-{}", std::process::id()));
        std::fs::create_dir_all(d.join("folder.docx")).unwrap();
        std::fs::write(d.join("a b.docx"), b"12345").unwrap();
        std::fs::write(d.join("empty.docx"), b"").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("a b.docx", d.join("link.docx")).unwrap();
        let mut s = Sizes::default();
        assert_eq!(s.of(&d.join("a b.docx")), Some(5));
        assert_eq!(s.of(&d.join("empty.docx")), Some(0));
        for unknown in ["link.docx", "missing.docx", "folder.docx", "no/such.docx"] {
            assert_eq!(s.of(&d.join(unknown)), None, "{unknown}");
        }
        std::fs::remove_dir_all(&d).unwrap();
    }
}
