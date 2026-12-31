//! git features the other tests do not reach: other ways to clone, linked
//! worktrees, revert and restore, archive, file modes and symlinks, bisect,
//! sparse checkout, patches and bundles, and zippy's environment variables set to nonsense. The
//! working tree always holds the exact bytes, and what is pushed checks out.

use crate::data_safety::worktree;
use crate::framework::*;

fn two_versions() -> (Scenario, Client) {
    let (scenario, p) = pushed(Pushed::default());
    p.edit_and_commit("a.docx", "v2");
    p.push();
    (scenario, p)
}

fn other_clones(option: &[&str]) {
    let (scenario, _p) = two_versions();
    let clone = scenario.clone_with("c", option, &[]);
    if option == ["--mirror"] {
        checks::verify(&clone, &["main"]); // it is bare
        return;
    }
    assert_eq!(checks::worktree(&clone), 1);
    checks::verify(&clone, &["HEAD"]);
}

cases! { other_clones:
    shallow => (&["--depth", "1"]),
    single_branch => (&["--single-branch"]),
    no_tags => (&["--no-tags"]),
    mirror => (&["--mirror"]),
}

/// No filter runs in the clone; the later checkout sets the repository up.
#[test]
fn clone_without_checkout_then_checkout() {
    let (scenario, _p) = two_versions();
    let clone = scenario.clone_with("nc", &["--no-checkout"], &[]);
    assert!(!clone.exists("a.docx"));
    clone.run(&["checkout", "main"]);
    checks::worktree(&clone);
    checks::hooks_installed(&clone);
}

/// The second working tree checks out the documents, a commit there runs the
/// shared hooks, and its push publishes the parts.
#[test]
fn linked_worktree() {
    let (scenario, p) = two_versions();
    let side = worktree(&p, "side-tree", &["-b", "side"]);
    checks::worktree(&side);
    side.edit_and_commit("a.docx", "in the linked worktree");
    side.push();
    checks::verify(&p, &["side"]);
    let fresh = checks::fresh_clone(&scenario);
    fresh.checkout("side");
    assert!(fresh.read("a.docx") == side.read("a.docx"));
}

#[test]
fn revert_and_restore() {
    let (scenario, p) = two_versions();
    let v2 = p.read("a.docx");
    let v1 = p.checkout_bytes("HEAD~1", "a.docx");
    p.run(&["revert", "--no-edit", "HEAD"]);
    assert!(p.read("a.docx") == v1);
    checks::worktree(&p);
    p.run(&["restore", "--source=HEAD~1", "a.docx"]);
    assert!(p.read("a.docx") == v2);
    p.run(&["restore", "a.docx"]);
    assert!(p.read("a.docx") == v1);
    p.run(&["checkout", "HEAD~1", "--", "a.docx"]);
    assert!(p.read("a.docx") == v2);
    p.run(&["reset", "-q", "--hard"]);
    p.push();
    checks::fresh_clone(&scenario);
}

/// `git archive` runs the smudge filter: the archive holds the documents.
#[test]
fn archive_holds_the_documents() {
    let (_scenario, p) = two_versions();
    let document = p.read("a.docx");
    // uncompressed, so that the document's bytes are in it as they are
    let zip = p.run(&["archive", "--format=zip", "-0", "HEAD"]).out;
    assert!(zip::entries(&zip).iter().any(|(name, data, _)| name == "a.docx" && *data == document));

    let tar = p.run(&["archive", "--format=tar", "HEAD"]).out;
    let name = |at: usize| tar[at..].starts_with(b"a.docx\0");
    let start = (0..tar.len()).step_by(512).find(|at| name(*at)).unwrap() + 512;
    assert!(tar[start..].starts_with(&document));
}

#[cfg(unix)]
#[test]
fn executable_bit_is_kept() {
    use std::os::unix::fs::PermissionsExt;
    let (scenario, p) = pushed(Pushed::default());
    p.add_document("x.docx", "small");
    tasks::make_executable(&p.path.join("x.docx"));
    p.run(&["add", "x.docx"]);
    p.commit("executable document");
    assert!(p.git(&["ls-files", "-s", "x.docx"]).starts_with("100755"));
    p.push();
    let fresh = checks::fresh_clone(&scenario);
    assert_ne!(std::fs::metadata(fresh.path.join("x.docx")).unwrap().permissions().mode() & 0o111, 0);
}

/// Stored as a symlink (git runs no filter on it) and checked out as one.
#[cfg(unix)]
#[test]
fn symlink_named_like_a_document() {
    let (scenario, p) = pushed(Pushed::default());
    std::os::unix::fs::symlink("a.docx", p.path.join("link.docx")).unwrap();
    p.run(&["add", "link.docx"]);
    p.commit("link");
    assert!(p.git(&["ls-files", "-s", "link.docx"]).starts_with("120000"));
    p.push();
    let fresh = checks::fresh_clone(&scenario);
    assert_eq!(std::fs::read_link(fresh.path.join("link.docx")).unwrap().to_str(), Some("a.docx"));
    checks::status_clean(&fresh);
}

/// Names that Windows forbids: each is a document, and the paths survive `git
/// zippy checkout`, which passes them on without a line break between them.
#[cfg(target_os = "linux")]
#[test]
fn file_names_only_posix_allows() {
    let mut names = [
        "tab\there.docx",
        "new\nline.docx",
        "back\\slash.docx",
        "trailing space .docx",
        "colon:name.docx",
        "question?.docx",
        "star*.docx",
        "quote\"double.docx",
        "-leading-dash.docx",
        "%41percent.docx",
        "emoji 📄.docx",
        "a.docx",
    ];
    let (scenario, p) = pushed(Pushed::docs(&names.map(|n| (n, "small"))));
    names.sort_unstable();
    assert_eq!(p.documents("HEAD"), names);
    let fresh = checks::fresh_clone(&scenario);
    for path in names {
        fresh.write(path, fresh.pointer_text("HEAD", path));
    }
    let said = fresh.run(&["zippy", "checkout"]).stdout();
    assert!(said.contains(&format!("restored {0} of {0}", names.len())), "{said}");
    checks::worktree(&fresh);
}

/// `*.docx filter=zippy` written by hand, without -text, in a repository with
/// core.autocrlf=true: documents still come back, and `git zippy track` and
/// `env` point out what is missing.
#[test]
fn attribute_line_without_minus_text_under_autocrlf() {
    let scenario = Scenario::new();
    let alice = scenario.clone("alice");
    alice.run(&["config", "core.autocrlf", "true"]);
    alice.write(".gitattributes", "*.docx filter=zippy\n");
    alice.run(&["add", ".gitattributes"]);
    alice.commit("attributes by hand");
    alice.add_document("a.docx", "with_image");
    alice.commit("add");
    checks::worktree(&alice);
    let said = alice.git(&["zippy", "track"]);
    assert!(said.contains("missing") && said.contains("-text"), "{said}");
    assert!(alice.git(&["zippy", "env"]).contains("missing"));
    alice.push();
    let bob = scenario.clone("bob");
    bob.run(&["config", "core.autocrlf", "true"]);
    bob.reset_hard("HEAD");
    checks::worktree(&bob);
    assert!(bob.read("a.docx") == alice.read("a.docx"));
}

/// Add, commit and checkout still work, and nothing crashes.
fn odd_environment_value(name: &str, value: &str) {
    let (_scenario, p) = pushed(Pushed::default());
    p.set_env(name, value);
    p.edit_and_commit("a.docx", "with an odd value");
    p.remove("a.docx");
    checks::no_crash(&p.run(&["checkout", "--", "a.docx"]));
    assert_eq!(checks::worktree(&p), 1);
}

cases! { odd_environment_value:
    jobs => ("ZIPPY_JOBS", "abc"),
    no_jobs => ("ZIPPY_JOBS", "0"),
    fewer_than_none => ("ZIPPY_JOBS", "-5"),
    log => ("ZIPPY_LOG", "nonsense"),
    full_clean => ("ZIPPY_FULL_CLEAN", "maybe"),
}

/// `ZIPPY_LOG=debug` where the log cannot be written: the filter still works.
#[test]
fn log_file_cannot_be_written() {
    let (_scenario, p) = pushed(Pushed::default());
    p.set_env("ZIPPY_LOG", "debug");
    for name in ["zippy_clean.log", "zippy_smudge.log"] {
        let _ = std::fs::remove_file(p.path.join(name));
        std::fs::create_dir(p.path.join(name)).unwrap();
    }
    p.edit_and_commit("a.docx", "with unwritable logs");
    p.remove("a.docx");
    checks::no_crash(&p.run(&["checkout", "--", "a.docx"]));
    assert_eq!(p.pointer("HEAD", "a.docx")["HASH"], sha256(p.read("a.docx")));
}

/// Every step writes that revision's document.
#[test]
fn bisect_through_document_versions() {
    let (_scenario, p) = pushed(Pushed::default());
    let first = p.head();
    let mut written = std::collections::HashMap::from([(p.head(), p.read("a.docx"))]);
    for _ in 0..4 {
        p.edit_and_commit("a.docx", "another version");
        written.insert(p.head(), p.read("a.docx"));
    }
    p.run(&["bisect", "start", "HEAD", &first]);
    // git tries v3, then v4, and names v5; newer ones write "the first 'bad' commit"
    let mut said = String::new();
    for _ in 0..2 {
        assert!(p.read("a.docx") == written[&p.head()]);
        checks::status_clean(&p);
        said = p.run(&["bisect", "good"]).stdout();
    }
    assert!(said.contains("is the first"), "{said}");
    p.run(&["bisect", "reset"]);
    checks::worktree(&p);
}

/// Only the selected folder's documents are written; widening the set brings
/// the others back.
#[test]
fn sparse_checkout() {
    let (scenario, p) = pushed(Pushed::default());
    p.add_documents(&[("in/b.docx", "small"), ("out/c.docx", "small")]);
    p.commit("two folders");
    p.push();
    let fresh = scenario.fresh_clone();
    fresh.run(&["sparse-checkout", "set", "in"]);
    assert!(fresh.exists("in/b.docx") && !fresh.exists("out"));
    assert!(fresh.read("in/b.docx") == p.read("in/b.docx"));
    fresh.run(&["sparse-checkout", "disable"]);
    assert!(fresh.read("out/c.docx") == p.read("out/c.docx"));
    checks::worktree(&fresh);
}

/// The last commit as `git format-patch` writes it, and applied by `git am`.
#[track_caller]
fn send_last_commit(from: &Client, to: &Client) -> Output {
    let patch = from.run(&["format-patch", "-1", "--stdout"]).out;
    to.cmd(&["am", "-q"]).input(patch).run().check()
}

/// A patch holds the pointer only. The parts were pushed with a branch, so the
/// receiver's zippy fetches them.
#[test]
fn patch_after_a_push() {
    let (scenario, p) = pushed(Pushed::default());
    let bob = scenario.clone("bob");
    p.create_branch("change");
    p.edit_and_commit("a.docx", "sent by mail");
    p.push();
    send_last_commit(&p, &bob);
    assert!(bob.read("a.docx") == p.read("a.docx"));
    checks::worktree(&bob);
    bob.push();
    checks::fresh_clone(&scenario);
}

/// The parts are only at the sender's: the commit arrives, its document is
/// reported and cannot be pushed. After the sender's push it is restored.
#[test]
fn patch_before_the_push() {
    let (scenario, p) = pushed(Pushed::default());
    let bob = scenario.clone("bob");
    p.create_branch("change");
    p.edit_and_commit("a.docx", "sent by mail");
    let said = send_last_commit(&p, &bob).stderr();
    assert!(said.contains("a.docx: parts tree") && said.contains("git zippy checkout"), "{said}");
    checks::holds_pointer_text(&bob, "a.docx");
    let refused = bob.push_rejected(&["main"]);
    assert!(refused.output.stderr().contains("not pushing"), "{}", refused.output);

    p.push();
    bob.run(&["zippy", "checkout"]);
    checks::worktree(&bob);
    bob.push();
    checks::fresh_clone(&scenario);
}

/// No shared remote is needed when a bundle brings the unpushed parts along.
#[test]
fn bundle_with_the_parts() {
    let (scenario, p) = pushed(Pushed::default());
    let bob = scenario.clone("bob");
    p.edit_and_commit("a.docx", "sent as a file");
    let file = p.path.with_extension("bundle").to_string_lossy().into_owned();
    p.run(&["bundle", "create", "-q", &file, "main", "refs/zippy/local"]);
    bob.offline(|| {
        bob.run(&["fetch", "-q", &file, "refs/zippy/local:refs/zippy/from-bundle"]);
        bob.run(&["pull", "-q", &file, "main"]);
        checks::worktree(&bob);
    });
    bob.push();
    bob.run(&["update-ref", "-d", "refs/zippy/from-bundle"]);
    checks::survives_gc(&bob, &[]);
    checks::fresh_clone(&scenario);
}
