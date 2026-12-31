//! The single-file filters, for a git without the long-running filter protocol
//! (before 2.11) or without `filter.zippy.process`.

use std::io::{self, Read as _, Write as _};

use crate::document::clean;
use crate::document::smudge::{self, Failure};
use crate::integration::{filter_process, setup};
use crate::pointer;
use crate::storage::container::{self, Fetching};
use crate::text;
use crate::{git, log, util};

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
            eprintln!("[zippy] {}: the document could not be read from git: {err}", text::one_line(path));
            return 1;
        }
    };
    let repo = match git::discover() {
        Ok(repo) => repo,
        Err(err) => {
            eprintln!("git-zippy clean: failed to clean {}: {err}", text::one_line(path));
            return 1;
        }
    };
    setup::ensure_repo(&git::workdir(&repo));
    match clean::clean_bytes(&repo, path, &data) {
        Ok(cleaned) => {
            filter_process::after_clean(&repo, cleaned.new.as_slice());
            let mut stdout = io::stdout().lock();
            if stdout.write_all(&cleaned.data).and_then(|()| stdout.flush()).is_err() {
                return 1;
            }
            0
        }
        Err(clean::CleanError::Refused(message)) => {
            eprintln!("git-zippy clean: {message}");
            1
        }
        Err(clean::CleanError::Failed(err)) => {
            crate::error!("{path}: could not be cleaned: {err}");
            eprintln!("git-zippy clean: failed to clean {}: {err}", text::one_line(path));
            1
        }
    }
}

/// The single-file smudge filter: never fails toward git.
pub fn smudge(file: Option<&str>) -> i32 {
    log::use_command("smudge");
    let path = file.unwrap_or("<unknown>");
    let data = read_stdin();
    let out = if pointer::is_pointer(&data) {
        // a panic is this document's failure too: the pointer text is written
        let result = util::guard(|| {
            let repo = git::discover()?;
            setup::ensure_repo(&git::workdir(&repo));
            util::best_effort(container::fold_tracking(&repo));
            smudge::smudge_bytes(&repo, path, &data, Fetching::EveryFewSeconds)
        });
        match result {
            Ok(bytes) => bytes,
            Err(err) => {
                crate::error!("{path}: could not be rebuilt: {err}");
                eprint!("{}", smudge::failure_report(&[Failure { path: path.to_owned(), error: err }]));
                data
            }
        }
    } else {
        data
    };
    let mut stdout = io::stdout().lock();
    util::best_effort(stdout.write_all(&out).and_then(|()| stdout.flush()));
    0
}
