//! The ways git can run zippy's filters, each through the operations that run
//! them for many documents.

use crate::framework::git::is_pointer;
use crate::framework::*;
use crate::roundtrip::many;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// The long-running filter, one document after another.
    Process,
    /// Delayed checkout for every document, on 4 threads whatever the machine
    /// has.
    Delayed,
    /// The same, every document in a temporary file instead of in memory.
    Spill,
    /// Rebuilt in several processes (`ZIPPY_POOL`).
    Processes,
    /// One process per document: a configuration without
    /// filter.zippy.process.
    Single,
}

fn use_mode(scenario: &Scenario, mode: Mode) {
    let origin = &scenario.origin;
    if matches!(mode, Mode::Process | Mode::Single) {
        origin.set_env("ZIPPY_JOBS", "1");
    } else {
        origin.set_env("ZIPPY_JOBS", "4");
        origin.set_env("ZIPPY_DELAY_MIN", "0");
    }
    match mode {
        Mode::Spill => origin.set_env("ZIPPY_DELAY_MEMORY", "0"),
        Mode::Processes => origin.set_env("ZIPPY_POOL", "process"),
        Mode::Single => scenario.single_filter(),
        _ => {}
    }
}

/// Edit, branch switch, reset --hard, checkout of deleted files, status after
/// a touch, and a new clone.
fn many_documents(mode: Mode) {
    let (scenario, p) = pushed(many());
    use_mode(&scenario, mode);
    let paths = p.documents("HEAD");
    p.create_branch("edited");
    paths.iter().for_each(|path| drop(p.edit(path)));
    p.commit("edit all");
    let edited: Vec<_> = paths.iter().map(|path| p.read(path)).collect();

    p.checkout("main");
    checks::worktree(&p);
    p.reset_hard("edited");
    assert_eq!(checks::worktree(&p), 12);
    assert!(paths.iter().zip(&edited).all(|(path, data)| p.read(path) == *data));

    paths.iter().for_each(|path| p.remove(path));
    p.run(&["checkout", "--", "."]);
    checks::worktree(&p);

    p.touch_documents();
    checks::status_clean(&p);
    p.run(&["branch", "-q", "-M", "edited"]);
    p.push();
    checks::fresh_clone(&scenario);
}

cases! { many_documents:
    process => (Mode::Process),
    delayed => (Mode::Delayed),
    spill => (Mode::Spill),
    processes => (Mode::Processes),
    single => (Mode::Single),
}

/// Documents that cannot be rebuilt (their images are in neither the local LFS
/// store nor a reachable origin) hold their pointer text. Every other document
/// is written, the git command finishes, the failures are reported together,
/// and `git zippy checkout` rebuilds them once the cause is gone.
fn failed_documents_do_not_stop_the_others(mode: Mode) {
    let docs = [("a.docx", "with_image"), ("b.docx", "text"), ("c.docx", "with_image"), ("d.docx", "text")];
    let (scenario, p) = pushed(Pushed::docs(&docs));
    use_mode(&scenario, mode);
    p.create_branch("edited");
    docs.iter().for_each(|(path, _)| drop(p.edit(path)));
    let edited = p.commit("edit all");
    let read = || docs.map(|(path, _)| p.read(path));
    let expected = read();
    p.checkout("main");
    env::remove_all(&p.path.join(".git/lfs/objects"));
    let said = p.offline(|| p.run(&["switch", "-q", "edited"])).stderr();
    assert_eq!((p.head(), p.current_branch()), (edited, "edited".into()));
    for ((path, kind), data) in docs.iter().zip(&expected) {
        if *kind == "text" {
            assert!(p.read(path) == *data, "{path}");
        } else {
            assert!(is_pointer(&p.read(path)));
            checks::holds_pointer_text(&p, path);
            assert!(said.contains(path), "{said}");
        }
    }
    assert!(said.contains("git zippy checkout"), "{said}");
    if mode != Mode::Single {
        assert!(said.contains("2 document(s) could not be rebuilt"), "{said}");
    }
    checks::status_clean(&p);
    let report = p.try_run(&["zippy", "verify"]);
    assert!(!report.ok() && report.stdout().contains("POINTER TEXT  a.docx"), "{report}");

    p.run(&["zippy", "checkout"]); // online again: LFS fetches the images
    assert!(read() == expected);
    checks::status_clean(&p);
    p.run(&["zippy", "verify"]); // without a revision: the working tree too
}

cases! { failed_documents_do_not_stop_the_others:
    process => (Mode::Process),
    delayed => (Mode::Delayed),
    spill => (Mode::Spill),
    processes => (Mode::Processes),
    single => (Mode::Single),
}

/// A normal add and checkout write no log file; `ZIPPY_LOG=debug` does.
#[test]
fn logs_only_on_request() {
    let (_scenario, p) = pushed(Pushed::default());
    let logs = ["zippy_clean.log", "zippy_smudge.log"];
    let edit_and_check_out = || {
        p.edit_and_commit("a.docx", "edit");
        p.remove("a.docx");
        p.run(&["checkout", "--", "a.docx"]);
    };
    edit_and_check_out();
    assert!(logs.iter().all(|l| !p.exists(l)));
    p.set_env("ZIPPY_LOG", "debug");
    edit_and_check_out();
    assert!(p.read_text(logs[0]).contains("Cleaning a.docx"));
    assert!(p.read_text(logs[1]).contains("Smudging document: a.docx"));
    checks::worktree(&p);
}
