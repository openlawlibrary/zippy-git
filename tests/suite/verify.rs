//! `git zippy verify REV` reports every tracked document at REV that nobody
//! could check out:
//!
//!     UNREADABLE POINTER  names no usable parts tree
//!     NOT A TREE          names an object that is no tree
//!     MISSING OBJECT      names an object that is not here
//!     PLAIN DOCUMENT      committed as the document itself (a note, no problem)
//!
//! Symlinks and files that zippy does not track are no documents.

use crate::framework::tasks::rewrite_pointer;
use crate::framework::*;

fn unusable_pointer_is_reported(broken: impl Fn(&[u8], &Repo) -> Vec<u8>, label: &str) {
    let (_scenario, p) = pushed(Pushed::default());
    p.commit_pointer("a.docx", broken(&p.pointer_text("HEAD", "a.docx"), &p));
    let out = p.try_run(&["zippy", "verify", "HEAD"]);
    checks::no_crash(&out);
    assert!(out.code == 1 && out.stdout().contains(&format!("{label}  a.docx")), "{out}");
}

cases! { unusable_pointer_is_reported:
    no_tree => (|t, _| rewrite_pointer(t, &[("TREE", None)]), "UNREADABLE POINTER"),
    first_word_only => (|_, _| b"ZIPPY-POINTER\n".to_vec(), "UNREADABLE POINTER"),
    tree_not_hex => (|t, _| rewrite_pointer(t, &[("TREE", Some("zzzz"))]), "UNREADABLE POINTER"),
    tree_is_a_blob => (|t, r| rewrite_pointer(t, &[("TREE", Some(&r.hash_object("no tree\n")))]), "NOT A TREE"),
    tree_absent => (|t, _| rewrite_pointer(t, &[("TREE", Some(&"4".repeat(40)))]), "MISSING OBJECT"),
}

/// plain.docx, committed on a computer without zippy. Returns its bytes.
fn commit_without_zippy(scenario: &Scenario, p: &Client) -> Vec<u8> {
    let config = scenario.config_without_zippy();
    let data = scenario.register(document("docx").text(20, 3));
    p.write("plain.docx", &data);
    for args in [&["add", "plain.docx"][..], &["commit", "-qm", "added without zippy"]] {
        p.cmd(args).env("GIT_CONFIG_GLOBAL", &config).run().check();
    }
    data
}

/// A note with the command that converts it, not a problem.
#[test]
fn documents_committed_without_zippy_are_listed() {
    let (scenario, p) = pushed(Pushed::default());
    let data = commit_without_zippy(&scenario, &p);
    let said = p.run(&["zippy", "verify", "HEAD"]).stdout();
    for text in ["PLAIN DOCUMENT  plain.docx", "0 problem(s); 1 document(s) stored whole", "git zippy convert"] {
        assert!(said.contains(text), "{text}: {said}");
    }
    let said = p.run(&["zippy", "convert", "plain.docx"]).stdout();
    assert!(said.contains("converted  plain.docx"), "{said}");
    p.commit("plain.docx as a pointer");
    let said = p.run(&["zippy", "verify", "HEAD"]).stdout();
    assert!(!said.contains("PLAIN DOCUMENT") && !said.contains("stored whole"), "{said}");
    assert!(p.read("plain.docx") == data);
}

/// The same on a server, where the attributes come from HEAD.
#[test]
fn bare_repository_sees_the_attributes() {
    let (scenario, p) = pushed(Pushed::default());
    commit_without_zippy(&scenario, &p);
    p.run(&["push", "-q", "--no-verify", "origin", "main"]);
    let said = scenario.origin.run(&["zippy", "verify", "main"]).stdout();
    assert!(said.contains("PLAIN DOCUMENT  plain.docx"), "{said}");
}

#[cfg(unix)]
#[test]
fn files_that_are_no_documents_are_ignored() {
    let (_scenario, p) = pushed(Pushed::default());
    std::os::unix::fs::symlink("a.docx", p.path.join("link.docx")).unwrap();
    p.write("notes.txt", b"not a document\n");
    p.run(&["add", "link.docx", "notes.txt"]);
    p.commit("link and notes");
    checks::verify(&p, &["HEAD"]);
}

/// verify and checkout compare sizes before they open a file. Reported and
/// restored: a file that is its pointer. Left alone: a document, and files of
/// exactly the pointer's size that are something else.
#[test]
fn files_that_hold_pointer_text_are_found_among_others() {
    let (_scenario, p) = pushed(Pushed::docs(&[("a.docx", "text"), ("sub/b.docx", "text"), ("c.docx", "text")]));
    let b = p.read("sub/b.docx");
    p.write("sub/b.docx", p.pointer_text("HEAD", "sub/b.docx"));
    let mut other = Vec::new();
    for start in [&b"PK\x03\x04"[..], b"ZIPPY-POINTER"] {
        other = start.to_vec();
        other.resize(p.pointer_text("HEAD", "c.docx").len(), b'x');
        p.write("c.docx", &other);
        let report = p.try_run(&["zippy", "verify"]);
        assert_eq!(report.code, 1, "{report}");
        let said = report.stdout();
        let found: Vec<&str> = said.lines().filter(|l| l.contains("POINTER TEXT")).collect();
        assert_eq!(found, ["POINTER TEXT  sub/b.docx"]);
    }
    assert!(p.run(&["zippy", "checkout"]).stdout().contains("restored 1 of 1"));
    assert!(p.read("sub/b.docx") == b);
    assert!(p.read("c.docx") == other, "someone's file is left alone");
    assert!(!p.run(&["zippy", "verify"]).stdout().contains("POINTER TEXT"));
}
