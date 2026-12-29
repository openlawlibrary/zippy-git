//! Image parts in the local Git LFS store; only the network
//! goes through git-lfs (`git lfs smudge`).

use std::collections::{BTreeSet, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

use crate::util::{Error, Result, sha256_hex};
use crate::{debug, info, warning};

pub const POINTER_VERSION: &[u8] = b"version https://git-lfs.github.com/spec/v1\n";
pub const MAX_POINTER_SIZE: usize = 1024;
pub const ATTRIBUTE: &str = "zippy-lfs";
pub const DEFAULT_EXTENSIONS: [&str; 3] = ["jpg", "jpeg", "png"];
const FETCH_WORKERS: usize = 8;

pub fn make_pointer(oid: &str, size: u64) -> Vec<u8> {
    let mut v = POINTER_VERSION.to_vec();
    v.extend_from_slice(format!("oid sha256:{oid}\nsize {size}\n").as_bytes());
    v
}

/// (oid, size) when `data` is an LFS pointer.
pub fn parse_pointer(data: &[u8]) -> Option<(String, u64)> {
    if data.len() > MAX_POINTER_SIZE || !data.starts_with(POINTER_VERSION) {
        return None;
    }
    let (mut oid, mut size) = (None, None);
    for line in data[POINTER_VERSION.len()..].split(|b| b"\r\n".contains(b)) {
        if let Some(h) = line.strip_prefix(b"oid sha256:")
            && h.len() == 64
            && h.iter().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
        {
            oid = Some(String::from_utf8_lossy(h).into_owned());
            continue;
        }
        if let Some(n) = line.strip_prefix(b"size ")
            && !n.is_empty()
            && n.iter().all(|c| c.is_ascii_digit())
        {
            // Python's int() has no upper bound; a size past u64 cannot be real.
            size = std::str::from_utf8(n).ok().and_then(|s| s.parse::<u64>().ok()).or(Some(u64::MAX));
        }
    }
    Some((oid?, size?))
}

/// Where git-lfs keeps its files here: lfs.storage, from the git folder unless
/// it is absolute (git-lfs takes a `~` as an ordinary name, so this does too).
pub fn lfs_dir(repo: &git2::Repository) -> PathBuf {
    let storage = repo.config().ok().and_then(|c| c.get_string("lfs.storage").ok()).filter(|s| !s.is_empty());
    repo.commondir().join(storage.as_deref().unwrap_or("lfs"))
}

pub fn object_path(repo: &git2::Repository, oid: &str) -> PathBuf {
    lfs_dir(repo).join("objects").join(&oid[0..2]).join(&oid[2..4]).join(oid)
}

/// Put `data` in the local LFS store and return its pointer.
pub fn store(repo: &git2::Repository, data: &[u8]) -> Result<Vec<u8>> {
    let oid = sha256_hex(data);
    let dest = object_path(repo, &oid);
    let ok = std::fs::metadata(&dest).map(|m| m.is_file() && m.len() == data.len() as u64).unwrap_or(false);
    if !ok {
        std::fs::create_dir_all(dest.parent().unwrap())?;
        let tmpdir = lfs_dir(repo).join("tmp");
        std::fs::create_dir_all(&tmpdir)?;
        let tmp = tmpdir.join(format!("zippy-{}-{}", std::process::id(), &oid[..16]));
        if let Err(e) = std::fs::write(&tmp, data).and_then(|_| std::fs::rename(&tmp, &dest)) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        debug!("LFS: stored {oid} ({} bytes)", data.len());
    }
    Ok(make_pointer(&oid, data.len() as u64))
}

/// Part extensions this document sends to LFS, from its zippy-lfs attribute.
pub fn extensions_for(repo: &git2::Repository, doc_path: &str) -> BTreeSet<String> {
    let v = match repo.get_attr(Path::new(doc_path), ATTRIBUTE, git2::AttrCheckFlags::FILE_THEN_INDEX) {
        Ok(v) => v,
        Err(e) => {
            warning!("LFS: cannot read attribute {ATTRIBUTE} for {doc_path}: {}", e.message());
            return BTreeSet::new();
        }
    };
    match git2::AttrValue::from_string(v) {
        git2::AttrValue::True => DEFAULT_EXTENSIONS.iter().map(|s| s.to_string()).collect(),
        git2::AttrValue::String(s) => s
            .split(',')
            .map(|e| e.trim())
            .filter(|e| !e.is_empty())
            .map(|e| e.to_lowercase().trim_start_matches('.').to_string())
            .collect(),
        _ => BTreeSet::new(),
    }
}

pub fn ext_of(name: &str) -> String {
    match name.rfind('.') {
        Some(i) => name[i + 1..].to_lowercase(),
        None => String::new(),
    }
}

/// The bytes to store in the parts tree for one part: the part itself, or
/// an LFS pointer to it.
pub fn blob_for_part(
    repo: &git2::Repository,
    part_name: &str,
    data: &[u8],
    exts: &BTreeSet<String>,
) -> Result<Option<Vec<u8>>> {
    if data.is_empty() {
        return Ok(None);
    }
    if exts.contains(&ext_of(part_name)) {
        return store(repo, data).map(Some);
    }
    if parse_pointer(data).is_some() {
        warning!("LFS: part {part_name} looks like an LFS pointer; storing it in LFS so smudge cannot misread it");
        return store(repo, data).map(Some);
    }
    Ok(None)
}

fn read_local(repo: &git2::Repository, oid: &str, size: u64) -> Option<Vec<u8>> {
    let p = object_path(repo, oid);
    let m = std::fs::metadata(&p).ok()?;
    if !m.is_file() || m.len() != size {
        return None;
    }
    let data = std::fs::read(&p).ok()?;
    if sha256_hex(&data) != oid {
        warning!("LFS: local object {oid} is corrupt; fetching it again");
        return None;
    }
    Some(data)
}

/// git-lfs names the URL it could not reach, and a URL can hold a user name
/// and a token: `scheme://user:token@host` is shown as `scheme://host`. The
/// text goes to the report and to the log in the working tree.
pub fn without_credentials(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("://") {
        out.push_str(&rest[..i + 3]);
        rest = &rest[i + 3..];
        let end = rest.find(|c: char| c.is_whitespace() || c == '/' || c == '"' || c == '\'').unwrap_or(rest.len());
        if let Some(at) = rest[..end].rfind('@') {
            rest = &rest[at + 1..];
        }
        // a signed URL carries its token after `?` (and a fragment can too)
        let stop = rest.find(|c: char| c.is_whitespace() || c == '"' || c == '\'').unwrap_or(rest.len());
        if let Some(cut) = rest[..stop].find(['?', '#']) {
            out.push_str(&rest[..cut]);
            out.push_str("?...");
            rest = &rest[stop..];
        }
    }
    out.push_str(rest);
    out
}

/// Starts the message for an LFS server that git-lfs has no login for;
/// `smudge::failure_report` adds what to do about it.
pub const NO_LOGIN: &str = "git-lfs has no login for the LFS server";

/// What this git command knows about the LFS server's login.
enum Login {
    Unknown,
    /// a fetch got an answer other than "no login"
    Asked,
    /// the message every later fetch gets
    Missing(String),
}

static LOGIN: Mutex<Login> = Mutex::new(Login::Unknown);

/// The first object of a git command is fetched alone. If git-lfs has no
/// login, no other object is asked for: each would fail the same way, or
/// prompt for a user name at the same time as the others.
fn fetch(workdir: &Path, oid: &str, size: u64) -> Result<Vec<u8>> {
    let mut login = LOGIN.lock().unwrap_or_else(|e| e.into_inner());
    match &*login {
        Login::Missing(e) => Err(Error(e.clone())),
        Login::Asked => {
            drop(login);
            let r = fetch_retrying(workdir, oid, size);
            if let Err(e) = &r
                && e.0.starts_with(NO_LOGIN)
            {
                *LOGIN.lock().unwrap_or_else(|e| e.into_inner()) = Login::Missing(e.0.clone());
            }
            r
        }
        Login::Unknown => {
            let r = fetch_retrying(workdir, oid, size);
            *login = match &r {
                Err(e) if e.0.starts_with(NO_LOGIN) => Login::Missing(e.0.clone()),
                _ => Login::Asked,
            };
            r
        }
    }
}

/// The error for a failed `git lfs smudge`, on one line. git-lfs prints
/// "Downloading ..." first and the reason later, behind the object's name.
fn smudge_error(oid: &str, stderr: &str) -> String {
    let text = without_credentials(stderr.trim());
    let named = format!("({oid}): ");
    let reason = match text.lines().find_map(|l| l.split_once(named.as_str())) {
        Some((_, r)) => r.trim().to_string(),
        // git-lfs failed before it asked for the object: all it said
        None => text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with("Downloading "))
            .collect::<Vec<_>>()
            .join(" "),
    };
    let reason = if reason.is_empty() { "git-lfs gave no reason" } else { &reason };
    let reason = reason.strip_prefix("batch response: ").unwrap_or(reason);
    if (reason.contains("Git credentials for ") && reason.contains("not found"))
        || reason.contains("Authentication required")
    {
        return format!("{NO_LOGIN} ({})", reason.trim_end_matches('.'));
    }
    format!("git lfs smudge failed for {oid}: {reason}")
}

/// Several git-lfs processes run at once, and git-lfs writes to .git/config
/// (the access mode it found for the server). On Windows a process reading
/// the file at that moment is refused ("Permission denied ... error
/// processing config file"): that fetch is tried again.
fn fetch_retrying(workdir: &Path, oid: &str, size: u64) -> Result<Vec<u8>> {
    let mut tries = 0;
    loop {
        match fetch_once(workdir, oid, size) {
            Err(e) if tries < 4 && e.0.contains("config") && e.0.contains("Permission denied") => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(100 * tries));
            }
            r => return r,
        }
    }
}

fn fetch_once(workdir: &Path, oid: &str, size: u64) -> Result<Vec<u8>> {
    let mut child = Command::new("git")
        .args(["lfs", "smudge"])
        .current_dir(workdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error(format!("git lfs smudge failed for {oid}: {e}")))?;
    let ptr = make_pointer(oid, size);
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&ptr);
    });
    // stderr is read while stdout is: a git-lfs that fills the stderr pipe
    // first would otherwise wait for a reader for ever. 64 KiB are kept.
    let mut se = child.stderr.take().unwrap();
    let errors = std::thread::spawn(move || {
        use std::io::Read;
        let mut kept = Vec::new();
        let _ = (&mut se).take(64 << 10).read_to_end(&mut kept);
        let _ = std::io::copy(&mut se, &mut std::io::sink());
        kept
    });
    // no more than the pointer's size is taken from git-lfs: the size is
    // what the caller budgeted
    let mut stdout = Vec::new();
    {
        use std::io::Read;
        let mut so = child.stdout.take().unwrap();
        let _ = (&mut so).take(size.saturating_add(1)).read_to_end(&mut stdout);
        // a longer answer is drained, so git-lfs is not left blocked on the pipe
        let _ = std::io::copy(&mut so, &mut std::io::sink());
    }
    let mut out = child.wait_with_output()?;
    out.stdout = stdout;
    out.stderr = errors.join().unwrap_or_default();
    let _ = writer.join();
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        debug!("LFS: git lfs smudge failed for {oid}: {}", without_credentials(stderr.trim()));
        return Err(Error(smudge_error(oid, &stderr)));
    }
    if out.stdout.len() as u64 != size || sha256_hex(&out.stdout) != oid {
        let hint = if std::env::var_os("GIT_LFS_SKIP_SMUDGE").is_some() {
            " (GIT_LFS_SKIP_SMUDGE is set, so git-lfs returned the pointer instead of the content)"
        } else {
            ""
        };
        return Err(Error(format!("LFS object {oid} could not be fetched{hint}")));
    }
    Ok(out.stdout)
}

/// Content for every oid in `wanted`; only missing objects are fetched,
/// several at a time.
pub fn resolve_all(repo: &git2::Repository, wanted: &[(String, u64)]) -> Result<HashMap<String, Vec<u8>>> {
    let mut out = HashMap::new();
    let mut missing = Vec::new();
    for (oid, size) in wanted {
        match read_local(repo, oid, *size) {
            Some(d) => {
                out.insert(oid.clone(), d);
            }
            None => missing.push((oid.clone(), *size)),
        }
    }
    if !missing.is_empty() {
        info!("LFS: {} parts local, fetching {}", out.len(), missing.len());
        let workdir = repo.workdir().map(|p| p.to_path_buf()).unwrap_or_else(|| repo.commondir().to_path_buf());
        // one object that cannot be had fails the document: the rest are
        // not asked for (a pointer can name a hundred thousand)
        let failed = std::sync::atomic::AtomicBool::new(false);
        let results = crate::preflate::parallel_n(missing.len(), FETCH_WORKERS, |i| {
            if failed.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(crate::util::Error("not fetched: another LFS object of this document failed".into()));
            }
            let r = fetch(&workdir, &missing[i].0, missing[i].1);
            if r.is_err() {
                failed.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            r
        });
        // the first failure in order may be one that was skipped: report a real one
        if let Some(Err(e)) = results.iter().find(|r| r.as_ref().is_err_and(|e| !e.0.starts_with("not fetched:"))) {
            return Err(crate::util::Error(e.0.clone()));
        }
        for ((oid, _), r) in missing.into_iter().zip(results) {
            out.insert(oid, r?);
        }
    } else {
        info!("LFS: all {} parts local", out.len());
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
