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
use std::{env, result, str};

use git2::{ObjectType, Oid, Repository};

use crate::document::clean::plan::{Plan, UnpackedPlan, plan_document};
use crate::document::clean::tree::{split_matches, write_tree};
use crate::document::{part_paths, smudge, verified};
use crate::limits;
use crate::pointer::{self, Pointer, Recipe};
use crate::storage::container::{self, Fetching, StagedVersion};
use crate::storage::lfs;
use crate::text;
use crate::util::{self, Error, Result, sha256_hex};
use crate::{info, warning};

/// Set to anything: clean every document in full, even one the index already has.
pub const FULL_CLEAN_ENV: &str = "ZIPPY_FULL_CLEAN";

/// What git gets for a document that was unpacked: its parts tree and its pointer.
struct Stored {
    /// the tree with the parts
    tree: Oid,
    /// the text of the pointer
    text: String,
}

/// One document on its way into the repository.
struct Cleaner<'doc> {
    /// where its parts go
    repo: &'doc Repository,
    /// its path, for messages
    path: &'doc str,
    /// its content
    document: &'doc [u8],
    /// the SHA-256 of that
    hash: &'doc str,
    /// the extensions of the parts that go to LFS
    lfs_exts: &'doc BTreeSet<String>,
}

impl Cleaner<'_> {
    /// Stores the document: unpacked and proven to rebuild, or whole.
    fn store(&self) -> Result<Stored> {
        // Whatever goes wrong while describing the document (a zip nobody
        // foresaw, a bug), it is still stored: whole, and said so.
        let described = util::guard(|| {
            util::debug_fail("panic-clean")?;
            let stored = self.describe()?;
            // A pointer this large is not read back as one (the hooks would skip
            // it and its parts would never be published): entries with huge
            // extra fields or comments. The document is stored whole instead.
            if stored.text.len() > limits::MAX_POINTER_BYTES {
                let why = format!("its pointer would be larger than {} bytes", limits::MAX_POINTER_BYTES);
                return self.store_whole(&why);
            }
            self.checked(stored)
        });
        described.or_else(|err| self.store_whole(&format!("it could not be unpacked for rebuilding ({err})")))
    }

    /// The document's parts as a git tree and its pointer.
    fn describe(&self) -> Result<Stored> {
        match plan_document(self.document)? {
            Plan::Whole(reason) => {
                warning!("{}: stored whole: {reason}", self.path);
                eprintln!(
                    "[zippy] {}: stored whole, not unpacked for rebuilding, because {}",
                    text::one_line(self.path),
                    text::one_line(&reason)
                );
                self.write_original()
            }
            Plan::Unpacked(plan) => self.store_unpacked(&plan),
        }
    }

    /// The document as one blob, and a pointer that says so.
    fn write_original(&self) -> Result<Stored> {
        let files = vec![(part_paths::ORIGINAL.to_owned(), Cow::Borrowed(self.document))];
        let tree = write_tree(self.repo, files, &[], self.lfs_exts)?;
        Ok(Stored { tree, text: pointer::write(&Pointer::original(tree, self.hash.to_owned()))? })
    }

    /// The parts tree and the pointer of a document that can be rebuilt from its parts.
    #[expect(clippy::indexing_slicing, reason = "The plan's entry numbers were counted from its items")]
    fn store_unpacked(&self, plan: &UnpackedPlan) -> Result<Stored> {
        let items = &plan.items;
        let mut files: Vec<(String, Cow<[u8]>)> =
            plan.parts.iter().map(|(path, n)| (path.clone(), Cow::Borrowed(items[*n].raw()))).collect();
        for (&i, residual) in &plan.residuals {
            files.push((part_paths::residual_path(i, &items[i].entry), Cow::Borrowed(&*residual.patch)));
        }
        let mut opaque = 0;
        let mut reasons: BTreeSet<String> = BTreeSet::new();
        for (i, item) in items.iter().enumerate() {
            if let Some(why) = &item.opaque {
                files.push((part_paths::opaque_path(i), Cow::Borrowed(item.comp)));
                reasons.insert(format!("{}: {why}", item.entry.name));
                opaque += 1;
            }
        }
        if opaque > 0 {
            warning!(
                "{}: {opaque} part(s) kept as stored, they cannot be unpacked: {}",
                self.path,
                reasons.into_iter().collect::<Vec<_>>().join("; ")
            );
        }
        if let Some(bytes) = &plan.layout {
            files.push((part_paths::LAYOUT.to_owned(), Cow::Borrowed(&**bytes)));
        }
        if !plan.residuals.is_empty() {
            let size: usize = plan.residuals.values().map(|residual| residual.patch.len()).sum();
            let comp: usize = plan.residuals.keys().map(|&i| items[i].comp.len()).sum();
            let causes: BTreeSet<&str> = plan.residuals.values().map(|residual| residual.why.as_str()).collect();
            warning!(
                "{}: {} part(s) with a residual ({} of {} compressed bytes): {}",
                self.path,
                plan.residuals.len(),
                thousands(size),
                thousands(comp),
                causes.into_iter().collect::<Vec<_>>().join("; ")
            );
        }
        let tree = write_tree(self.repo, files, &plan.dirs, self.lfs_exts)?;
        let pointer = Pointer {
            entries: items.iter().map(|item| item.entry.clone()).collect(),
            profile: plan.profile,
            fallback: plan.fallback.clone(),
            archive_comment: plan.comment.to_vec(),
            layout: plan.layout.is_some(),
            ..Pointer::original(tree, self.hash.to_owned())
        };
        let count = |kind: fn(&Recipe) -> bool| items.iter().filter(|item| kind(&item.entry.recipe)).count();
        info!(
            "{} entries, profile {}, {} deduced, {} with preflate data, {} with a residual",
            items.len(),
            plan.profile,
            count(|recipe| matches!(recipe, Recipe::Model { model: _, residual: false })),
            count(|recipe| matches!(recipe, Recipe::Preflate(_))),
            plan.residuals.len()
        );
        Ok(Stored { tree, text: pointer::write(&pointer)? })
    }

    /// The pointer clean is about to hand to git, proven: the document is rebuilt
    /// from the stored parts tree and the pointer text exactly as a checkout
    /// would do it, and must come out with the same sha256. A pointer that fails
    /// is replaced by one that stores the document whole, so no pointer that
    /// cannot be checked out leaves this function.
    fn checked(&self, stored: Stored) -> Result<Stored> {
        match util::debug_fail("rebuild").and_then(|()| self.prove(&stored)) {
            Ok(()) => Ok(stored),
            Err(err) => self.store_whole(&format!("its rebuild check failed ({err})")),
        }
    }

    /// Rebuilds the document from what was stored for it; an error when that is not the same.
    fn prove(&self, stored: &Stored) -> Result<()> {
        smudge::rebuild(self.repo, &pointer::parse(&stored.text)?, self.path, Fetching::OncePerProcess)?;
        verified::add_text(self.repo, stored.text.as_bytes());
        Ok(())
    }

    /// The document as one blob (PROFILE original), read back before it is
    /// trusted. The last resort: costs what plain git would, loses nothing.
    fn store_whole(&self, why: &str) -> Result<Stored> {
        let display = self.path;
        let stored = self.write_original().map_err(|err| {
            Error::new(format!("{display} could not be stored ({err}); it was to be stored whole, because {why}"))
        })?;
        crate::error!("{display}: stored whole: {why}");
        eprintln!(
            "[zippy] {}: stored whole, because {}. Please report this document's producer.",
            text::one_line(display),
            text::one_line(why)
        );
        self.prove(&stored)
            .map_err(|err| Error::new(format!("the stored copy of {display} does not read back: {err}")))?;
        Ok(stored)
    }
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
fn kept_pointer(repo: &Repository, path: &str, doc_hash: &str, exts: &BTreeSet<String>) -> Option<Vec<u8>> {
    if env::var_os(FULL_CLEAN_ENV).is_some_and(|value| !value.is_empty()) {
        return None;
    }
    let result: Result<Option<Vec<u8>>> = (|| {
        let index = repo.index()?;
        let Some(entry) = index.get_path(Path::new(path), 0) else { return Ok(None) };
        let odb = repo.odb()?;
        let (size, kind) = odb.read_header(entry.id)?;
        if kind != ObjectType::Blob || size > limits::MAX_POINTER_BYTES {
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
        let Ok(tree) = repo.find_tree(ptr.tree) else { return Ok(None) };
        if !split_matches(repo, &tree, exts, "")? {
            return Ok(None);
        }
        // The HASH line is the pointer's own claim, and the pointer may have
        // come with a commit: it is kept only once it has rebuilt this
        // document here. Otherwise a pointer that names the document's hash
        // and someone else's parts would make this add a silent no-op.
        if !verified::contains(repo, entry.id) {
            // guarded: a pointer whose rebuild panics is one that does not rebuild
            let rebuilt = util::guard(|| {
                util::debug_fail("panic-kept")?;
                smudge::rebuild(repo, &ptr, path, Fetching::OncePerProcess)
            });
            if rebuilt.is_err() {
                warning!(
                    "{path}: the pointer in the index names this document's hash but does not rebuild it; cleaning it again"
                );
                return Ok(None);
            }
            verified::add(repo, entry.id);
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

/// What git gets for a document.
pub struct Cleaned {
    /// the content for the index: a pointer, or the document itself when it stays as it is
    pub data: Vec<u8>,
    /// the version that was stored for it, when it is a new one
    pub new: Option<StagedVersion>,
}

impl Cleaned {
    /// Content that refers to nothing new.
    fn as_before(data: Vec<u8>) -> Cleaned {
        Cleaned { data, new: None }
    }
}

/// The pointer for `document`, the content of `path` that git handed the filter.
pub fn clean_bytes(repo: &Repository, path: &str, document: &[u8]) -> result::Result<Cleaned, CleanError> {
    // Windows callers may pass backslashes; elsewhere a backslash is an
    // ordinary character of the name and must stay one for the index lookup.
    let rel_path = if cfg!(windows) { path.replace('\\', "/") } else { path.to_owned() };
    info!("Cleaning {rel_path}: {} bytes", document.len());
    if pointer::is_pointer(document) {
        if is_index_pointer(repo, &rel_path, document) {
            info!("{rel_path}: holds the index's pointer text, kept as it is");
            return Ok(Cleaned::as_before(document.to_vec()));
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
    if is_plain_in_index(repo, &rel_path, document) {
        info!("{rel_path}: committed as the document itself and unchanged; left as it is (git zippy convert)");
        return Ok(Cleaned::as_before(document.to_vec()));
    }
    let lfs_exts = lfs::extensions_for(repo, &rel_path);
    if !lfs_exts.is_empty() {
        info!("Parts with extensions {:?} go to LFS", lfs_exts.iter().collect::<Vec<_>>());
    }
    let hash = sha256_hex(document);
    if let Some(kept) = kept_pointer(repo, &rel_path, &hash, &lfs_exts) {
        info!("{rel_path}: unchanged (HASH {hash}), kept the pointer in the index");
        return Ok(Cleaned::as_before(kept));
    }
    let stored = Cleaner { repo, path, document, hash: &hash, lfs_exts: &lfs_exts }.store()?;
    info!("Wrote pointer for {rel_path}: tree={} hash={hash}", stored.tree);
    let data = stored.text.into_bytes();
    let pointer = Oid::hash_object(ObjectType::Blob, &data).map_err(Error::from)?;
    Ok(Cleaned { data, new: Some(StagedVersion { pointer, tree: stored.tree }) })
}

/// Adds what clean stored to refs/zippy/staged; a failure costs only the protection.
pub fn record_new_versions(repo: &Repository, versions: &[StagedVersion]) {
    if versions.is_empty() {
        return;
    }
    if let Err(err) = container::record_staged(repo, versions) {
        warning!("could not record {} parts tree(s) in refs/zippy/staged: {err}", versions.len());
        eprintln!(
            "[zippy] warning: could not protect {} new document version(s) from 'git gc' ({err}); commit and push them soon",
            versions.len()
        );
    }
}

#[cfg(test)]
mod tests;
