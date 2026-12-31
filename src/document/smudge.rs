//! A pointer becomes the original document again, or
//! nothing at all (the caller then writes the pointer text and reports it).

use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::{iter, str};

use git2::{Oid, Repository};

use crate::compression::breaks::Breaks;
use crate::compression::profiles::{self, Profile};
use crate::compression::zlib::crc32_of;
use crate::compression::{deduce, patch, preflate};
use crate::document::pointer::{self, Entry, Pointer};
use crate::document::ziplayout::{self, METHOD_DEFLATE, METHOD_STORE};
use crate::document::{reuse, verified};
use crate::git::MODE_TREE;
use crate::limits;
use crate::num::to_u64;
use crate::storage::{container, lfs};
use crate::text;
use crate::threads;
use crate::util::{self, Error, Result, sha256_hex};
use crate::{debug, info};

/// What a pointer's PROFILE line or an entry's profile= stands for.
#[derive(Clone, Copy)]
pub enum Prof {
    /// The document is stored whole; nothing is compressed.
    Original,
    /// No profile fits: each entry says itself how it was compressed.
    Fallback,
    /// One known compressor with its settings.
    Named(Profile),
}

/// The profile a PROFILE line or profile= gives: the description of a
/// compressor. No search.
pub fn profile_for(text: &str) -> Result<Prof> {
    if text == pointer::ORIGINAL_PROFILE {
        return Ok(Prof::Original);
    }
    if text == pointer::FALLBACK_PROFILE {
        return Ok(Prof::Fallback);
    }
    let profile = profiles::parse_spec(text).ok_or_else(|| pointer::unknown_profile(text))?;
    debug!("Profile {}", profiles::describe(&profile));
    Ok(Prof::Named(profile))
}

/// One file of a parts tree.
pub struct PartFile {
    /// its content, shared with the cache in `reuse`
    #[expect(clippy::rc_buffer, reason = "Shared with the cache in `reuse`; `Arc<[u8]>` would copy every part")]
    data: Arc<Vec<u8>>,
    /// its blob; None for content from LFS
    blob: Option<Oid>,
}

/// Documents with more bytes of parts than this are rebuilt one at a time,
/// whatever the number of checkout threads: each is in memory whole.
const LARGE_DOCUMENT: u64 = 64 << 20;
/// Held by the one large document that is being rebuilt.
static ONE_LARGE: Mutex<()> = Mutex::new(());

/// The parts a document is rebuilt from, by path.
pub struct Parts {
    /// the files read, by their path in the tree
    files: HashMap<String, PartFile>,
    /// held by a large document until its parts are dropped
    _large: Option<MutexGuard<'static, ()>>,
}

impl Parts {
    /// The bytes of the part at this path.
    fn get(&self, name: &str) -> Option<&[u8]> {
        self.files.get(name).map(|part| &part.data[..])
    }
}

/// The same as `Parts::get`, with an error when the tree does not have it.
fn part<'parts>(parts: &'parts Parts, name: &str) -> Result<&'parts [u8]> {
    parts.get(name).ok_or_else(|| Error(format!("parts tree has no {name}")))
}

/// Deflate streams rebuilt from fallback corrections, by entry index.
fn preflate_streams(parts: &Parts, entries: &[Entry]) -> Result<HashMap<usize, Vec<u8>>> {
    let mut todo = Vec::new();
    let mut pairs = Vec::new();
    for (n, entry) in entries.iter().enumerate() {
        if let Some(corrections) = &entry.policy.preflate
            && entry.lfh.method == METHOD_DEFLATE
            && !entry.is_dir
        {
            todo.push(n);
            pairs.push((part(parts, &ziplayout::entry_path(n, entry))?, &**corrections));
        }
    }
    if todo.is_empty() {
        return Ok(HashMap::new());
    }
    let streams = preflate::recreate(&pairs)?;
    info!("Fallback rebuilt {} deflated entries with preflate", streams.len());
    Ok(todo.into_iter().zip(streams).collect())
}

/// Plain bytes from which a document's entries are compressed in parallel.
const PARALLEL_MIN: usize = 256 * 1024;

/// One entry's (compressed bytes, crc32, plain size) for the writer.
fn entry_part<'parts>(
    parts: &'parts Parts,
    n: usize,
    entry: &Entry,
    profile: Prof,
    rebuilt: &'parts HashMap<usize, Vec<u8>>,
) -> Result<ziplayout::Part<'parts>> {
    let (lfh, policy) = (&entry.lfh, &entry.policy);
    if entry.is_dir {
        return Ok((Cow::Borrowed(ziplayout::dir_data(lfh.method)), 0, 0));
    }
    if policy.opaque {
        return Ok((Cow::Borrowed(part(parts, &ziplayout::opaque_path(n))?), 0, 0));
    }
    let raw = part(parts, &ziplayout::entry_path(n, entry))?;
    let crc = crc32_of(raw);
    let residual = |comp: Vec<u8>| -> Result<Vec<u8>> {
        if policy.residual {
            patch::apply_patch(&comp, part(parts, &ziplayout::residual_path(n, &entry.name, policy.part))?)
        } else {
            Ok(comp)
        }
    };
    let comp: Cow<[u8]> = if lfh.method == METHOD_STORE {
        Cow::Borrowed(raw)
    } else if lfh.method != METHOD_DEFLATE {
        return Err(Error(format!("Unsupported method {} for {}", lfh.method, entry.name)));
    } else if let Some(settings) = &policy.deflate {
        let model = deduce::parse_model(settings, &policy.events)?;
        Cow::Owned(residual(deduce::compress(raw, &model)?)?)
    } else if let Some(bytes) = rebuilt.get(&n) {
        Cow::Borrowed(&**bytes)
    } else {
        let own = match &policy.profile {
            Some(path) => profile_for(path)?,
            None => profile,
        };
        match own {
            Prof::Fallback | Prof::Original => {
                return Err(Error(format!("{}: nothing says how it was compressed", entry.name)));
            }
            Prof::Named(named) => {
                let compress = || profiles::compress_entry(raw, &named, &policy.breaks);
                let blob = parts.files.get(&ziplayout::entry_path(n, entry)).and_then(|part| part.blob);
                match blob {
                    Some(id) if policy.breaks == Breaks::None => {
                        let stream = reuse::stream(id, &named, compress)?;
                        Cow::Owned(Arc::try_unwrap(stream).unwrap_or_else(|shared| shared.to_vec()))
                    }
                    _ => Cow::Owned(compress()?),
                }
            }
        }
    };
    Ok((comp, crc, to_u64(raw.len())))
}

/// The archive, in memory, from the parts and the pointer's entries.
#[expect(clippy::indexing_slicing, reason = "`parallel_n` counts up to the length it is given")]
#[expect(clippy::expect_used, reason = "Every entry got a result, and the writer goes through the entries once")]
pub fn build_archive(parts: &Parts, entries: &[Entry], profile: Prof, comment: &[u8], layout: bool) -> Result<Vec<u8>> {
    // Two entries never share a part: each would be compressed again in full.
    let mut seen = HashSet::new();
    for (n, entry) in entries.iter().enumerate() {
        if !entry.is_dir && !entry.policy.opaque && !seen.insert(ziplayout::entry_path(n, entry)) {
            return Err(Error(format!("two entries are named {}", text::quoted(&entry.name))));
        }
    }
    let rebuilt = preflate_streams(parts, entries)?;
    // Entries are compressed up front (in parallel for a large document,
    // largest first) and handed to the writer in archive order.
    let mut order: Vec<(usize, &Entry, usize)> = entries
        .iter()
        .enumerate()
        .map(|(n, entry)| {
            let size = if entry.is_dir || entry.policy.opaque {
                0
            } else {
                parts.get(&ziplayout::entry_path(n, entry)).map_or(0, <[u8]>::len)
            };
            (n, entry, size)
        })
        .collect();
    let total: usize = order.iter().map(|&(_, _, size)| size).sum();
    let threads = if total >= PARALLEL_MIN { threads::threads() } else { 1 };
    order.sort_by_key(|&(_, _, size)| Reverse(size));
    let done = threads::parallel_n(order.len(), threads, |index| {
        let (n, entry, _) = order[index];
        entry_part(parts, n, entry, profile, &rebuilt)
    });
    let mut by_entry: HashMap<usize, Result<ziplayout::Part>> = order.iter().map(|&(n, _, _)| n).zip(done).collect();
    let mut take = |n: usize, _: &Entry| by_entry.remove(&n).expect("the writer asks for each entry once");
    if !layout {
        return ziplayout::write_archive(entries, &mut take, comment, None);
    }
    let mut regions = Vec::new();
    let written = ziplayout::write_archive(entries, &mut take, comment, Some(&mut regions))?;
    ziplayout::apply_layout(&written, &regions, part(parts, ziplayout::LAYOUT)?)
}

/// The paths in the parts tree that rebuilding `ptr` reads.
fn wanted_parts(ptr: &Pointer) -> HashSet<String> {
    let mut paths = HashSet::new();
    if ptr.profile == pointer::ORIGINAL_PROFILE {
        paths.insert(ziplayout::ORIGINAL.to_owned());
        return paths;
    }
    if ptr.layout {
        paths.insert(ziplayout::LAYOUT.to_owned());
    }
    for (n, entry) in ptr.entries.iter().enumerate() {
        if entry.is_dir {
            continue;
        }
        if entry.policy.opaque {
            paths.insert(ziplayout::opaque_path(n));
            continue;
        }
        paths.insert(ziplayout::entry_path(n, entry));
        if entry.policy.residual {
            paths.insert(ziplayout::residual_path(n, &entry.name, entry.policy.part));
        }
    }
    paths
}

/// The files of a parts tree that `wanted` names, in memory; LFS parts
/// resolved in one batch. Nothing else in the tree is opened: the tree is
/// whatever the pointer's author chose.
pub fn read_parts(repo: &Repository, tree: &git2::Tree, wanted: &HashSet<String>) -> Result<Parts> {
    if wanted.iter().any(|paths| paths.bytes().filter(|&byte| byte == b'/').count() > limits::MAX_NAME_DEPTH + 4) {
        return Err(Error("an entry name has more folder levels than a parts tree can".into()));
    }
    // every folder above a wanted path
    let folders: HashSet<&str> = wanted
        .iter()
        .flat_map(|path| iter::successors(path.rsplit_once('/'), |(folder, _)| folder.rsplit_once('/')))
        .map(|(folder, _)| folder)
        .collect();
    // every folder the entries name is entered once; a tree that lists one
    // name many times does not get more visits than that
    let budget = Budget { files: limits::MAX_PARTS, trees: folders.len(), bytes: limits::MAX_PARTS_BYTES };
    let mut reader = PartReader {
        repo,
        odb: repo.odb()?,
        wanted,
        folders,
        budget,
        parts: HashMap::new(),
        large: None,
        pending: Vec::new(),
        place: HashMap::new(),
    };
    reader.walk(tree, "")?;
    reader.finish()
}

/// What a document may still read. A parts tree is named by the pointer, so
/// by whoever wrote the commit: its depth, its number of files and its bytes
/// are all limited, and a subtree listed many times counts every time.
struct Budget {
    /// files it may still open
    files: usize,
    /// folders it may still enter
    trees: usize,
    /// bytes its parts may still take in memory
    bytes: u64,
}

/// The error for a tree that is past its budget of files or bytes.
fn too_big() -> Error {
    Error(format!(
        "its parts tree holds more than {} files or {} MiB, the most a document can need",
        limits::MAX_PARTS,
        limits::MAX_PARTS_BYTES >> 20
    ))
}

/// What an LFS pointer names: the object's sha256 and its size.
type LfsKey = (String, u64);

/// `read_parts` at work: what it looks for and what it has so far.
struct PartReader<'repo> {
    /// where the parts tree is stored
    repo: &'repo Repository,
    /// the same repository's objects
    odb: git2::Odb<'repo>,
    /// the paths to read
    wanted: &'repo HashSet<String>,
    /// the folders that lead to them
    folders: HashSet<&'repo str>,
    /// what may still be read
    budget: Budget,
    /// the parts read so far, by path
    parts: HashMap<String, PartFile>,
    /// taken once the document turns out to be a large one
    large: Option<MutexGuard<'static, ()>>,
    /// LFS objects still to fetch, each with the paths that hold it
    pending: Vec<(LfsKey, Vec<String>)>,
    /// where in `pending` an object is
    place: HashMap<LfsKey, usize>,
}

impl PartReader<'_> {
    /// Reads the wanted files of `tree`, whose own path is `prefix`, and of the folders in it.
    #[expect(clippy::indexing_slicing, reason = "`place` holds positions in `pending`, which only grows")]
    fn walk(&mut self, tree: &git2::Tree, prefix: &str) -> Result<()> {
        for entry in tree {
            let name = String::from_utf8_lossy(entry.name_bytes());
            let path = format!("{prefix}{name}");
            let is_dir = entry.filemode() == MODE_TREE;
            if (is_dir && !self.folders.contains(path.as_str())) || (!is_dir && !self.wanted.contains(&path)) {
                continue;
            }
            if is_dir {
                if self.budget.trees == 0 {
                    return Err(Error("its parts tree lists a folder more than once".into()));
                }
                self.budget.trees -= 1;
                let sub = self.repo.find_tree(entry.id())?;
                self.walk(&sub, &format!("{path}/"))?;
                continue;
            }
            let data = self.read_file(entry.id())?;
            match lfs::parse_pointer(&data) {
                Some(ptr) => {
                    if let Some(&i) = self.place.get(&ptr) {
                        self.pending[i].1.push(path);
                    } else {
                        self.place.insert(ptr.clone(), self.pending.len());
                        self.pending.push((ptr, vec![path]));
                    }
                }
                None => {
                    self.parts.insert(path, PartFile { data, blob: Some(entry.id()) });
                }
            }
        }
        Ok(())
    }

    /// The content of one blob, within the budget.
    #[expect(clippy::rc_buffer, reason = "Shared with the cache in `reuse`; `Arc<[u8]>` would copy every part")]
    fn read_file(&mut self, id: Oid) -> Result<Arc<Vec<u8>>> {
        let known = reuse::blob(id);
        let size = match &known {
            Some(bytes) => to_u64(bytes.len()),
            None => to_u64(self.odb.read_header(id)?.0),
        };
        if self.budget.files == 0 || size > self.budget.bytes {
            return Err(too_big());
        }
        self.budget.files -= 1;
        self.budget.bytes -= size;
        wait_if_large(self.budget.bytes, &mut self.large);
        if let Some(bytes) = known {
            return Ok(bytes);
        }
        let bytes = Arc::new(self.odb.read(id)?.data().to_vec());
        reuse::keep_blob(id, &bytes);
        Ok(bytes)
    }

    /// Fetches what is in LFS; then the parts are complete.
    fn finish(mut self) -> Result<Parts> {
        if !self.pending.is_empty() {
            let objects: Vec<LfsKey> = self.pending.iter().map(|(key, _)| key.clone()).collect();
            // an LFS part's bytes are counted where they are copied, once per path
            for ((_, size), paths) in &self.pending {
                let all = size.saturating_mul(to_u64(paths.len()));
                if all > self.budget.bytes {
                    return Err(too_big());
                }
                self.budget.bytes -= all;
            }
            wait_if_large(self.budget.bytes, &mut self.large);
            let mut contents = lfs::resolve_all(self.repo, &objects)?;
            for ((oid, _), paths) in self.pending {
                let content =
                    contents.remove(&oid).ok_or_else(|| Error(format!("LFS object {oid} could not be fetched")))?;
                let data = Arc::new(content);
                for path in paths {
                    self.parts.insert(path, PartFile { data: Arc::clone(&data), blob: None });
                }
            }
        }
        Ok(Parts { files: self.parts, _large: self.large })
    }
}

/// Called with the bytes a document may still use, before it reads more.
/// Nothing else is locked at that moment, so the wait always ends.
fn wait_if_large(left: u64, large: &mut Option<MutexGuard<'static, ()>>) {
    if large.is_none() && limits::MAX_PARTS_BYTES.saturating_sub(left) > LARGE_DOCUMENT {
        *large = Some(util::lock(&ONE_LARGE));
    }
}

/// The original document from the pointer, or an error; never wrong bytes.
pub fn rebuild(repo: &Repository, ptr: &Pointer, path: &str) -> Result<Vec<u8>> {
    info!("Creating document from parts tree {} (pointer format {})", ptr.tree, pointer::format_version(ptr.version));
    let profile = profile_for(&ptr.profile)?;
    let mut names: Vec<&str> = ptr.entries.iter().filter_map(|entry| entry.policy.profile.as_deref()).collect();
    names.sort_unstable();
    names.dedup();
    for n in names {
        profile_for(n)?;
    }
    if let Some(tool) = &ptr.fallback {
        let have = preflate::version();
        if &have != tool {
            return Err(Error(format!(
                "pointer was written with {tool} but this build has {have}; use a git-zippy build with {tool}"
            )));
        }
    }
    let oid = Oid::from_str(&ptr.tree)?;
    let reopened;
    let source = if !repo.odb()?.exists(oid) && container::fetch_for_tree(repo, &ptr.tree) {
        reopened = Repository::open(repo.path())?;
        &reopened
    } else {
        repo
    };
    // a tree and nothing else: a commit or a tag here would name a whole snapshot
    let tree = source
        .find_tree(oid)
        .map_err(|err| {
            Error(format!(
                "parts tree {} is not in this repository ({}), nor in the remote parts container. Check 'git zippy env', then 'git fetch'; if that does not help, it was never pushed.",
                ptr.tree,
                err.message()
            ))
        })?;
    let parts = read_parts(source, &tree, &wanted_parts(ptr))?;
    let document = match profile {
        Prof::Original => part(&parts, ziplayout::ORIGINAL)?.to_vec(),
        Prof::Fallback | Prof::Named(_) => {
            build_archive(&parts, &ptr.entries, profile, &ptr.archive_comment, ptr.layout)?
        }
    };
    let sha = sha256_hex(&document);
    info!("Emit profile: {}, sha={sha}", ptr.profile);
    if sha != ptr.hash {
        crate::error!("Hash mismatch. Expected: {}, Got: {sha} (profile={})", ptr.hash, ptr.profile);
        return Err(Error(format!(
            "rebuild does not match the committed hash (expected {}, got {sha}, profile={})",
            ptr.hash, ptr.profile
        )));
    }
    info!("Smudged {path}: profile={}, tree={}", ptr.profile, ptr.tree);
    Ok(document)
}

/// The document for `data`, the blob git hands the filter for `path`.
pub fn smudge_bytes(opened: Option<&Repository>, path: &str, data: &[u8]) -> Result<Vec<u8>> {
    info!("Smudging document: {path}");
    util::debug_fail("panic-smudge")?;
    if !pointer::is_pointer(data) {
        info!("Not a zippy pointer ({} bytes); passing through unchanged", data.len());
        return Ok(data.to_vec());
    }
    let shown = &*text::one_line(path);
    let ptr = str::from_utf8(data).map_err(Error::from).and_then(pointer::parse).map_err(|err| {
        crate::error!("Unreadable pointer for {shown}: {err}");
        Error(format!("{shown}: {err}"))
    })?;
    let repo = opened.ok_or_else(|| Error("no repository".into()))?;
    rebuild(repo, &ptr, shown).inspect(|_| verified::add_text(repo, data)).map_err(|err| {
        if is_partial_clone(repo) {
            Error(format!(
                "this is a partial clone (--filter), which git zippy does not support yet: \
                 its parts are not fetched on demand. Clone without --filter. ({})",
                err.0
            ))
        } else {
            err
        }
    })
}

/// A clone made with --filter: objects may be missing on purpose, and
/// libgit2 does not fetch them from the promisor remote.
fn is_partial_clone(repo: &Repository) -> bool {
    let Ok(cfg) = repo.config().and_then(|mut config| config.snapshot()) else { return false };
    if cfg.get_string("extensions.partialclone").is_ok_and(|value| !value.is_empty()) {
        return true;
    }
    // git 2.20+ marks the remote instead: remote.<name>.promisor = true
    let Ok(entries) = cfg.entries(Some(r"^remote\..*\.promisor$")) else { return false };
    let mut found = false;
    util::best_effort(entries.for_each(|entry| {
        if entry.value().is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "true" | "yes" | "on" | "1"))
        {
            found = true;
        }
    }));
    found
}

/// What the filter prints once git is done: every document that holds its
/// pointer text instead, and what to do.
pub fn failure_report(failures: &[(String, String)]) -> String {
    let mut lines = vec![format!(
        "[zippy] {} document(s) could not be rebuilt; they hold their pointer text for now:",
        failures.len()
    )];
    for (path, message) in failures {
        let mut reason = message.trim().lines().next().unwrap_or("Error").to_owned();
        if reason.chars().count() > 200 {
            reason = reason.chars().take(197).chain("...".chars()).collect();
        }
        lines.push(format!("[zippy]     {}: {}", text::one_line(path), text::one_line(&reason)));
    }
    if failures.iter().any(|(_, message)| message.contains(pointer::OTHER_FORMAT)) {
        lines.push(format!("[zippy]   {}", pointer::OTHER_FORMAT_HINT));
    }
    if failures.iter().any(|(_, message)| message.contains(lfs::NO_LOGIN)) {
        lines.push(
            "[zippy]   Logins are saved per computer. To sign in and download the images: git lfs fetch --all origin"
                .into(),
        );
    }
    lines.push("[zippy]   Fix the cause (often: fetch, or go online for LFS), then run: git zippy checkout".into());
    // the text ends with a line end
    lines.push(String::new());
    lines.join("\n")
}
