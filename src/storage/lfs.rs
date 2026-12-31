//! Image parts in the local Git LFS store; only the network
//! goes through git-lfs (`git lfs smudge`).

use std::collections::{BTreeSet, HashMap};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{self, AtomicBool};
use std::time::Duration;
use std::{env, fs, str, thread};

use crate::num::to_u64;
use crate::threads;
use crate::util::{self, Error, ErrorKind, Result, sha256_hex};
use crate::{debug, info, warning};

/// The first line of every LFS pointer.
pub const POINTER_VERSION: &[u8] = b"version https://git-lfs.github.com/spec/v1\n";
/// Longer data is never an LFS pointer.
pub const MAX_POINTER_SIZE: usize = 1024;
/// The git attribute that says which parts of a document go to LFS.
pub const ATTRIBUTE: &str = "zippy-lfs";
/// The parts that go to LFS when the attribute is set without a list.
pub const DEFAULT_EXTENSIONS: [&str; 3] = ["jpg", "jpeg", "png"];
/// How many objects of one document are fetched at the same time.
const FETCH_WORKERS: usize = 8;

/// The LFS pointer to an object of `size` bytes with the sha256 `oid`.
pub fn make_pointer(oid: &str, size: u64) -> Vec<u8> {
    let mut bytes = POINTER_VERSION.to_vec();
    bytes.extend_from_slice(format!("oid sha256:{oid}\nsize {size}\n").as_bytes());
    bytes
}

/// (oid, size) when `data` is an LFS pointer.
pub fn parse_pointer(data: &[u8]) -> Option<(String, u64)> {
    if data.len() > MAX_POINTER_SIZE {
        return None;
    }
    let fields = data.strip_prefix(POINTER_VERSION)?;
    let (mut oid, mut size) = (None, None);
    for line in fields.split(|byte| b"\r\n".contains(byte)) {
        if let Some(bytes) = line.strip_prefix(b"oid sha256:")
            && bytes.len() == 64
            && bytes.iter().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte))
        {
            oid = Some(String::from_utf8_lossy(bytes).into_owned());
            continue;
        }
        if let Some(n) = line.strip_prefix(b"size ")
            && !n.is_empty()
            && n.iter().all(u8::is_ascii_digit)
        {
            // a size past u64 cannot be real; the largest number stands for it
            size = str::from_utf8(n).ok().and_then(|text| text.parse::<u64>().ok()).or(Some(u64::MAX));
        }
    }
    Some((oid?, size?))
}

/// Where git-lfs keeps its files here: lfs.storage, from the git folder unless
/// it is absolute (git-lfs takes a `~` as an ordinary name, so this does too).
pub fn lfs_dir(repo: &git2::Repository) -> PathBuf {
    let storage =
        repo.config().ok().and_then(|config| config.get_string("lfs.storage").ok()).filter(|text| !text.is_empty());
    repo.commondir().join(storage.as_deref().unwrap_or("lfs"))
}

/// The folder of an object in the local LFS store: two levels, named by the
/// first two pairs of digits of its sha256.
fn object_dir(repo: &git2::Repository, oid: &str) -> PathBuf {
    let (first, rest) = oid.split_at(2);
    let (second, _) = rest.split_at(2);
    lfs_dir(repo).join("objects").join(first).join(second)
}

/// The file of an object in the local LFS store.
pub fn object_path(repo: &git2::Repository, oid: &str) -> PathBuf {
    object_dir(repo, oid).join(oid)
}

/// Put `data` in the local LFS store and return its pointer.
pub fn store(repo: &git2::Repository, data: &[u8]) -> Result<Vec<u8>> {
    let oid = sha256_hex(data);
    let dest = object_path(repo, &oid);
    let ok = fs::metadata(&dest).is_ok_and(|meta| meta.is_file() && meta.len() == to_u64(data.len()));
    if !ok {
        fs::create_dir_all(object_dir(repo, &oid))?;
        let tmpdir = lfs_dir(repo).join("tmp");
        fs::create_dir_all(&tmpdir)?;
        let tmp = tmpdir.join(format!("zippy-{}-{oid:.16}", process::id()));
        if let Err(err) = fs::write(&tmp, data).and_then(|()| fs::rename(&tmp, &dest)) {
            util::best_effort(fs::remove_file(&tmp));
            return Err(err.into());
        }
        debug!("LFS: stored {oid} ({} bytes)", data.len());
    }
    Ok(make_pointer(&oid, to_u64(data.len())))
}

/// Part extensions this document sends to LFS, from its zippy-lfs attribute.
pub fn extensions_for(repo: &git2::Repository, doc_path: &str) -> BTreeSet<String> {
    let value = match repo.get_attr(Path::new(doc_path), ATTRIBUTE, git2::AttrCheckFlags::FILE_THEN_INDEX) {
        Ok(value) => value,
        Err(err) => {
            warning!("LFS: cannot read attribute {ATTRIBUTE} for {doc_path}: {}", err.message());
            return BTreeSet::new();
        }
    };
    match git2::AttrValue::from_string(value) {
        git2::AttrValue::True => DEFAULT_EXTENSIONS.iter().map(ToString::to_string).collect(),
        git2::AttrValue::String(text) => text
            .split(',')
            .map(str::trim)
            .filter(|extension| !extension.is_empty())
            .map(|extension| extension.to_lowercase().trim_start_matches('.').to_owned())
            .collect(),
        git2::AttrValue::False | git2::AttrValue::Bytes(_) | git2::AttrValue::Unspecified => BTreeSet::new(),
    }
}

/// What follows the last dot of a part's name, in lower case; empty without a dot.
pub fn ext_of(name: &str) -> String {
    name.rsplit_once('.').map_or_else(String::new, |(_, extension)| extension.to_lowercase())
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

/// An object from the local LFS store, if it is there whole and undamaged.
fn read_local(repo: &git2::Repository, oid: &str, size: u64) -> Option<Vec<u8>> {
    let path = object_path(repo, oid);
    let meta = fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() != size {
        return None;
    }
    let data = fs::read(&path).ok()?;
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
    while let Some((before, after)) = rest.split_once("://") {
        out.push_str(before);
        out.push_str("://");
        rest = after;
        let end =
            rest.find(|ch: char| ch.is_whitespace() || ch == '/' || ch == '"' || ch == '\'').unwrap_or(rest.len());
        let (server, _) = rest.split_at(end);
        if let Some(at) = server.rfind('@') {
            rest = rest.split_at(at + 1).1;
        }
        // a signed URL carries its token after `?` (and a fragment can too)
        let stop = rest.find(|ch: char| ch.is_whitespace() || ch == '"' || ch == '\'').unwrap_or(rest.len());
        let (url, after_url) = rest.split_at(stop);
        if let Some((shown, _)) = url.split_once(['?', '#']) {
            out.push_str(shown);
            out.push_str("?...");
            rest = after_url;
        }
    }
    out.push_str(rest);
    out
}

/// What this git command knows about the LFS server's login.
enum Login {
    /// nothing was fetched yet
    Unknown,
    /// a fetch got an answer other than "no login"
    Asked,
    /// the error every later fetch gets
    Missing(Error),
}

/// What the fetches of this process have found out so far.
static LOGIN: Mutex<Login> = Mutex::new(Login::Unknown);

/// The first object of a git command is fetched alone. If git-lfs has no
/// login, no other object is asked for: each would fail the same way, or
/// prompt for a user name at the same time as the others.
fn fetch(workdir: &Path, oid: &str, size: u64) -> Result<Vec<u8>> {
    let mut login = util::lock(&LOGIN);
    match &*login {
        Login::Missing(err) => Err(err.clone()),
        Login::Asked => {
            drop(login);
            let result = fetch_retrying(workdir, oid, size);
            if let Err(err) = &result
                && err.kind == ErrorKind::NoLogin
            {
                *util::lock(&LOGIN) = Login::Missing(err.clone());
            }
            result
        }
        Login::Unknown => {
            let result = fetch_retrying(workdir, oid, size);
            *login = match &result {
                Err(err) if err.kind == ErrorKind::NoLogin => Login::Missing(err.clone()),
                _ => Login::Asked,
            };
            result
        }
    }
}

/// The error for a failed `git lfs smudge`, on one line. git-lfs prints
/// "Downloading ..." first and the reason later, behind the object's name.
fn smudge_error(oid: &str, stderr: &str) -> Error {
    let text = without_credentials(stderr.trim());
    let named = format!("({oid}): ");
    let reason = match text.lines().find_map(|line| line.split_once(named.as_str())) {
        Some((_, said)) => said.trim().to_owned(),
        // git-lfs failed before it asked for the object: all it said
        None => text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with("Downloading "))
            .collect::<Vec<_>>()
            .join(" "),
    };
    if reason.is_empty() {
        return Error::new(format!("git lfs smudge failed for {oid}: git-lfs gave no reason"));
    }
    let cause = reason.strip_prefix("batch response: ").unwrap_or(&reason);
    if (cause.contains("Git credentials for ") && cause.contains("not found"))
        || cause.contains("Authentication required")
    {
        return Error {
            message: format!("git-lfs has no login for the LFS server ({})", cause.trim_end_matches('.')),
            kind: ErrorKind::NoLogin,
        };
    }
    Error::new(format!("git lfs smudge failed for {oid}: {cause}"))
}

/// Several git-lfs processes run at once, and git-lfs writes to .git/config
/// (the access mode it found for the server). On Windows a process reading
/// the file at that moment is refused ("Permission denied ... error
/// processing config file"): that fetch is tried again.
fn fetch_retrying(workdir: &Path, oid: &str, size: u64) -> Result<Vec<u8>> {
    let mut tries = 0;
    loop {
        match fetch_once(workdir, oid, size) {
            Err(err) if tries < 4 && err.message.contains("config") && err.message.contains("Permission denied") => {
                tries += 1;
                thread::sleep(Duration::from_millis(100 * tries));
            }
            result => return result,
        }
    }
}

/// Gets one object through `git lfs smudge`, and checks its size and sha256.
#[expect(clippy::expect_used, reason = "The three pipes are asked for where the process is started, and taken once")]
fn fetch_once(workdir: &Path, oid: &str, size: u64) -> Result<Vec<u8>> {
    let mut child = Command::new("git")
        .args(["lfs", "smudge"])
        .current_dir(workdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| Error::new(format!("git lfs smudge failed for {oid}: {err}")))?;
    let ptr = make_pointer(oid, size);
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let writer = thread::spawn(move || {
        util::best_effort(stdin.write_all(&ptr));
    });
    // stderr is read while stdout is: a git-lfs that fills the stderr pipe
    // first would otherwise wait for a reader for ever. 64 KiB are kept.
    let mut stderr_pipe = child.stderr.take().expect("stderr is piped");
    let errors = thread::spawn(move || {
        let mut kept = Vec::new();
        util::best_effort((&mut stderr_pipe).take(64 << 10).read_to_end(&mut kept));
        util::best_effort(io::copy(&mut stderr_pipe, &mut io::sink()));
        kept
    });
    // no more than the pointer's size is taken from git-lfs: the size is
    // what the caller budgeted
    let mut stdout = Vec::new();
    {
        let mut stdout_pipe = child.stdout.take().expect("stdout is piped");
        util::best_effort((&mut stdout_pipe).take(size.saturating_add(1)).read_to_end(&mut stdout));
        // a longer answer is drained, so git-lfs is not left blocked on the pipe
        util::best_effort(io::copy(&mut stdout_pipe, &mut io::sink()));
    }
    let mut out = child.wait_with_output()?;
    out.stdout = stdout;
    out.stderr = errors.join().unwrap_or_default();
    util::best_effort(writer.join());
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        debug!("LFS: git lfs smudge failed for {oid}: {}", without_credentials(stderr.trim()));
        return Err(smudge_error(oid, &stderr));
    }
    if to_u64(out.stdout.len()) != size || sha256_hex(&out.stdout) != oid {
        let hint = if env::var_os("GIT_LFS_SKIP_SMUDGE").is_some() {
            " (GIT_LFS_SKIP_SMUDGE is set, so git-lfs returned the pointer instead of the content)"
        } else {
            ""
        };
        return Err(Error::new(format!("LFS object {oid} could not be fetched{hint}")));
    }
    Ok(out.stdout)
}

/// Content for every oid in `wanted`; only missing objects are fetched,
/// several at a time.
#[expect(clippy::indexing_slicing, reason = "`parallel_n` calls the job with 0 up to `missing.len()` only")]
pub fn resolve_all(repo: &git2::Repository, wanted: &[(String, u64)]) -> Result<HashMap<String, Vec<u8>>> {
    let mut out = HashMap::new();
    let mut missing = Vec::new();
    for (oid, size) in wanted {
        match read_local(repo, oid, *size) {
            Some(bytes) => {
                out.insert(oid.clone(), bytes);
            }
            None => missing.push((oid.clone(), *size)),
        }
    }
    if missing.is_empty() {
        info!("LFS: all {} parts local", out.len());
    } else {
        info!("LFS: {} parts local, fetching {}", out.len(), missing.len());
        let workdir = repo.workdir().map_or_else(|| repo.commondir().to_path_buf(), Path::to_path_buf);
        // one object that cannot be had fails the document: the rest are
        // not asked for (a pointer can name a hundred thousand)
        let failed = AtomicBool::new(false);
        let results = threads::parallel_n(missing.len(), FETCH_WORKERS, |i| {
            if failed.load(atomic::Ordering::Relaxed) {
                return Err(Error {
                    message: "not fetched: another LFS object of this document failed".into(),
                    kind: ErrorKind::Skipped,
                });
            }
            let (oid, size) = &missing[i];
            let result = fetch(&workdir, oid, *size);
            if result.is_err() {
                failed.store(true, atomic::Ordering::Relaxed);
            }
            result
        });
        // the first failure in order may be one that was skipped: report a real one
        if let Some(Err(err)) =
            results.iter().find(|result| result.as_ref().is_err_and(|err| err.kind != ErrorKind::Skipped))
        {
            return Err(err.clone());
        }
        for ((oid, _), result) in missing.into_iter().zip(results) {
            out.insert(oid, result?);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
