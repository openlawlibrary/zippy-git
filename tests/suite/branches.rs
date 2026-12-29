//! Branches and the working tree. After every switch it holds exactly that
//! branch's documents, byte-identical, and `git status` is clean.

use crate::framework::*;

const TWO: [(&str, &str); 2] = [("a.docx", "with_image"), ("b.odt", "text")];

fn two() -> (Scenario, Client) {
    pushed(Pushed::docs(&[("a.docx", "with_image"), ("b.odt", "text")]))
}

#[track_caller]
fn switch(p: &Client, branch: &str, expected: &[&str]) {
    p.checkout(branch);
    assert_eq!(p.documents("HEAD"), expected);
    assert!(expected.iter().all(|d| p.exists(d)), "{branch}: missing in the working tree");
    checks::worktree(p);
}

#[test]
fn switch_between_different_documents() {
    let (scenario, p) = pushed(Pushed::default());
    p.create_branch("other");
    p.delete("a.docx");
    p.add_documents(&[("c.docx", "text"), ("d.epub", "small")]);
    p.commit("other documents");
    for _ in 0..2 {
        switch(&p, "main", &["a.docx"]);
        assert!(!p.exists("c.docx") && !p.exists("d.epub"));
        switch(&p, "other", &["c.docx", "d.epub"]);
        assert!(!p.exists("a.docx"));
    }
    p.push();
    let fresh = checks::fresh_clone(&scenario);
    switch(&fresh, "other", &["c.docx", "d.epub"]);
}

#[test]
fn switch_between_versions_of_the_same_documents() {
    let (scenario, p) = two();
    let read = |c: &Client| TWO.map(|(d, _)| c.read(d));
    p.create_branch("edited");
    p.edit("a.docx");
    p.add_image("b.odt", 50_000);
    p.commit("edit both");
    let edited = read(&p);
    switch(&p, "main", &["a.docx", "b.odt"]);
    let original = read(&p);
    assert!(edited[0] != original[0] && edited[1] != original[1]);
    switch(&p, "edited", &["a.docx", "b.odt"]);
    assert!(read(&p) == edited);
    p.push();
    let fresh = checks::fresh_clone(&scenario);
    switch(&fresh, "edited", &["a.docx", "b.odt"]);
    assert!(read(&fresh) == edited);
}

/// Gone from the tip, still in history.
#[test]
fn delete_a_document() {
    let (scenario, p) = two();
    let before = p.head();
    p.delete("a.docx");
    p.commit("delete a");
    assert!(!p.exists("a.docx"));
    p.push();
    let fresh = checks::fresh_clone(&scenario);
    assert_eq!(fresh.documents("HEAD"), ["b.odt"]);
    assert!(fresh.documents(&before).contains(&"a.docx".to_string()));
}

/// The same bytes again give the same pointer; other bytes at the same path
/// are a new version.
#[test]
fn delete_and_add_again() {
    let (scenario, p) = pushed(Pushed::default());
    let original = p.document("a.docx");
    let first = p.pointer_text("HEAD", "a.docx");
    p.delete("a.docx");
    p.commit("delete");
    p.add_document("a.docx", original);
    p.commit("add the same again");
    assert!(p.pointer_text("HEAD", "a.docx") == first);
    p.delete("a.docx");
    p.commit("delete again");
    p.add_document("a.docx", document("docx").text(20, 99));
    p.commit("add a different one");
    assert_ne!(p.pointer("HEAD", "a.docx")["TREE"], p.pointer("HEAD~2", "a.docx")["TREE"]);
    p.push();
    let fresh = checks::fresh_clone(&scenario);
    assert_eq!(checks::all_versions(&fresh, &["origin/main"]), 2);
}

#[test]
fn rename_keeps_content_and_history() {
    let (scenario, p) = pushed(Pushed::default());
    p.edit_and_commit("a.docx", "edit");
    let pointer = p.pointer_text("HEAD", "a.docx");
    p.rename("a.docx", "renamed/new name.docx");
    p.commit("rename");
    assert!(p.pointer_text("HEAD", "renamed/new name.docx") == pointer);
    checks::worktree(&p);
    p.push();
    let fresh = checks::fresh_clone(&scenario);
    let log = fresh.git(&["log", "--follow", "--format=%s", "--", "renamed/new name.docx"]);
    assert_eq!(log.lines().collect::<Vec<_>>(), ["rename", "edit", "add documents"]);
}
