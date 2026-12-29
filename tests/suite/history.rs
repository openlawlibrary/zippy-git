//! Amend, rebase, cherry-pick, merge, rename, delete, reset, stash, gc: every
//! committed version has to check out afterwards.

use crate::framework::*;

fn two() -> (Scenario, Client) {
    pushed(Pushed::docs(&[("a.docx", "with_image"), ("b.odt", "text")]))
}

#[test]
fn amend_before_push() {
    let (scenario, p) = pushed(Pushed::default());
    p.edit_and_commit("a.docx", "edit");
    for _ in 0..2 {
        p.edit("a.docx");
        p.amend();
    }
    p.push();
    checks::worktree(&p);
    checks::fresh_clone(&scenario);
}

#[test]
fn amend_after_push_and_force() {
    let (scenario, p) = pushed(Pushed::default());
    p.edit_and_commit("a.docx", "edit");
    p.push();
    p.edit("a.docx");
    p.amend();
    p.try_push(&["--force", "main"]).output.check();
    checks::fresh_clone(&scenario);
}

#[test]
fn rebase_onto_an_updated_main() {
    let (scenario, alice) = two();
    let bob = scenario.clone("bob");
    bob.create_branch("feature");
    bob.edit_and_commit("b.odt", "bob 1");
    bob.edit_and_commit("b.odt", "bob 2");
    alice.edit_and_commit("a.docx", "alice");
    alice.push();

    bob.fetch();
    bob.run(&["rebase", "-q", "origin/main"]);
    checks::worktree(&bob);
    bob.push();
    checks::fresh_clone(&scenario);
}

#[test]
fn cherry_pick() {
    let (scenario, p) = two();
    p.create_branch("side");
    p.edit_and_commit("b.odt", "on side");
    let picked = p.head();
    p.checkout("main");
    p.run(&["cherry-pick", &picked]);
    checks::worktree(&p);
    p.push();
    checks::fresh_clone(&scenario);
}

#[test]
fn merge_a_branch_with_a_new_document() {
    let (scenario, p) = pushed(Pushed::default());
    p.create_branch("feature");
    p.add_document("new/c.epub", "with_image");
    p.commit("add c");
    p.checkout("main");
    p.edit_and_commit("a.docx", "edit a on main");
    p.merge("feature", None);
    checks::worktree(&p);
    p.push();
    checks::fresh_clone(&scenario);
}

#[test]
fn rename_and_delete() {
    let (scenario, p) = two();
    p.rename("a.docx", "moved/renamed a.docx");
    p.commit("rename");
    p.delete("b.odt");
    p.commit("delete");
    p.push();
    let fresh = checks::fresh_clone(&scenario);
    assert_eq!(fresh.documents("HEAD"), ["moved/renamed a.docx"]);
}

#[test]
fn reset_and_redo() {
    let (scenario, p) = pushed(Pushed::default());
    let start = p.head();
    p.edit_and_commit("a.docx", "will be dropped");
    p.reset_hard(&start);
    checks::worktree(&p);
    p.edit_and_commit("a.docx", "kept");
    p.push();
    checks::fresh_clone(&scenario);
}

/// reset --soft keeps the new pointer staged; --mixed unstages it and leaves
/// the document modified on disk; restoring checks the old version out.
#[test]
fn reset_soft_and_mixed() {
    let (_scenario, p) = pushed(Pushed::default());
    let start = p.head();
    let original = p.read("a.docx");
    p.edit_and_commit("a.docx", "v2");
    let v2 = p.read("a.docx");
    p.run(&["reset", "-q", "--soft", &start]);
    assert_eq!(p.conflicts(), Vec::<String>::new());
    assert_eq!(p.git(&["diff", "--cached", "--name-only"]), "a.docx");
    p.run(&["reset", "-q", "--mixed", &start]);
    assert!(p.read("a.docx") == v2);
    assert_eq!(p.git(&["status", "--porcelain", "--untracked-files=no"]), "M a.docx");
    p.run(&["checkout", "--", "a.docx"]);
    assert!(p.read("a.docx") == original);
    checks::worktree(&p);
}

/// No branch keeps a parts tree alive, because only a pointer's text names it.
/// The container has to, before and after a push.
#[test]
fn gc_keeps_every_committed_version() {
    let (_scenario, p) = two();
    p.edit_and_commit("a.docx", "pushed");
    p.push();
    p.create_branch("local-only");
    p.edit_and_commit("b.odt", "never pushed");
    p.edit("b.odt");
    p.amend();
    assert!(checks::survives_gc(&p, &[]) >= 4);
}

#[test]
fn gc_in_a_fresh_clone() {
    let (scenario, p) = pushed(Pushed::default());
    p.edit_and_commit("a.docx", "edit");
    p.push();
    let fresh = checks::fresh_clone(&scenario);
    assert_eq!(checks::survives_gc(&fresh, &["origin/main"]), 2);
}

/// Three versions; gc --prune=now; each revision checks out as it was written,
/// here without the origin, and in a new clone.
#[test]
fn every_revision_after_gc() {
    let (scenario, p) = pushed(Pushed::default());
    let mut written = vec![(p.head(), p.read("a.docx"))];
    for v in 2..=3 {
        p.edit_and_commit("a.docx", &format!("v{v}"));
        written.push((p.head(), p.read("a.docx")));
    }
    assert!(written[0].1 != written[1].1 && written[1].1 != written[2].1 && written[0].1 != written[2].1);
    p.gc_prune();
    p.offline(|| {
        for (rev, data) in &written {
            p.checkout(rev);
            checks::worktree(&p);
            assert!(p.read("a.docx") == *data);
            assert_eq!(p.pointer(rev, "a.docx")["HASH"], sha256(data));
        }
    });
    p.checkout("main");
    p.push();
    let fresh = checks::fresh_clone(&scenario);
    for (rev, data) in &written {
        fresh.checkout(rev);
        assert!(fresh.read("a.docx") == *data);
    }
}

/// A commit stays local: nothing of it is on the origin before a push.
#[test]
fn commit_without_push() {
    let (scenario, p) = pushed(Pushed::default());
    let before = p.head();
    p.edit_and_commit("a.docx", "not pushed");
    let tree = p.pointer("HEAD", "a.docx")["TREE"].clone();
    checks::worktree(&p);
    checks::verify(&p, &["HEAD"]);
    checks::on_origin_at(&scenario, "main", &before);
    checks::origin_lacks(&scenario, &[p.head(), tree]);
    assert_eq!(checks::fresh_clone(&scenario).head(), before);
}

/// A branch moved to other commits (reset and force-push, branch -f) checks
/// out everywhere, old versions included.
#[test]
fn overriding_a_branch() {
    let (scenario, p) = pushed(Pushed::default());
    let base = p.head();
    p.edit_and_commit("a.docx", "v2");
    p.push();
    p.reset_hard(&base);
    p.edit_and_commit("a.docx", "v2 rewritten");
    p.try_push(&["--force", "main"]).output.check();
    p.run(&["branch", "-f", "release", "HEAD~1"]);
    p.push_ref("release");
    let fresh = checks::fresh_clone(&scenario);
    fresh.pull(None);
    checks::worktree(&fresh);
    assert!(fresh.read("a.docx") == p.read("a.docx"));
}

/// The stash keeps the pointer; the working tree gets the document back each
/// way.
#[test]
fn stash() {
    let (scenario, p) = pushed(Pushed::default());
    let original = p.read("a.docx");
    let edited = scenario.register(p.document("a.docx").made().edit_text(50));
    p.write("a.docx", &edited);
    p.run(&["stash", "-q"]);
    assert!(p.read("a.docx") == original);
    checks::worktree(&p);
    p.run(&["stash", "pop", "-q"]);
    assert!(p.read("a.docx") == edited);
    p.stage("a.docx", &edited);
    p.commit("stashed edit");
    p.push();
    checks::fresh_clone(&scenario);
}
