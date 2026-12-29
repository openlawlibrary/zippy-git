//! A document becomes a parts tree plus a text pointer.
//! The tiers, in order: profile, deduced model, preflate corrections,
//! closest model + residual; a zip nothing can describe is stored whole.

mod archive;
mod plan;
mod profile;
mod tiers;
mod tree;

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Mutex;
use std::{env, mem, result, str};

use git2::{ObjectType, Oid, Repository};

use crate::document::clean::plan::{Plan, PointerPlan, plan_document, pointer_entries};
use crate::document::clean::tree::{split_matches, write_tree};
use crate::document::{cache, pointer, smudge, ziplayout};
use crate::integration::setup;
use crate::storage::{container, lfs};
use crate::text;
use crate::util::{self, Error, Result, sha256_hex};
use crate::{info, warning};

/// Set to anything: clean every document in full, even one the index already has.
pub const FULL_CLEAN_ENV: &str = "ZIPPY_FULL_CLEAN";

/// The document's parts as a git tree and its pointer. On an error the caller
/// stores the document whole.
pub fn store_document(
    repo: &Repository,
    buf: &[u8],
    doc_hash: &str,
    lfs_exts: &BTreeSet<String>,
    display: &str,
) -> Result<(Oid, String)> {
    match plan_document(buf)? {
        Plan::Original { reason, mut parts, dirs } => {
            warning!("{display}: stored whole: {reason}");
            eprintln!(
                "[zippy] {}: stored whole, not unpacked for rebuilding, because {}",
                text::one_line(display),
                text::one_line(&reason)
            );
            parts.push((ziplayout::ORIGINAL.to_owned(), Cow::Borrowed(buf)));
            let tree = write_tree(repo, parts, &dirs, lfs_exts)?;
            let text = pointer::write(&tree.to_string(), doc_hash, pointer::ORIGINAL_PROFILE, &[], None, b"", false)?;
            Ok((tree, text))
        }
        Plan::Pointer(plan) => store_unpacked(repo, &plan, doc_hash, lfs_exts, display),
    }
}

/// The parts tree and the pointer of a document that can be rebuilt from its parts.
#[expect(clippy::indexing_slicing, reason = "The plan's entry numbers were counted from its items")]
fn store_unpacked(
    repo: &Repository,
    plan: &PointerPlan,
    doc_hash: &str,
    lfs_exts: &BTreeSet<String>,
    display: &str,
) -> Result<(Oid, String)> {
    let items = &plan.items;
    let mut files: Vec<(String, Cow<[u8]>)> =
        plan.parts.iter().map(|(path, n)| (path.clone(), Cow::Borrowed(items[*n].raw()))).collect();
    for (&i, (_, patch, _)) in &plan.residual {
        files.push((ziplayout::residual_path(i, &items[i].name, items[i].part), Cow::Borrowed(&**patch)));
    }
    let mut opaque = 0;
    let mut reasons: BTreeSet<String> = BTreeSet::new();
    for (i, it) in items.iter().enumerate() {
        if let Some(why) = &it.opaque {
            files.push((ziplayout::opaque_path(i), Cow::Borrowed(it.comp)));
            reasons.insert(format!("{}: {why}", it.name));
            opaque += 1;
        }
    }
    if opaque > 0 {
        warning!(
            "{display}: {} part(s) kept as stored, they cannot be unpacked: {}",
            opaque,
            reasons.into_iter().collect::<Vec<_>>().join("; ")
        );
    }
    if let Some(bytes) = &plan.layout {
        files.push((ziplayout::LAYOUT.to_owned(), Cow::Borrowed(&**bytes)));
    }
    if !plan.residual.is_empty() {
        let size: usize = plan.residual.values().map(|residual| residual.1.len()).sum();
        let comp: usize = plan.residual.keys().map(|&i| items[i].comp.len()).sum();
        let causes: BTreeSet<&str> = plan.residual.values().map(|residual| residual.2.as_str()).collect();
        warning!(
            "{display}: {} part(s) with a residual ({} of {} compressed bytes): {}",
            plan.residual.len(),
            thousands(size),
            thousands(comp),
            causes.into_iter().collect::<Vec<_>>().join("; ")
        );
    }
    let tree = write_tree(repo, files, &plan.dirs, lfs_exts)?;
    let entries = pointer_entries(plan);
    info!(
        "{} entries, profile {}, {} deduced, {} with preflate data, {} with a residual",
        entries.len(),
        plan.profile,
        plan.models.len(),
        plan.corrections.len(),
        plan.residual.len()
    );
    let text = pointer::write(
        &tree.to_string(),
        doc_hash,
        &plan.profile,
        &entries,
        plan.fallback.as_deref(),
        &plan.comment,
        plan.layout.is_some(),
    )?;
    Ok((tree, text))
}

/// A number with commas between the thousands, for messages.
fn thousands(n: usize) -> String {
    let text = n.to_string();
    let mut out = String::new();
    for (i, ch) in text.chars().enumerate() {
        if i > 0 && (text.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// The index's pointer for `path` when it describes exactly these bytes.
pub fn kept_pointer(repo: &Repository, path: &str, doc_hash: &str, exts: &BTreeSet<String>) -> Option<Vec<u8>> {
    if env::var_os(FULL_CLEAN_ENV).is_some_and(|value| !value.is_empty()) {
        return None;
    }
    let result: Result<Option<Vec<u8>>> = (|| {
        let index = repo.index()?;
        let Some(entry) = index.get_path(Path::new(path), 0) else { return Ok(None) };
        let odb = repo.odb()?;
        let (size, kind) = odb.read_header(entry.id)?;
        if kind != ObjectType::Blob || size > crate::MAX_POINTER_BYTES {
            return Ok(None);
        }
        let blob = repo.find_blob(entry.id)?;
        let data = blob.content();
        if !pointer::is_pointer(data) {
            return Ok(None);
        }
        let text = str::from_utf8(data)?;
        let ptr = pointer::parse(text)?;
        if ptr.hash != doc_hash {
            return Ok(None);
        }
        let Ok(oid) = Oid::from_str(&ptr.tree) else { return Ok(None) };
        let Ok(tree) = repo.find_tree(oid) else { return Ok(None) };
        if !split_matches(repo, &tree, exts, "")? {
            return Ok(None);
        }
        // The HASH line is the pointer's own claim, and the pointer may have
        // come with a commit: it is kept only once it has rebuilt this
        // document here. Otherwise a pointer that names the document's hash
        // and someone else's parts would make this add a silent no-op.
        if !cache::is_verified(repo, entry.id) {
            // guarded: a pointer whose rebuild panics is one that does not rebuild
            let rebuilt = util::guard(|| {
                util::debug_fail("panic-kept")?;
                smudge::recreate_docx(repo, &ptr, path)
            });
            if rebuilt.is_err() {
                warning!(
                    "{path}: the pointer in the index names this document's hash but does not rebuild it; cleaning it again"
                );
                return Ok(None);
            }
            cache::mark_verified(repo, entry.id);
        }
        Ok(Some(data.to_vec()))
    })();
    result.ok().flatten()
}

/// Whether `data` is the very pointer the index has for this path.
fn is_index_pointer(repo: &Repository, rel_path: &str, data: &[u8]) -> bool {
    let Ok(index) = repo.index() else { return false };
    let Some(entry) = index.get_path(Path::new(rel_path), 0) else { return false };
    Oid::hash_object(ObjectType::Blob, data).is_ok_and(|oid| oid == entry.id)
}

/// Set to anything: also unpack documents that git holds as themselves.
pub const CONVERT_ENV: &str = "ZIPPY_CONVERT_PLAIN";

/// A document that git already holds as itself, not as a pointer: it was
/// committed where zippy was not installed (another machine, a web upload,
/// history from before zippy). While its bytes are the ones in the index it
/// stays as it is, so no clone shows it modified and old history needs no
/// rewrite; the first real change sends it through the whole process.
/// `git zippy convert` (`ZIPPY_CONVERT_PLAIN=1`) and `ZIPPY_FULL_CLEAN` turn
/// this off.
fn is_plain_in_index(repo: &Repository, rel_path: &str, data: &[u8]) -> bool {
    let off = |name: &str| env::var_os(name).is_some_and(|value| !value.is_empty());
    if off(CONVERT_ENV) || off(FULL_CLEAN_ENV) {
        return false;
    }
    let Ok(index) = repo.index() else { return false };
    let Some(entry) = index.get_path(Path::new(rel_path), 0) else { return false };
    // the size first: hashing a large document only to find it was edited would be waste
    let same_size = repo
        .odb()
        .and_then(|odb| odb.read_header(entry.id))
        .is_ok_and(|(size, kind)| kind == ObjectType::Blob && size == data.len());
    same_size && Oid::hash_object(ObjectType::Blob, data).is_ok_and(|oid| oid == entry.id)
}

/// "0" turns off the rebuild of each new pointer.
pub const VERIFY_ENV: &str = "ZIPPY_VERIFY_CLEAN";

/// The pointer clean is about to hand to git, proven: the document is rebuilt
/// from the stored parts tree and the pointer text exactly as a checkout
/// would do it, and must come out with the same sha256. A pointer that fails
/// is replaced by one that stores the document whole, so no pointer that
/// cannot be checked out leaves this function. `ZIPPY_VERIFY_CLEAN=0` skips
/// the rebuild (each tier has compared its own bytes already).
fn checked(
    repo: &Repository,
    docx: &[u8],
    doc_hash: &str,
    lfs_exts: &BTreeSet<String>,
    display: &str,
    tree: Oid,
    text: String,
) -> Result<(Oid, String)> {
    let verify = env::var(VERIFY_ENV).map_or(true, |value| value != "0");
    let result = pointer::parse(&text).and_then(|ptr| {
        if verify {
            util::debug_fail("rebuild")?;
            smudge::recreate_docx(repo, &ptr, display)?;
            cache::mark_verified_text(repo, text.as_bytes());
        }
        Ok(())
    });
    let Err(err) = result else { return Ok((tree, text)) };
    store_whole(repo, docx, doc_hash, lfs_exts, display, &format!("its rebuild check failed ({err})"))
}

/// The document as one blob (PROFILE original), read back before it is
/// trusted. The last resort: costs what plain git would, loses nothing.
fn store_whole(
    repo: &Repository,
    docx: &[u8],
    doc_hash: &str,
    lfs_exts: &BTreeSet<String>,
    display: &str,
    why: &str,
) -> Result<(Oid, String)> {
    let tree = write_tree(repo, vec![(ziplayout::ORIGINAL.to_owned(), Cow::Borrowed(docx))], &[], lfs_exts).map_err(
        |err| Error(format!("{display} could not be stored ({err}); it was to be stored whole, because {why}")),
    )?;
    crate::error!("{display}: stored whole: {why}");
    eprintln!(
        "[zippy] {}: stored whole, because {}. Please report this document's producer.",
        text::one_line(display),
        text::one_line(why)
    );
    let text = pointer::write(&tree.to_string(), doc_hash, pointer::ORIGINAL_PROFILE, &[], None, b"", false)?;
    let ptr = pointer::parse(&text)?;
    smudge::recreate_docx(repo, &ptr, display)
        .map_err(|err| Error(format!("the stored copy of {display} does not read back: {err}")))?;
    cache::mark_verified_text(repo, text.as_bytes());
    Ok((tree, text))
}

/// Why clean gives git no content for a path.
pub enum CleanError {
    /// The file must not be stored as it is; the text says what to do.
    Refused(String),
    /// Something went wrong.
    Failed(Error),
}

impl From<Error> for CleanError {
    fn from(err: Error) -> Self {
        CleanError::Failed(err)
    }
}

/// (pointer blob oid, parts tree oid) written by this process, not recorded yet.
pub static NEW_TREES: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// The pointer for `docx`, the content of `path` that git handed the filter.
pub fn clean_bytes(repo: &Repository, path: &str, docx: &[u8]) -> result::Result<Vec<u8>, CleanError> {
    // Windows callers may pass backslashes; elsewhere a backslash is an
    // ordinary character of the name and must stay one for the index lookup.
    let rel_path = if cfg!(windows) { path.replace('\\', "/") } else { path.to_owned() };
    info!("Cleaning {rel_path}: {} bytes", docx.len());
    cache::set_repo(repo.path());
    if pointer::is_pointer(docx) {
        if is_index_pointer(repo, &rel_path, docx) {
            info!("{rel_path}: holds the index's pointer text, kept as it is");
            return Ok(docx.to_vec());
        }
        crate::error!("{path}: worktree file is a pointer, not a document");
        return Err(CleanError::Refused(format!(
            "{path} contains pointer text, not a document, and it is not the pointer stored for this path.\n\
             Restore the files that still hold their own pointers with:\n      git zippy checkout\n\
             or this one alone: rm -f -- {quoted} && git checkout -- {quoted}",
            path = text::one_line(path),
            quoted = text::command_word(path)
        )));
    }
    if is_plain_in_index(repo, &rel_path, docx) {
        info!("{rel_path}: committed as the document itself and unchanged; left as it is (git zippy convert)");
        return Ok(docx.to_vec());
    }
    let lfs_exts = lfs::extensions_for(repo, &rel_path);
    if !lfs_exts.is_empty() {
        info!("Parts with extensions {:?} go to LFS", lfs_exts.iter().collect::<Vec<_>>());
    }
    let hash = sha256_hex(docx);
    if let Some(kept) = kept_pointer(repo, &rel_path, &hash, &lfs_exts) {
        info!("{rel_path}: unchanged (HASH {hash}), kept the pointer in the index");
        return Ok(kept);
    }
    // Whatever goes wrong while describing the document (a zip nobody
    // foresaw, a bug), it is still stored: whole, and said so.
    let described = util::guard(|| {
        util::debug_fail("panic-clean")?;
        let (tree, text) = store_document(repo, docx, &hash, &lfs_exts, path)?;
        // A pointer this large is not read back as one (the hooks would skip
        // it and its parts would never be published): entries with huge
        // extra fields or comments. The document is stored whole instead.
        if text.len() > crate::MAX_POINTER_BYTES {
            return store_whole(
                repo,
                docx,
                &hash,
                &lfs_exts,
                path,
                &format!("its pointer would be larger than {} bytes", crate::MAX_POINTER_BYTES),
            );
        }
        checked(repo, docx, &hash, &lfs_exts, path, tree, text)
    });
    let (tree, text) = match described {
        Ok(value) => value,
        Err(err) => store_whole(
            repo,
            docx,
            &hash,
            &lfs_exts,
            path,
            &format!("it could not be unpacked for rebuilding ({err})"),
        )?,
    };
    info!("Wrote pointer for {rel_path}: tree={tree} hash={hash}");
    let data = text.into_bytes();
    let blob = Oid::hash_object(ObjectType::Blob, &data).map_err(Error::from)?;
    util::lock(&NEW_TREES).push((blob.to_string(), tree.to_string()));
    Ok(data)
}

/// Add `NEW_TREES` to refs/zippy/staged; a failure costs only the protection.
pub fn record_new_trees(repo: &Repository) {
    let trees: Vec<(String, String)> = mem::take(&mut *util::lock(&NEW_TREES));
    if trees.is_empty() {
        return;
    }
    if let Err(err) = container::record_staged(repo, &trees) {
        warning!("could not record {} parts tree(s) in refs/zippy/staged: {}", trees.len(), err);
        eprintln!(
            "[zippy] warning: could not protect {} new document version(s) from 'git gc' ({err}); commit and push them soon",
            trees.len()
        );
    }
    if let Some(wd) = repo.workdir() {
        setup::warn_if_hooks_inactive(wd);
    }
}

#[cfg(test)]
mod tests;
