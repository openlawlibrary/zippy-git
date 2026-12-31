//! The report on set-up and removal: one step for each thing that was changed.

use std::path::PathBuf;
use std::{fmt, io};

/// What set-up or removal did with one thing.
pub enum Outcome {
    /// A hook was written where there was none.
    Installed,
    /// Our own hook was written again.
    Updated,
    /// git-lfs's hook was replaced by ours, which runs it.
    ReplacedLfs,
    /// Somebody else's hook was replaced, because the user said so.
    Overwritten,
    /// A hook that earlier versions needed was removed.
    Retired,
    /// Somebody else's hook stays; it has to call ours.
    LeftAlone {
        /// the hook's file
        path: PathBuf,
        /// the line to add to it
        command: String,
    },
    /// A hook could not be written.
    NotWritten {
        /// the hook's file
        path: PathBuf,
        /// what the system said
        why: io::Error,
    },
    /// The user keeps the hooks elsewhere (`core.hooksPath`).
    KeptElsewhere,
    /// So many remotes were missing the parts at a fetch.
    RefspecsAdded(usize),
    /// Anything else, in words.
    Other(String),
}

impl Outcome {
    /// Whether it is as expected: the first filter run does not mention it.
    pub fn is_routine(&self) -> bool {
        matches!(self, Outcome::Installed | Outcome::Updated | Outcome::ReplacedLfs | Outcome::RefspecsAdded(0))
    }
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Outcome::Installed => f.write_str("installed"),
            Outcome::Updated => f.write_str("updated"),
            Outcome::ReplacedLfs => f.write_str("replaced git-lfs's (ours runs it)"),
            Outcome::Overwritten => f.write_str("overwritten (--force)"),
            Outcome::Retired => f.write_str("removed (no longer used)"),
            Outcome::LeftAlone { path, command } => {
                write!(f, "left alone: {} is not git-zippy's; add this line to it: {command}", path.display())
            }
            Outcome::NotWritten { path, why } => write!(f, "NOT installed: cannot write {}: {why}", path.display()),
            Outcome::KeptElsewhere => {
                f.write_str("skipped: core.hooksPath is set; add the git zippy hooks there by hand")
            }
            Outcome::RefspecsAdded(count) => write!(f, "{count} added"),
            Outcome::Other(text) => f.write_str(text),
        }
    }
}

/// One line of the report on set-up or removal.
pub struct Step {
    /// a hook's name, or what else it is about
    pub what: String,
    /// what was done
    pub outcome: Outcome,
}

impl Step {
    /// The step that did `outcome` with `what`.
    pub fn new(what: &str, outcome: Outcome) -> Step {
        Step { what: what.to_owned(), outcome }
    }
}
