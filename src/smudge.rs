//! A pointer becomes the original document again, or
//! nothing at all (the caller then writes the pointer text and reports it).

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use git2::{Oid, Repository};

use crate::pointer::{self, Entry, Pointer};
use crate::profiles::{self, Profile};
use crate::util::{Error, Result, sha256_hex};
use crate::ziplayout::{self, METHOD_DEFLATE, METHOD_STORE};
use crate::zlib::crc32_of;
use crate::{container, debug, deduce, info, lfs, othermethods, patch, preflate, reuse};

#[derive(Clone, Copy)]
pub enum Prof {
    Original,
    Fallback,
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
    match profiles::parse_spec(text) {
        Some(p) => {
            debug!("Profile {}", profiles::describe(&p));
            Ok(Prof::Named(p))
        }
        None => Err(pointer::unknown_profile(text)),
    }
}

/// One file of a parts tree.
pub struct PartFile {
    data: Arc<Vec<u8>>,
    /// its blob; None for content from LFS
    blob: Option<Oid>,
}

/// Documents with more bytes of parts than this are rebuilt one at a time,
/// whatever the number of checkout threads: each is in memory whole.
const LARGE_DOCUMENT: u64 = 64 << 20;
static ONE_LARGE: Mutex<()> = Mutex::new(());

/// The parts a document is rebuilt from, by path.
pub struct Parts {
    files: HashMap<String, PartFile>,
    /// held by a large document until its parts are dropped
    _large: Option<MutexGuard<'static, ()>>,
}

impl Parts {
    fn get(&self, name: &str) -> Option<&[u8]> {
        self.files.get(name).map(|f| &f.data[..])
    }
}

fn part<'p>(parts: &'p Parts, name: &str) -> Result<&'p [u8]> {
    parts.get(name).ok_or_else(|| Error(format!("parts tree has no {name}")))
}

/// Deflate streams rebuilt from fallback corrections, by entry index.
fn preflate_streams(parts: &Parts, entries: &[Entry]) -> Result<HashMap<usize, Vec<u8>>> {
    let todo: Vec<usize> = (0..entries.len())
        .filter(|&n| {
            let e = &entries[n];
            e.policy.preflate.is_some() && e.lfh.method == METHOD_DEFLATE && !e.is_dir
        })
        .collect();
    if todo.is_empty() {
        return Ok(HashMap::new());
    }
    let mut pairs = Vec::with_capacity(todo.len());
    for &n in &todo {
        let e = &entries[n];
        pairs.push((part(parts, &ziplayout::entry_path(n, e))?, &e.policy.preflate.as_ref().unwrap()[..]));
    }
    let streams = preflate::recreate(&pairs)?;
    info!("Fallback rebuilt {} deflated entries with preflate", streams.len());
    Ok(todo.into_iter().zip(streams).collect())
}

/// Plain bytes from which a document's entries are compressed in parallel.
const PARALLEL_MIN: usize = 256 * 1024;

/// One entry's (compressed bytes, crc32, plain size) for the writer.
fn entry_part<'p>(
    parts: &'p Parts,
    n: usize,
    ent: &Entry,
    profile: Prof,
    rebuilt: &'p HashMap<usize, Vec<u8>>,
) -> Result<ziplayout::Part<'p>> {
    let (lfh, pol) = (&ent.lfh, &ent.policy);
    if ent.is_dir {
        return Ok((Cow::Borrowed(ziplayout::dir_data(lfh.method)), 0, 0));
    }
    if pol.opaque {
        return Ok((Cow::Borrowed(part(parts, &ziplayout::opaque_path(n))?), 0, 0));
    }
    let raw = part(parts, &ziplayout::entry_path(n, ent))?;
    let crc = crc32_of(raw);
    let residual = |comp: Vec<u8>| -> Result<Vec<u8>> {
        if pol.residual {
            patch::apply_patch(&comp, part(parts, &ziplayout::residual_path(n, &ent.name, pol.part))?)
        } else {
            Ok(comp)
        }
    };
    let comp: Cow<[u8]> = if let Some(codec) = &pol.codec {
        Cow::Owned(residual(othermethods::compress(codec, raw)?)?)
    } else if lfh.method == METHOD_STORE {
        Cow::Borrowed(raw)
    } else if lfh.method != METHOD_DEFLATE {
        return Err(Error(format!("Unsupported method {} for {}", lfh.method, ent.name)));
    } else if pol.raw {
        Cow::Borrowed(part(parts, &format!("{}/{}", ziplayout::RAW_DIR, ent.name))?)
    } else if let Some(model) = &pol.deflate {
        let m = deduce::parse_model(model, &pol.events)?;
        Cow::Owned(residual(deduce::compress(raw, &m)?)?)
    } else if let Some(s) = rebuilt.get(&n) {
        Cow::Borrowed(&s[..])
    } else {
        let own = match &pol.profile {
            Some(p) => profile_for(p)?,
            None => profile,
        };
        match own {
            Prof::Fallback => {
                return Err(Error(format!(
                    "{}: PROFILE fallback, but the entry has neither preflate data nor raw=1",
                    ent.name
                )));
            }
            Prof::Original => return Err(Error("unknown compression profile kind: original".into())),
            Prof::Named(p) => {
                let compress = || profiles::compress_entry(raw, &p, pol.break_kind, &pol.flush_offsets);
                let blob = parts.files.get(&ziplayout::entry_path(n, ent)).and_then(|f| f.blob);
                match blob {
                    Some(id) if pol.break_kind == pointer::BREAK_NONE && pol.flush_offsets.is_empty() => {
                        let s = reuse::stream(id, &p, compress)?;
                        Cow::Owned(Arc::try_unwrap(s).unwrap_or_else(|s| s.to_vec()))
                    }
                    _ => Cow::Owned(compress()?),
                }
            }
        }
    };
    Ok((comp, crc, raw.len() as u64))
}

/// The archive, in memory, from the parts and the pointer's entries.
pub fn build_docx_bytes(
    parts: &Parts,
    entries: &[Entry],
    profile: Prof,
    comment: &[u8],
    layout: bool,
) -> Result<Vec<u8>> {
    // Two entries never share a part: each would be compressed again in full.
    let mut seen = std::collections::HashSet::new();
    for (n, e) in entries.iter().enumerate() {
        if !e.is_dir && !e.policy.opaque && !seen.insert(ziplayout::entry_path(n, e)) {
            return Err(Error(format!("two entries are named {}", pointer::py_repr(&e.name))));
        }
    }
    let rebuilt = preflate_streams(parts, entries)?;
    // Entries are compressed up front (in parallel for a large document,
    // largest first) and handed to the writer in archive order.
    let sizes: Vec<usize> = entries
        .iter()
        .enumerate()
        .map(|(n, e)| {
            if e.is_dir || e.policy.opaque { 0 } else { parts.get(&ziplayout::entry_path(n, e)).map_or(0, <[u8]>::len) }
        })
        .collect();
    let threads = if sizes.iter().sum::<usize>() >= PARALLEL_MIN { crate::util::threads() } else { 1 };
    let mut order: Vec<usize> = (0..entries.len()).collect();
    order.sort_by_key(|&n| std::cmp::Reverse(sizes[n]));
    let done = crate::util::parallel_n(order.len(), threads, |k| {
        entry_part(parts, order[k], &entries[order[k]], profile, &rebuilt)
    });
    let mut by_entry: Vec<Option<Result<ziplayout::Part>>> = (0..entries.len()).map(|_| None).collect();
    for (n, r) in order.into_iter().zip(done) {
        by_entry[n] = Some(r);
    }
    let mut f =
        |n: usize, _: &Entry| by_entry[n].take().unwrap_or_else(|| Err(Error(format!("entry {n} asked for twice"))));
    if !layout {
        return ziplayout::write_archive(entries, &mut f, comment, None);
    }
    let mut regions = Vec::new();
    let written = ziplayout::write_archive(entries, &mut f, comment, Some(&mut regions))?;
    ziplayout::apply_layout(&written, &regions, part(parts, ziplayout::LAYOUT)?)
}

/// The paths in the parts tree that rebuilding `ptr` reads.
fn wanted_parts(ptr: &Pointer) -> std::collections::HashSet<String> {
    let mut w = std::collections::HashSet::new();
    if ptr.profile == pointer::ORIGINAL_PROFILE {
        w.insert(ziplayout::ORIGINAL.to_string());
        return w;
    }
    if ptr.layout {
        w.insert(ziplayout::LAYOUT.to_string());
    }
    for (n, e) in ptr.entries.iter().enumerate() {
        if e.is_dir {
            continue;
        }
        if e.policy.opaque {
            w.insert(ziplayout::opaque_path(n));
            continue;
        }
        w.insert(ziplayout::entry_path(n, e));
        if e.policy.residual {
            w.insert(ziplayout::residual_path(n, &e.name, e.policy.part));
        }
        if e.policy.raw {
            w.insert(format!("{}/{}", ziplayout::RAW_DIR, e.name));
        }
    }
    w
}

/// The files of a parts tree that `wanted` names, in memory; LFS parts
/// resolved in one batch. Nothing else in the tree is opened: the tree is
/// whatever the pointer's author chose.
pub fn read_parts(repo: &Repository, tree: &git2::Tree, wanted: &std::collections::HashSet<String>) -> Result<Parts> {
    if wanted.iter().any(|w| w.bytes().filter(|&b| b == b'/').count() > crate::util::MAX_NAME_DEPTH + 4) {
        return Err(Error("an entry name has more folder levels than a parts tree can".into()));
    }
    let mut folders: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for w in wanted {
        let mut at = 0;
        while let Some(i) = w[at..].find('/') {
            folders.insert(&w[..at + i]);
            at += i + 1;
        }
    }
    let odb = repo.odb()?;
    let mut parts: HashMap<String, PartFile> = HashMap::new();
    let mut large: Option<MutexGuard<'static, ()>> = None;
    let mut pending: Vec<((String, u64), Vec<String>)> = Vec::new();
    // A parts tree is named by the pointer, so by whoever wrote the commit:
    // its depth, its number of files and its bytes are all limited, and a
    // subtree listed many times counts every time.
    struct Budget {
        files: usize,
        trees: usize,
        bytes: u64,
    }
    let too_big = || {
        Error(format!(
            "its parts tree holds more than {} files or {} MiB, the most a document can need",
            crate::util::MAX_PARTS,
            crate::util::max_parts_bytes() >> 20
        ))
    };
    // every folder the entries name is entered once; a tree that lists one
    // name many times does not get more visits than that
    let mut budget =
        Budget { files: crate::util::MAX_PARTS, trees: folders.len(), bytes: crate::util::max_parts_bytes() };
    #[allow(clippy::too_many_arguments)]
    fn walk(
        repo: &Repository,
        odb: &git2::Odb,
        t: &git2::Tree,
        prefix: &str,
        depth: usize,
        budget: &mut Budget,
        too_big: &dyn Fn() -> Error,
        wanted: &std::collections::HashSet<String>,
        folders: &std::collections::HashSet<&str>,
        parts: &mut HashMap<String, PartFile>,
        large: &mut Option<MutexGuard<'static, ()>>,
        pending: &mut Vec<((String, u64), Vec<String>)>,
        place: &mut HashMap<(String, u64), usize>,
    ) -> Result<()> {
        for entry in t.iter() {
            let name = String::from_utf8_lossy(entry.name_bytes());
            let path = format!("{prefix}{name}");
            let is_dir = entry.filemode() == 0o040000;
            if (is_dir && !folders.contains(path.as_str())) || (!is_dir && !wanted.contains(&path)) {
                continue;
            }
            if is_dir {
                // .zippy/residual/.zippy/part/<n> is the deepest path zippy itself adds
                if depth >= crate::util::MAX_NAME_DEPTH + 4 {
                    return Err(Error("its parts tree is nested too deeply".into()));
                }
                if budget.trees == 0 {
                    return Err(Error("its parts tree lists a folder more than once".into()));
                }
                budget.trees -= 1;
                let sub = repo.find_tree(entry.id())?;
                walk(
                    repo,
                    odb,
                    &sub,
                    &format!("{path}/"),
                    depth + 1,
                    budget,
                    too_big,
                    wanted,
                    folders,
                    parts,
                    large,
                    pending,
                    place,
                )?;
                continue;
            }
            let known = reuse::blob(entry.id());
            let size = match &known {
                Some(d) => d.len() as u64,
                None => odb.read_header(entry.id())?.0 as u64,
            };
            if budget.files == 0 || size > budget.bytes {
                return Err(too_big());
            }
            budget.files -= 1;
            budget.bytes -= size;
            wait_if_large(budget.bytes, large);
            let data = match known {
                Some(d) => d,
                None => {
                    let d = Arc::new(odb.read(entry.id())?.data().to_vec());
                    reuse::keep_blob(entry.id(), &d);
                    d
                }
            };
            match lfs::parse_pointer(&data) {
                Some(ptr) => match place.get(&ptr) {
                    Some(&i) => pending[i].1.push(path),
                    None => {
                        place.insert(ptr.clone(), pending.len());
                        pending.push((ptr, vec![path]));
                    }
                },
                None => {
                    parts.insert(path, PartFile { data, blob: Some(entry.id()) });
                }
            }
        }
        Ok(())
    }
    let mut place = HashMap::new();
    walk(
        repo,
        &odb,
        tree,
        "",
        0,
        &mut budget,
        &too_big,
        wanted,
        &folders,
        &mut parts,
        &mut large,
        &mut pending,
        &mut place,
    )?;
    if !pending.is_empty() {
        let wanted: Vec<(String, u64)> = pending.iter().map(|(k, _)| k.clone()).collect();
        // an LFS part's bytes are counted where they are copied, once per path
        for ((_, size), paths) in &pending {
            let all = size.saturating_mul(paths.len() as u64);
            if all > budget.bytes {
                return Err(too_big());
            }
            budget.bytes -= all;
        }
        wait_if_large(budget.bytes, &mut large);
        let mut contents = lfs::resolve_all(repo, &wanted)?;
        for ((oid, size), paths) in pending {
            let data = contents.remove(&oid).ok_or_else(|| Error(format!("LFS object {oid} could not be fetched")))?;
            if data.len() as u64 != size {
                return Err(Error(format!("LFS object {oid} is {} bytes, its pointer says {size}", data.len())));
            }
            let data = Arc::new(data);
            for p in paths {
                parts.insert(p, PartFile { data: Arc::clone(&data), blob: None });
            }
        }
    }
    Ok(Parts { files: parts, _large: large })
}

/// Called with the bytes a document may still use, before it reads more.
/// Nothing else is locked at that moment, so the wait always ends.
fn wait_if_large(left: u64, large: &mut Option<MutexGuard<'static, ()>>) {
    if large.is_none() && crate::util::max_parts_bytes().saturating_sub(left) > LARGE_DOCUMENT {
        *large = Some(ONE_LARGE.lock().unwrap_or_else(|e| e.into_inner()));
    }
}

/// The original document from the pointer, or an error; never wrong bytes.
pub fn recreate_docx(repo: &Repository, ptr: &Pointer, path: &str) -> Result<Vec<u8>> {
    info!("Creating document from parts tree {} (pointer format {})", ptr.tree, pointer::format_version(ptr.version));
    let profile = profile_for(&ptr.profile)?;
    let mut names: Vec<&str> = ptr.entries.iter().filter_map(|e| e.policy.profile.as_deref()).collect();
    names.sort_unstable();
    names.dedup();
    for n in names {
        profile_for(n)?;
    }
    if let Some(fb) = &ptr.fallback {
        if !preflate::is_available() {
            return Err(Error(
                "the pointer needs the fallback compression (preflate-rs), which ZIPPY_PREFLATE turns off here".into(),
            ));
        }
        let have = preflate::version();
        if &have != fb {
            return Err(Error(format!(
                "pointer was written with {fb} but this build has {have}; use a git-zippy build with {fb}"
            )));
        }
    }
    let oid = Oid::from_str(&ptr.tree)?;
    let reopened;
    let mut repo = repo;
    if !repo.odb()?.exists(oid) && container::fetch_for_tree(repo, &ptr.tree) {
        reopened = Repository::open(repo.path())?;
        repo = &reopened;
    }
    // a tree and nothing else: a commit or a tag here would name a whole snapshot
    let tree = repo
        .find_tree(oid)
        .map_err(|e| {
            Error(format!(
                "parts tree {} is not in this repository ({}), nor in the remote parts container. Check 'git zippy env', then 'git fetch'; if that does not help, it was never pushed.",
                ptr.tree,
                e.message()
            ))
        })?;
    let parts = read_parts(repo, &tree, &wanted_parts(ptr))?;
    let docx = match profile {
        Prof::Original => part(&parts, ziplayout::ORIGINAL)?.to_vec(),
        _ => build_docx_bytes(&parts, &ptr.entries, profile, &ptr.archive_comment, ptr.layout)?,
    };
    let sha = sha256_hex(&docx);
    info!("Emit profile: {}, sha={sha}", ptr.profile);
    if !ptr.hash.is_empty() && sha != ptr.hash {
        crate::error!("Hash mismatch. Expected: {}, Got: {sha} (profile={})", ptr.hash, ptr.profile);
        return Err(Error(format!(
            "rebuild does not match the committed hash (expected {}, got {sha}, profile={})",
            ptr.hash, ptr.profile
        )));
    }
    info!("Smudged {path}: profile={}, tree={}", ptr.profile, ptr.tree);
    Ok(docx)
}

/// The document for `data`, the blob git hands the filter for `path`.
pub fn smudge_bytes(repo: Option<&Repository>, path: &str, data: &[u8]) -> Result<Vec<u8>> {
    info!("Smudging document: {path}");
    crate::util::debug_fail("panic-smudge")?;
    if !pointer::is_pointer(data) {
        info!("Not a zippy pointer ({} bytes); passing through unchanged", data.len());
        return Ok(data.to_vec());
    }
    let path = &*crate::util::q(path);
    let ptr = std::str::from_utf8(data).map_err(Error::from).and_then(pointer::parse).map_err(|e| {
        crate::error!("Unreadable pointer for {path}: {e}");
        Error(format!("{path}: {e}"))
    })?;
    let repo = repo.ok_or_else(|| Error("no repository".into()))?;
    recreate_docx(repo, &ptr, path).inspect(|_| crate::cache::mark_verified_text(repo, data)).map_err(|e| {
        if is_partial_clone(repo) {
            Error(format!(
                "this is a partial clone (--filter), which git zippy does not support yet: \
                 its parts are not fetched on demand. Clone without --filter. ({})",
                e.0
            ))
        } else {
            e
        }
    })
}

/// A clone made with --filter: objects may be missing on purpose, and
/// libgit2 does not fetch them from the promisor remote.
fn is_partial_clone(repo: &Repository) -> bool {
    let Ok(cfg) = repo.config().and_then(|mut c| c.snapshot()) else { return false };
    if cfg.get_string("extensions.partialclone").is_ok_and(|v| !v.is_empty()) {
        return true;
    }
    // git 2.20+ marks the remote instead: remote.<name>.promisor = true
    let Ok(entries) = cfg.entries(Some(r"^remote\..*\.promisor$")) else { return false };
    let mut found = false;
    let _ = entries.for_each(|e| {
        if e.value().is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "true" | "yes" | "on" | "1")) {
            found = true;
        }
    });
    found
}

/// What the filter prints once git is done: every document that holds its
/// pointer text instead, and what to do.
pub fn failure_report(failures: &[(String, String)]) -> String {
    let mut lines = vec![format!(
        "[zippy] {} document(s) could not be rebuilt; they hold their pointer text for now:",
        failures.len()
    )];
    for (path, e) in failures {
        let mut reason = e.trim().lines().next().unwrap_or("Error").to_string();
        if reason.chars().count() > 200 {
            reason = reason.chars().take(197).collect::<String>() + "...";
        }
        lines.push(format!("[zippy]     {}: {}", crate::util::q(path), crate::util::q(&reason)));
    }
    if failures.iter().any(|(_, e)| e.contains(pointer::OTHER_FORMAT)) {
        lines.push(format!("[zippy]   {}", pointer::OTHER_FORMAT_HINT));
    }
    if failures.iter().any(|(_, e)| e.contains(lfs::NO_LOGIN)) {
        lines.push(
            "[zippy]   Logins are saved per computer. To sign in and download the images: git lfs fetch --all origin"
                .into(),
        );
    }
    lines.push("[zippy]   Fix the cause (often: fetch, or go online for LFS), then run: git zippy checkout".into());
    lines.join("\n") + "\n"
}
