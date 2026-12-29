//! The single-file filters, for a git without the long-running filter protocol
//! (before 2.11) or without `filter.zippy.process`.

use std::env;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic;

use crate::document::{clean, pointer, smudge};
use crate::integration::{filter_process, setup};
use crate::storage::container;
use crate::{log, util};

/// Standard input up to its end, or up to an error.
pub fn read_stdin() -> Vec<u8> {
    let mut bytes = Vec::new();
    util::best_effort(io::stdin().lock().read_to_end(&mut bytes));
    bytes
}

/// For clean: half a document must not be stored as the document.
fn read_stdin_whole() -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    io::stdin().lock().read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The working tree of `repo`; the current folder when it has none.
fn workdir_of(repo: &git2::Repository) -> PathBuf {
    repo.workdir().map_or_else(|| env::current_dir().unwrap_or_default(), Path::to_path_buf)
}

/// The single-file clean filter (git < 2.11, or no filter.zippy.process).
pub fn clean(file: Option<&str>) -> i32 {
    log::use_command("clean");
    let Some(path) = file else {
        crate::error!("No path argument; git passes one via %f in the filter definition.");
        eprintln!("usage: git zippy clean PATH   (git runs this; the document comes on standard input)");
        return 1;
    };
    let data = match read_stdin_whole() {
        Ok(bytes) => bytes,
        Err(err) => {
            eprintln!("[zippy] {}: the document could not be read from git: {err}", util::quote(path));
            return 1;
        }
    };
    let repo = match filter_process::discover() {
        Ok(repo) => repo,
        Err(err) => {
            eprintln!("git-zippy clean: failed to clean {}: {err}", util::quote(path));
            return 1;
        }
    };
    setup::ensure_repo(&workdir_of(&repo));
    match clean::clean_bytes(&repo, path, &data) {
        Ok(out) => {
            clean::record_new_trees(&repo);
            util::best_effort(container::fold_tracking(&repo));
            let mut so = io::stdout().lock();
            if so.write_all(&out).and_then(|()| so.flush()).is_err() {
                return 1;
            }
            0
        }
        Err(clean::CleanError::Refused(message)) => {
            eprintln!("git-zippy clean: {message}");
            1
        }
        Err(clean::CleanError::Failed(err)) => {
            crate::error!("Unhandled exception: {err}");
            eprintln!("git-zippy clean: failed to clean {}: {err}", util::quote(path));
            1
        }
    }
}

/// The single-file smudge filter: never fails toward git.
pub fn smudge(file: Option<&str>) -> i32 {
    log::use_command("smudge");
    container::ONE_DOCUMENT.store(true, atomic::Ordering::Relaxed);
    let path = file.unwrap_or("<unknown>");
    let data = read_stdin();
    let out = if pointer::is_pointer(&data) {
        // a panic is this document's failure too: the pointer text is written
        let result = util::guard(|| {
            let repo = filter_process::discover()?;
            setup::ensure_repo(&workdir_of(&repo));
            util::best_effort(container::fold_tracking(&repo));
            smudge::smudge_bytes(Some(&repo), path, &data)
        });
        match result {
            Ok(bytes) => bytes,
            Err(err) => {
                crate::error!("Unhandled exception: {err}");
                eprint!("{}", smudge::failure_report(&[(path.to_owned(), err.0)]));
                data
            }
        }
    } else {
        data
    };
    let mut so = io::stdout().lock();
    util::best_effort(so.write_all(&out).and_then(|()| so.flush()));
    0
}
