//! Known gaps, written as the behaviour we want. Each has to fail today; the
//! day a change fixes one, its test says so, and `should_panic` goes.

use crate::framework::*;

/// Accepted: a clone from a local path does not bring refs/zippy/parts until
/// the next fetch.
#[test]
#[should_panic(expected = "zippy verify origin/main -> exit 1")]
fn clone_from_a_local_path_verifies() {
    let (scenario, _p) = pushed(Pushed::default());
    let path = scenario.origin.path.to_str().unwrap().to_string();
    let local = scenario.clone_from(&path, "local", &[], &[]);
    checks::verify(&local, &["origin/main"]);
}

/// A git server with its default configuration sends every unchanged part of
/// an edited document again. The client cannot change that: set
/// pack.useSparse=false or keep bitmaps on the server.
#[test]
#[should_panic(expected = "budget 12000")]
fn one_character_fetch_size_from_a_default_server() {
    let (scenario, p) = pushed(Pushed { lfs: Lfs::No, ..Pushed::docs(&[("big.docx", "large")]) });
    let sent = crate::collaboration::one_character_fetch(&scenario, &p);
    assert!(sent <= 12_000, "fetch brought {sent} bytes, budget 12000");
}
