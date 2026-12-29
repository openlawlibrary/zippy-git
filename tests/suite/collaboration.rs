//! Several users, one origin. Pushes race, branches diverge, and whatever
//! reaches the origin has to check out for everyone.

use std::time::{Duration, SystemTime};

use crate::framework::git::is_pointer;
use crate::framework::tasks::Side;
use crate::framework::*;

fn two() -> (Scenario, Client) {
    pushed(Pushed::docs(&[("a.docx", "with_image"), ("b.docx", "text")]))
}

#[test]
fn second_user_edits_and_first_pulls() {
    let (scenario, alice) = pushed(Pushed::default());
    let bob = scenario.clone("bob");
    checks::worktree(&bob);
    bob.edit_and_commit("a.docx", "bob edits a");
    bob.push();

    alice.pull(None);
    checks::worktree(&alice);
    assert!(alice.read("a.docx") == bob.read("a.docx"));
    checks::verify(&alice, &["HEAD"]);
}

/// Bob pushes after Alice: the container's push is rejected first, merged, and
/// goes through on the retry. Both branches stay complete.
#[test]
fn push_race_on_different_branches() {
    let (scenario, alice) = two();
    let bob = scenario.clone("bob");
    bob.create_branch("feature");
    bob.edit_and_commit("b.docx", "bob edits b");
    alice.edit_and_commit("a.docx", "alice edits a");
    alice.push();
    bob.push();

    checks::on_origin_at(&scenario, "feature", &bob.head());
    bob.fetch();
    checks::verify(&bob, &["origin/main", "origin/feature"]);
    checks::fresh_clone(&scenario);
}

#[test]
fn push_race_on_different_documents() {
    let (scenario, alice) = two();
    let bob = scenario.clone("bob");
    alice.edit_and_commit("a.docx", "alice edits a");
    bob.edit_and_commit("b.docx", "bob edits b");
    alice.push();

    bob.push_rejected(&["main"]); // git's own non-fast-forward
    assert!(!bob.pull(None), "different documents must merge without a conflict");
    bob.push();

    checks::worktree(&bob);
    alice.pull(None);
    checks::worktree(&alice);
    checks::fresh_clone(&scenario);
}

/// Two edits of one document conflict, as in any binary file; either side
/// resolves it and checks out everywhere.
fn push_race_on_the_same_document(side: Side) {
    let (scenario, alice) = pushed(Pushed::default());
    let bob = scenario.clone("bob");
    alice.edit_and_commit("a.docx", "alice edits a");
    bob.edit_and_commit("a.docx", "bob edits a");
    alice.push();

    let said = bob.push_rejected(&["main"]).stderr();
    assert!(said.contains("fetch first") || said.contains("non-fast-forward"), "{said}");
    bob.fetch();
    assert!(!bob.try_run(&["merge", "--no-edit", "origin/main"]).ok());
    assert_eq!(bob.conflicts(), ["a.docx"]);
    bob.resolve(side);
    bob.push();

    alice.pull(None);
    checks::worktree(&alice);
    checks::worktree(&bob);
    assert!(alice.read("a.docx") == bob.read("a.docx"));
    checks::fresh_clone(&scenario);
}

cases! { push_race_on_the_same_document: ours => (Side::Ours), theirs => (Side::Theirs) }

#[test]
fn three_users_three_branches() {
    let (scenario, publisher) = pushed(Pushed::default());
    let users = [publisher, scenario.clone("bob"), scenario.clone("carol")];
    for user in &users {
        user.create_branch(&format!("work-{}", user.name));
        user.edit_and_commit("a.docx", &format!("{} edits a", user.name));
    }
    for user in &users {
        user.push();
    }
    let fresh = checks::fresh_clone(&scenario);
    assert_eq!(checks::remote_branches(&fresh).len(), 4);
}

/// The container is pushed first. If that fails the branch must not be pushed,
/// or the origin would have pointers nobody can check out.
#[test]
fn branch_is_held_back_when_the_container_push_fails() {
    let (scenario, p) = pushed(Pushed::default());
    let before = p.head();
    scenario.origin_hook(
        "pre-receive",
        "while read old new ref; do case \"$ref\" in refs/zippy/*) echo \"container refused\" >&2; exit 1;; esac; done\n",
    );
    p.edit_and_commit("a.docx", "edit");
    p.push_rejected(&["main"]);
    checks::on_origin_at(&scenario, "main", &before);

    scenario.origin.remove("hooks/pre-receive");
    p.push();
    checks::on_origin_at(&scenario, "main", &p.head());
    checks::fresh_clone(&scenario);
}

/// A one-character edit sends the changed part and a few trees, not the
/// document's unchanged parts.
fn one_character_push_size(lfs: Lfs) {
    let (scenario, p) = pushed(Pushed { lfs, ..Pushed::docs(&[("big.docx", "large")]) });
    assert!(p.read("big.docx").len() > 1_000_000);
    p.edit_and_commit("big.docx", "one character");
    let sent = p.push().bytes;
    assert!(sent > 0 && sent <= 12_000, "pushed {sent} bytes, budget 12000"); // measured ~4.1 KB
    checks::fresh_clone(&scenario);
}

cases! { one_character_push_size: images_in_git => (Lfs::No), images_in_lfs => (Lfs::Images) }

/// Bob has the large document; Alice changes one character and pushes.
/// Returns the bytes Bob's next fetch brings.
pub fn one_character_fetch(scenario: &Scenario, alice: &Client) -> u64 {
    let bob = scenario.clone("bob");
    alice.edit_and_commit("big.docx", "one character");
    alice.push();
    let sent = bob.fetch();
    bob.pull(None);
    checks::worktree(&bob);
    sent
}

/// The same for a fetch, from a server set up as recommended
/// (pack.useSparse=false). The default server: `known_gaps.rs`.
#[test]
fn one_character_fetch_size() {
    let (scenario, p) = pushed(Pushed { lfs: Lfs::No, ..Pushed::docs(&[("big.docx", "large")]) });
    scenario.origin.run(&["config", "pack.useSparse", "false"]);
    let sent = one_character_fetch(&scenario, &p);
    assert!(sent > 0 && sent <= 12_000, "fetch brought {sent} bytes, budget 12000");
}

/// A push that skips the hooks leaves pointers on the origin whose parts are
/// not there. A new clone finishes, its document holds the pointer text and is
/// reported. `git zippy sync` from the clone that has the parts repairs the
/// origin, and `git zippy checkout` then rebuilds the document.
#[test]
fn push_without_hooks_is_noticed_and_repaired() {
    let (scenario, p) = pushed(Pushed::default());
    p.add_document("new.docx", "small");
    p.commit("added, pushed without hooks");
    p.run(&["push", "-q", "--no-verify", "origin", "main"]);
    let said = scenario.at(scenario.client_dir()).run(&["clone", "-q", &scenario.url, "broken"]).stderr();
    assert!(said.contains("new.docx") && said.contains("git zippy checkout"), "{said}");
    let broken = scenario.client_at(scenario.client_dir().join("broken"));
    checks::holds_pointer_text(&broken, "new.docx");
    let report = p.try_run(&["zippy", "verify"]);
    let said = report.stdout();
    assert!(!report.ok() && said.contains("NOT PUBLISHED  new.docx"), "{report}");
    assert!(said.contains("--no-verify") && said.contains("git zippy sync"), "{said}");
    p.run(&["zippy", "sync"]);
    checks::verify(&p, &["HEAD"]);
    checks::fresh_clone(&scenario);
    broken.run(&["zippy", "checkout"]);
    assert!(broken.read("new.docx") == p.read("new.docx"));
}

// --- clones made before zippy was installed ---

/// A clone made where zippy is not installed, with pointers on disk, and the
/// configuration of that place.
fn clone_without_zippy(scenario: &Scenario) -> (Client, String) {
    let config = scenario.config_without_zippy();
    let late = scenario.clone_with("late", &[], &[("GIT_CONFIG_GLOBAL", &config)]);
    assert!(is_pointer(&late.read("a.docx")));
    (late, config)
}

/// The commands quoted in a pointer's first line, run in order, bring every
/// document back with nothing modified.
#[test]
fn instructions_in_the_pointer_work() {
    let (scenario, _p) = pushed(Pushed::default());
    let (late, _) = clone_without_zippy(&scenario);
    let text = late.read_text("a.docx");
    let notice = text.lines().next().unwrap();
    let commands: Vec<&str> = notice.split('\'').filter_map(|w| w.strip_prefix("git ")).collect();
    assert_eq!(commands.first(), Some(&"zippy install"), "{notice}");
    for command in commands {
        late.run(&command.split(' ').collect::<Vec<_>>());
    }
    checks::worktree(&late);
}

/// `git zippy install` lists the files that hold a pointer, and `git zippy
/// checkout` restores exactly those: a pointer edited by hand and a staged new
/// file stay as they are.
#[test]
fn zippy_checkout_keeps_other_changes() {
    let (scenario, _p) = two();
    let (late, config) = clone_without_zippy(&scenario);
    let edited = [&late.read("b.docx")[..], b"my note\n"].concat();
    late.write("b.docx", &edited);
    late.write("notes.txt", b"staged, not committed\n");
    late.cmd(&["add", "notes.txt"]).env("GIT_CONFIG_GLOBAL", &config).run().check(); // before installing
    let said = late.run(&["zippy", "install"]).stdout();
    assert!(said.contains("a.docx") && said.contains("git zippy checkout"), "{said}");
    assert!(!said.contains("b.docx"), "{said}");
    let said = late.run(&["zippy", "checkout"]).stdout();
    assert!(said.contains("restored 1 of 1"), "{said}");
    assert_eq!(sha256(late.read("a.docx")), late.pointer("HEAD", "a.docx")["HASH"]);
    assert!(late.read("b.docx") == edited);
    assert!(late.git(&["status", "--short"]).contains("A  notes.txt"));
    let said = late.run(&["zippy", "checkout"]).stdout(); // nothing left to do
    assert!(!said.contains("restored"), "{said}");
}

/// Files that still hold their pointer do not break other commands: after a
/// touch, `git add -A` and `git status` clean them and get the same pointer.
/// A pointer edited by hand is refused.
#[test]
fn pointer_text_is_kept_only_when_unchanged() {
    let (scenario, _p) = pushed(Pushed::default());
    let (late, _) = clone_without_zippy(&scenario);
    late.run(&["zippy", "install"]);
    tasks::set_time(&late.path.join("a.docx"), SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000));
    late.write("notes.txt", b"new\n");
    late.run(&["add", "-A"]);
    assert_eq!(late.git(&["status", "--short"]), "A  notes.txt");
    late.write("a.docx", [&late.read("a.docx")[..], b"my note\n"].concat());
    let out = late.try_run(&["add", "a.docx"]);
    assert!(!out.ok() && out.stderr().contains("not the pointer stored"), "{out}");
}

/// Installed after cloning, documents restored the way clean's error message
/// says: remove them and check them out again.
#[test]
fn clone_before_install() {
    let (scenario, _p) = pushed(Pushed::default());
    let (late, _) = clone_without_zippy(&scenario);
    late.run(&["zippy", "install"]);
    late.remove("a.docx");
    late.run(&["checkout", "--", "."]);
    checks::worktree(&late);
    late.fetch();
    checks::all_versions(&late, &["origin/main"]);
    late.edit_and_commit("a.docx", "edit after a late install");
    late.push();
    checks::fresh_clone(&scenario);
}

/// The origin's container is set back to an older commit. Any clone that has
/// the newer one restores it with `git zippy sync` or its next push.
#[test]
fn container_overwritten_on_the_origin() {
    let container = "refs/zippy/parts";
    let (scenario, p) = pushed(Pushed::default());
    let origin = &scenario.origin;
    let old = origin.rev_parse(container).unwrap();
    p.edit_and_commit("a.docx", "v2");
    p.push();
    assert_ne!(origin.rev_parse(container).unwrap(), old);
    origin.run(&["update-ref", container, &old]);
    p.run(&["zippy", "sync", "origin"]);
    checks::fresh_clone(&scenario);

    origin.run(&["update-ref", container, &old]);
    p.edit_and_commit("a.docx", "v3");
    p.push();
    checks::fresh_clone(&scenario);
}
