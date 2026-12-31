//! The parts container: git refs that keep parts trees alive and carry them to
//! other clones. `refs/zippy/parts` holds what is published, `refs/zippy/local`
//! what is committed here and not published, `refs/zippy/staged` what is
//! cleaned and not committed. Also the hooks, sync, prune and verify.

mod fetch;
mod hooks;
mod local;
mod prune;
mod publish;
mod refs;
mod scan;
mod sync;
mod tracking;
mod trees;
mod verify;

pub use fetch::{FETCH_NOW_ENV, Fetching, fetch_for_tree};
pub use hooks::{own_push, post_commit, pre_push};
pub use local::{StagedVersion, record_staged};
pub use prune::{Pruned, prune};
pub use sync::sync_command;
pub use tracking::fold_tracking;
pub use trees::{commit_at, leaves};
pub use verify::verify;

/// Every parts tree this clone has published or seen published. On a remote,
/// the ref of this name is the container that others fetch.
pub const REF: &str = "refs/zippy/parts";

/// Parts trees of commits made here that are not in `REF` yet.
pub const LOCAL: &str = "refs/zippy/local";

/// Parts trees of documents that were cleaned but not committed yet.
pub const STAGED: &str = "refs/zippy/staged";

/// Tell the user something, on stderr.
pub fn log(msg: &str) {
    eprintln!("[zippy] {msg}");
}

#[cfg(test)]
mod tests;
