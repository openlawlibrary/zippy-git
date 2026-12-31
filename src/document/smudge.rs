//! A pointer becomes the original document again, or
//! nothing at all (the caller then writes the pointer text and reports it).

mod parts;

use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::str;
use std::sync::Arc;

use git2::Repository;

use crate::compression::breaks::Breaks;
use crate::compression::profiles;
use crate::compression::zlib::crc32_of;
use crate::compression::{deduce, patch, preflate};
use crate::document::smudge::parts::{Parts, read_parts};
use crate::document::zip_writer::{self, Content, METHOD_DEFLATE, METHOD_STORE};
use crate::document::{layout_patch, part_paths, reuse, verified};
use crate::num::to_u64;
use crate::pointer::{self, Entry, MainProfile, Pointer, Recipe};
use crate::storage::container::{self, Fetching};
use crate::text;
use crate::threads;
use crate::util::{self, Error, ErrorKind, Result, sha256_hex};
use crate::{debug, info};

/// Deflate streams rebuilt from fallback corrections, by entry index.
fn preflate_streams(parts: &Parts, entries: &[Entry]) -> Result<HashMap<usize, Vec<u8>>> {
    let mut todo = Vec::new();
    let mut pairs = Vec::new();
    for (n, entry) in entries.iter().enumerate() {
        if let Recipe::Preflate(corrections) = &entry.recipe
            && entry.lfh.method == METHOD_DEFLATE
            && !entry.is_dir
        {
            todo.push(n);
            pairs.push((parts.need(&part_paths::entry_path(n, entry))?, &**corrections));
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

/// What the writer gets for one entry.
fn entry_content<'parts>(
    parts: &'parts Parts,
    n: usize,
    entry: &Entry,
    main: &MainProfile,
    rebuilt: &'parts HashMap<usize, Vec<u8>>,
) -> Result<Content<'parts>> {
    if entry.is_dir {
        return Ok(Content::unchecked(zip_writer::dir_data(entry.lfh.method)));
    }
    if entry.recipe == Recipe::Opaque {
        return Ok(Content::unchecked(parts.need(&part_paths::opaque_path(n))?));
    }
    let raw = parts.need(&part_paths::entry_path(n, entry))?;
    let packed = match entry.lfh.method {
        METHOD_STORE => Cow::Borrowed(raw),
        METHOD_DEFLATE => match rebuilt.get(&n) {
            Some(bytes) => Cow::Borrowed(&**bytes),
            None => Cow::Owned(compressed(parts, n, entry, main, raw)?),
        },
        method => return Err(Error::new(format!("Unsupported method {method} for {}", entry.name))),
    };
    Ok(Content { packed, crc: crc32_of(raw), unpacked: to_u64(raw.len()) })
}

/// The deflate stream of an entry that a compressor writes again.
fn compressed(parts: &Parts, n: usize, entry: &Entry, main: &MainProfile, raw: &[u8]) -> Result<Vec<u8>> {
    let unknown = || Error::new(format!("{}: nothing says how it was compressed", entry.name));
    match &entry.recipe {
        Recipe::Model { model, residual } => {
            let stream = deduce::compress(raw, model)?;
            if *residual {
                patch::apply_patch(&stream, parts.need(&part_paths::residual_path(n, entry))?)
            } else {
                Ok(stream)
            }
        }
        Recipe::Profile { own, breaks } => {
            let profile = match (own, main) {
                (Some(profile), _) | (None, MainProfile::Known(profile)) => profile,
                (None, MainProfile::Fallback | MainProfile::Original) => return Err(unknown()),
            };
            let compress = || profiles::compress_entry(raw, profile, breaks);
            match parts.blob(&part_paths::entry_path(n, entry)) {
                Some(id) if *breaks == Breaks::None => {
                    let stream = reuse::stream(id, profile, compress)?;
                    Ok(Arc::try_unwrap(stream).unwrap_or_else(|shared| shared.to_vec()))
                }
                _ => compress(),
            }
        }
        // these two do not go through a compressor of ours
        Recipe::Preflate(_) | Recipe::Opaque => Err(unknown()),
    }
}

/// The plain bytes of an entry that are compressed again; 0 for one that has none.
fn work(parts: &Parts, n: usize, entry: &Entry) -> usize {
    if entry.is_dir || entry.recipe == Recipe::Opaque {
        return 0;
    }
    parts.get(&part_paths::entry_path(n, entry)).map_or(0, <[u8]>::len)
}

/// The archive, in memory, from the parts and the pointer's entries.
#[expect(clippy::indexing_slicing, reason = "`parallel_n` counts up to the length it is given")]
#[expect(clippy::expect_used, reason = "Every entry got a result, and the writer goes through the entries once")]
fn build_archive(parts: &Parts, pointer: &Pointer) -> Result<Vec<u8>> {
    let entries = &pointer.entries;
    // Two entries never share a part: each would be compressed again in full.
    let mut seen = HashSet::new();
    for (n, entry) in entries.iter().enumerate() {
        if !entry.is_dir && entry.recipe != Recipe::Opaque && !seen.insert(part_paths::entry_path(n, entry)) {
            return Err(Error::new(format!("two entries are named {}", text::quoted(&entry.name))));
        }
    }
    let rebuilt = preflate_streams(parts, entries)?;
    // Entries are compressed up front (in parallel for a large document,
    // largest first) and handed to the writer in archive order.
    let mut order: Vec<(usize, &Entry, usize)> =
        entries.iter().enumerate().map(|(n, entry)| (n, entry, work(parts, n, entry))).collect();
    let total: usize = order.iter().map(|&(_, _, size)| size).sum();
    let threads = if total >= PARALLEL_MIN { threads::threads() } else { 1 };
    order.sort_by_key(|&(_, _, size)| Reverse(size));
    let done = threads::parallel_n(order.len(), threads, |index| {
        let (n, entry, _) = order[index];
        entry_content(parts, n, entry, &pointer.profile, &rebuilt)
    });
    let mut by_entry: HashMap<usize, Result<Content>> = order.iter().map(|&(n, _, _)| n).zip(done).collect();
    let mut take = |n: usize, _: &Entry| by_entry.remove(&n).expect("the writer asks for each entry once");
    let written = zip_writer::write_archive(entries, &mut take, &pointer.archive_comment)?;
    if pointer.layout {
        return layout_patch::apply_layout(&written, parts.need(part_paths::LAYOUT)?);
    }
    Ok(written.bytes)
}

/// The paths in the parts tree that rebuilding `pointer` reads.
fn wanted_parts(pointer: &Pointer) -> HashSet<String> {
    let mut paths = HashSet::new();
    if pointer.profile == MainProfile::Original {
        paths.insert(part_paths::ORIGINAL.to_owned());
        return paths;
    }
    if pointer.layout {
        paths.insert(part_paths::LAYOUT.to_owned());
    }
    for (n, entry) in pointer.entries.iter().enumerate().filter(|(_, entry)| !entry.is_dir) {
        if entry.recipe == Recipe::Opaque {
            paths.insert(part_paths::opaque_path(n));
            continue;
        }
        paths.insert(part_paths::entry_path(n, entry));
        if matches!(entry.recipe, Recipe::Model { model: _, residual: true }) {
            paths.insert(part_paths::residual_path(n, entry));
        }
    }
    paths
}

/// The original document from the pointer, or an error; never wrong bytes.
pub fn rebuild(repo: &Repository, ptr: &Pointer, path: &str, fetching: Fetching) -> Result<Vec<u8>> {
    info!("Creating document from parts tree {} (pointer format {})", ptr.tree, pointer::format_version(ptr.version));
    if let MainProfile::Known(profile) = &ptr.profile {
        debug!("Profile {}", profiles::describe(profile));
    }
    if let Some(tool) = &ptr.fallback {
        let have = preflate::version();
        if &have != tool {
            return Err(Error::new(format!(
                "pointer was written with {tool} but this build has {have}; use a git-zippy build with {tool}"
            )));
        }
    }
    let reopened;
    let source = if !repo.odb()?.exists(ptr.tree) && container::fetch_for_tree(repo, ptr.tree, fetching) {
        reopened = Repository::open(repo.path())?;
        &reopened
    } else {
        repo
    };
    // a tree and nothing else: a commit or a tag here would name a whole snapshot
    let tree = source
        .find_tree(ptr.tree)
        .map_err(|err| {
            Error::new(format!(
                "parts tree {} is not in this repository ({}), nor in the remote parts container. Check 'git zippy env', then 'git fetch'; if that does not help, it was never pushed.",
                ptr.tree,
                err.message()
            ))
        })?;
    let parts = read_parts(source, &tree, &wanted_parts(ptr))?;
    let document = if ptr.profile == MainProfile::Original {
        parts.need(part_paths::ORIGINAL)?.to_vec()
    } else {
        build_archive(&parts, ptr)?
    };
    let sha = sha256_hex(&document);
    info!("Emit profile: {}, sha={sha}", ptr.profile);
    if sha != ptr.hash {
        crate::error!("Hash mismatch. Expected: {}, Got: {sha} (profile={})", ptr.hash, ptr.profile);
        return Err(Error::new(format!(
            "rebuild does not match the committed hash (expected {}, got {sha}, profile={})",
            ptr.hash, ptr.profile
        )));
    }
    info!("Smudged {path}: profile={}, tree={}", ptr.profile, ptr.tree);
    Ok(document)
}

/// The document for `data`, the blob git hands the filter for `path`.
pub fn smudge_bytes(repo: &Repository, path: &str, data: &[u8], fetching: Fetching) -> Result<Vec<u8>> {
    info!("Smudging document: {path}");
    util::debug_fail("panic-smudge")?;
    if !pointer::is_pointer(data) {
        info!("Not a zippy pointer ({} bytes); passing through unchanged", data.len());
        return Ok(data.to_vec());
    }
    let shown = &*text::one_line(path);
    let ptr = str::from_utf8(data).map_err(Error::from).and_then(pointer::parse).map_err(|err| {
        crate::error!("Unreadable pointer for {shown}: {err}");
        let message = format!("{shown}: {err}");
        err.told_as(message)
    })?;
    rebuild(repo, &ptr, shown, fetching).inspect(|_| verified::add_text(repo, data)).map_err(|err| {
        if is_partial_clone(repo) {
            let message = format!(
                "this is a partial clone (--filter), which git zippy does not support yet: \
                 its parts are not fetched on demand. Clone without --filter. ({err})"
            );
            err.told_as(message)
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

/// A document that holds its pointer text, because it could not be rebuilt.
pub struct Failure {
    /// where it is in the working tree
    pub path: String,
    /// why
    pub error: Error,
}

/// What the filter prints once git is done: every document that holds its
/// pointer text instead, and what to do.
pub fn failure_report(failures: &[Failure]) -> String {
    let mut lines = vec![format!(
        "[zippy] {} document(s) could not be rebuilt; they hold their pointer text for now:",
        failures.len()
    )];
    for Failure { path, error } in failures {
        let mut reason = error.message.trim().lines().next().unwrap_or("Error").to_owned();
        if reason.chars().count() > 200 {
            reason = reason.chars().take(197).chain("...".chars()).collect();
        }
        lines.push(format!("[zippy]     {}: {}", text::one_line(path), text::one_line(&reason)));
    }
    if failures.iter().any(|failure| failure.error.kind == ErrorKind::OtherFormat) {
        lines.push(format!("[zippy]   {}", pointer::OTHER_FORMAT_HINT));
    }
    if failures.iter().any(|failure| failure.error.kind == ErrorKind::NoLogin) {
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
