//! What the tests are written with. Everything goes through the command line
//! (`git ...`, `git zippy ...`) and is read back the same way.

pub mod checks;
pub mod container;
pub mod documents;
pub mod env;
pub mod git;
pub mod lfs_server;
pub mod random;
pub mod scenario;
pub mod tasks;
pub mod zip;

pub use documents::{document, not_a_zip};
pub use env::{TestDir, fault_injection_build};
pub use git::{Output, Repo, sha256};
pub use scenario::{Client, Lfs, Pushed, Scenario, pushed};
