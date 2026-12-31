//! What goes to a remote, and what is taken from one.
//!
//! - a push or sync sends the parts of what that remote is sent, and no more;
//! - what a remote's container lists is checked, never relied on;
//! - nothing a remote does to its container takes a version from a clone or
//!   blocks the next push;
//! - refs for unpushed versions are not shown to others.

use std::collections::BTreeSet;

use crate::framework::container::{TRACKING, blob_line, key, tree_line};
use crate::framework::tasks::rewrite_pointer;
use crate::framework::*;
use crate::limits::within;
use crate::local_ref::{LOCAL, PARTS, STAGED, holds};

pub fn one() -> (Scenario, Client) {
    pushed(Pushed { lfs: Lfs::No, ..Pushed::docs(&[("a.docx", "text")]) })
}

/// The next version of a.docx, committed. Returns its bytes.
pub fn next_version(p: &Client) -> Vec<u8> {
    let doc = p.add_paragraph("a.docx");
    p.commit("next version");
    doc.bytes()
}

pub fn tree_of(p: &Repo, path: &str) -> String {
    p.pointer("HEAD", path)["TREE"].clone()
}

/// A new clone of a URL has the document.
#[track_caller]
fn fresh_reads(scenario: &Scenario, url: &str, path: &str, data: &[u8]) {
    let clone = scenario.clone_from(url, "reads", &[], &[]);
    assert!(clone.read(path) == data, "{path} is not the document in a new clone");
}

/// A branch that only the origin has, with one more document; main is checked
/// out again. Returns that document's parts tree and the commit.
fn private_branch(p: &Client) -> (String, String) {
    p.create_branch("private");
    p.add_document("private.docx", document("docx").text(4, 5));
    p.commit("private work");
    p.push();
    let found = (tree_of(p, "private.docx"), p.head());
    p.checkout("main");
    found
}

// --- what a push or sync sends ---

/// A branch with one other document goes to a second remote: that remote gets
/// that document's parts, and nothing of a.docx.
#[test]
fn another_remote_gets_only_that_pushs_parts() {
    let (scenario, p) = one();
    let (public, url) = scenario.bare("public.git");
    let elsewhere = tree_of(&p, "a.docx");
    p.run(&["remote", "add", "public", &url]);
    p.run(&["checkout", "-q", "--orphan", "site"]);
    p.run(&["rm", "-q", "-rf", "--cached", "."]);
    p.remove("a.docx");
    p.track_as(&["*.docx"], Lfs::No);
    let data = p.add_document("open.docx", document("docx").text(3, 77));
    p.commit("public document");
    p.run(&["push", "-q", "public", "site"]);
    assert_eq!(public.listed(PARTS), BTreeSet::from([tree_of(&p, "open.docx")]));
    checks::not_there(&public, &elsewhere);
    let clone = scenario.clone_from(&url, "reads", &["-b", "site"], &[]);
    assert!(clone.read("open.docx") == data);
}

#[test]
fn push_without_documents_sends_no_container() {
    let (scenario, p) = one();
    let (public, url) = scenario.bare("public.git");
    p.run(&["checkout", "-q", "--orphan", "notes"]);
    p.run(&["rm", "-q", "-rf", "."]);
    p.write("notes.txt", "hello\n");
    p.run(&["add", "notes.txt"]);
    p.commit("notes");
    p.run(&["remote", "add", "public", &url]);
    p.run(&["push", "-q", "public", "notes"]);
    assert_eq!(public.rev_parse(PARTS), None);
}

/// origin's pushurl names another repository. It gets the parts of every
/// commit of the branch pushed there, and nothing of a branch that only the
/// fetch URL has.
#[test]
fn push_url_gets_the_parts_of_what_it_is_sent() {
    let (scenario, p) = one();
    let (elsewhere, _) = private_branch(&p);
    let (mirror, url) = scenario.bare("mirror.git");
    p.run(&["config", "remote.origin.pushurl", &url]);
    let data = next_version(&p);
    p.run(&["push", "-q", "origin", "main"]);
    assert_eq!(mirror.listed(PARTS), p.trees_of("main"));
    checks::not_there(&mirror, &elsewhere);
    fresh_reads(&scenario, &url, "a.docx", &data);
}

/// The same for `git zippy sync`, after a push without the hook.
#[test]
fn sync_to_a_push_url_sends_the_parts_of_its_branches() {
    let (scenario, p) = one();
    let (elsewhere, _) = private_branch(&p);
    let (mirror, url) = scenario.bare("mirror.git");
    p.run(&["config", "remote.origin.pushurl", &url]);
    let data = next_version(&p);
    p.run(&["push", "-q", "--no-verify", "origin", "main"]);
    assert_eq!(mirror.listed(PARTS), BTreeSet::new());
    p.run(&["zippy", "sync", "origin"]);
    assert_eq!(mirror.listed(PARTS), p.trees_of("main"));
    checks::not_there(&mirror, &elsewhere);
    fresh_reads(&scenario, &url, "a.docx", &data);
}

/// `origin` is pointed at another repository; refs/remotes/origin still names
/// the old one's branches. sync asks the new place what it has.
#[test]
fn sync_after_set_url_asks_the_new_place() {
    let (scenario, p) = one();
    let (elsewhere, _) = private_branch(&p);
    let (other, url) = scenario.bare("other.git");
    p.set_origin_url(&url);
    p.run(&["push", "-q", "--no-verify", "origin", "main"]);
    p.run(&["zippy", "sync", "origin"]);
    assert_eq!(other.listed(PARTS), p.trees_of("main"));
    checks::not_there(&other, &elsewhere);
}

/// A second remote lists a commit that this clone never pushed there. sync and
/// the next push send it nothing of that commit, and sync says what it did not
/// repair.
#[test]
fn sync_sends_nothing_for_a_commit_a_remote_only_lists() {
    let (scenario, p) = one();
    let (elsewhere, commit) = private_branch(&p);
    let (other, url) = scenario.bare("other.git");
    p.run(&["remote", "add", "other", &url]);
    p.run(&["push", "-q", "other", "main"]);
    // not pushed from here: git 2.56 notes a push by URL as a branch of the remote with that URL
    other.run(&["fetch", "-q", &scenario.url, "private:refs/heads/listed"]);
    assert_eq!(other.rev_parse("refs/heads/listed"), Some(commit));
    checks::not_there(&other, &elsewhere);
    let said = p.run(&["zippy", "sync", "other"]).stderr();
    checks::not_there(&other, &elsewhere);
    assert!(said.contains("refs/heads/listed") && said.contains("NOT repaired"), "{said}");
    other.run(&["update-ref", "-d", PARTS]); // the next push has to try twice
    next_version(&p);
    p.run(&["push", "-q", "other", "main"]);
    checks::not_there(&other, &elsewhere);
}

/// A tag pushed with --no-verify on a commit of no branch the origin has: sync
/// names it, with the commands that repair it, and they do.
#[test]
fn sync_names_a_tag_it_does_not_repair() {
    let (scenario, p) = one();
    let origin = &scenario.origin;
    let sync = || p.run(&["zippy", "sync", "origin"]).stderr();
    p.create_branch("release");
    next_version(&p);
    let tree = tree_of(&p, "a.docx");
    p.run(&["tag", "v1.0"]);
    p.run(&["push", "-q", "--no-verify", "origin", "v1.0"]);
    let said = sync();
    assert!(!origin.listed(PARTS).contains(&tree));
    let steps = ["refs/tags/v1.0", "NOT repaired", "1. git push origin release", "2. git zippy sync origin"];
    assert!(steps.iter().all(|s| said.contains(s)) && !said.contains("refs/heads/main"), "{said}");
    p.run(&["push", "-q", "origin", "v1.0"]); // up to date: git runs the hook with nothing to do
    assert!(!origin.listed(PARTS).contains(&tree));
    p.run(&["push", "-q", "origin", "release"]); // as the note says
    assert!(origin.listed(PARTS).contains(&tree));
    assert!(!sync().contains("NOT repaired"));
    // no local branch holds the commit: the note makes one
    p.run(&["checkout", "-q", "--detach"]);
    next_version(&p);
    p.run(&["tag", "v1.1"]);
    p.run(&["push", "-q", "--no-verify", "origin", "v1.1"]);
    let said = sync();
    let tip = p.head();
    assert!(said.contains(&format!("1. git branch zippy-repair {tip}")), "{said}");
    assert!(said.contains("2. git push origin zippy-repair"), "{said}");
    p.run(&["branch", "zippy-repair", &tip]);
    p.run(&["push", "-q", "origin", "zippy-repair"]);
    assert!(origin.listed(PARTS).contains(&tree_of(&p, "a.docx")));
    assert!(!sync().contains("NOT repaired"));
}

/// Container commits do not hold a remote's name or URL.
#[test]
fn container_commits_name_no_remote() {
    let (scenario, p) = one();
    let (other, url) = scenario.bare("other-with-a-name.git");
    next_version(&p);
    p.run(&["push", "-q", &url, "main"]);
    p.push();
    for repo in [&other, &scenario.origin, &*p] {
        let messages = repo.git(&["log", "--format=%B", PARTS]);
        assert!(!messages.contains("other-with-a-name") && !messages.contains("origin"), "{messages}");
    }
}

/// The hook reads every line git gives it, whatever the branch is called.
#[test]
fn branch_name_with_a_no_break_space() {
    let (scenario, p) = one();
    let name = "wip\u{a0}x";
    p.create_branch(name);
    next_version(&p);
    p.run(&["push", "-q", "origin", name]);
    assert!(scenario.origin.listed(PARTS).contains(&tree_of(&p, "a.docx")));
}

/// A pointer of another format cannot be read by any build: refused like other
/// unreadable pointers.
#[test]
fn push_refuses_a_pointer_of_another_format() {
    let (scenario, p) = one();
    let text = rewrite_pointer(&p.pointer_text("HEAD", "a.docx"), &[("PROFILE", Some("msword"))]);
    let before = p.head();
    p.commit_pointer("a.docx", text);
    let out = p.push_rejected(&["main"]);
    assert!(out.stderr().contains("pointer of another format"), "{}", out.output);
    checks::on_origin_at(&scenario, "main", &before);
}

/// The origin refuses the container and says that an object is missing. Those
/// words are the origin's: the push is not tried again, and git gc not blamed.
#[test]
fn push_is_not_repeated_on_the_remotes_word() {
    let (scenario, p) = one();
    p.edit_and_commit("a.docx", "a new version");
    let count = scenario.dir.join("count");
    let object = p.git(&["rev-parse", "HEAD^{tree}"]);
    let script = format!("echo x >> {}\necho 'missing object: {object}' >&2\nexit 1\n", scenario::quoted(&count));
    scenario.origin_hook("pre-receive", &script);
    let out = p.cmd(&["push", "-q", "origin", "main"]).run();
    checks::no_crash(&out);
    assert!(!out.ok() && !out.stderr().contains("git gc"), "{out}");
    assert_eq!(std::fs::read_to_string(count).unwrap().lines().count(), 1);
}

// --- what a remote's container says ---

/// The origin's container has another object under the next version's name: the
/// push still publishes the right one.
#[test]
fn entry_with_another_object_does_not_count_as_published() {
    let (scenario, p) = one();
    let origin = &scenario.origin;
    let old = tree_of(&p, "a.docx");
    let data = next_version(&p);
    let new = tree_of(&p, "a.docx");
    origin.set_container(&origin.tree_with(&format!("{PARTS}^{{tree}}"), &key(&new), |n| tree_line(&old, n)));
    p.fetch();
    p.push();
    assert_eq!(origin.git(&["rev-parse", &format!("{PARTS}:{}", key(&new))]), new);
    checks::verify(&p, &["HEAD"]);
    fresh_reads(&scenario, &scenario.url, "a.docx", &data);
}

/// The origin replaces its container with an empty one. A clone that fetches
/// keeps every version it had, across gc; its next push works, and `git zippy
/// sync` gives the origin its parts back.
#[test]
fn emptied_container_takes_nothing_from_a_clone() {
    let (scenario, p) = one();
    let origin = &scenario.origin;
    let first = p.read("a.docx");
    next_version(&p);
    p.push();
    let reader = scenario.clone("reader");
    origin.set_container(&origin.tree(&[]));
    for repo in [&reader, &p] {
        repo.fetch();
        repo.gc_prune();
        assert!(repo.checkout_bytes("HEAD~1", "a.docx") == first, "{}: a version was lost", repo.name);
    }
    let data = next_version(&p);
    p.push();
    p.run(&["zippy", "sync"]);
    assert!(origin.listed(PARTS).is_superset(&p.trees_of("main")));
    fresh_reads(&scenario, &scenario.url, "a.docx", &data);
}

/// Entries that are not `ab/cd/<object id>` are ignored.
#[test]
fn malformed_entries_are_ignored() {
    let (scenario, p) = one();
    let origin = &scenario.origin;
    let real = tree_of(&p, "a.docx");
    let blob = origin.hash_object("x");
    let empty = origin.tree(&[]);
    let mut tree = origin.tree_with(&format!("{PARTS}^{{tree}}"), "a€bc", |n| blob_line(&blob, n));
    tree = origin.tree_with(&tree, "zz/zz/not-an-oid", |n| tree_line(&empty, n));
    let wrong = format!("{}/{}/{}", &real[..2], &real[2..4], "f".repeat(40));
    tree = origin.tree_with(&tree, &wrong, |n| tree_line(&real, n));
    origin.set_container(&tree);
    p.fetch();
    checks::no_crash(&p.run(&["zippy", "sync"]));
    let data = next_version(&p);
    p.push();
    p.run(&["fsck", "--no-dangling", "--connectivity-only"]);
    fresh_reads(&scenario, &scenario.url, "a.docx", &data);
}

/// Names that are not ASCII, beside a sound entry: commits, pushes and `env`
/// go on.
#[test]
fn entries_with_names_that_are_not_ascii() {
    let (scenario, p) = one();
    let origin = &scenario.origin;
    let real = tree_of(&p, "a.docx");
    let empty = origin.tree(&[]);
    let leaf =
        origin.tree(&[tree_line(&real, &real), tree_line(&empty, "a\u{e9}"), tree_line(&empty, &"\u{e9}".repeat(20))]);
    let level = origin.tree(&[tree_line(&leaf, &real[2..4])]);
    origin.set_container(&origin.tree(&[tree_line(&level, &real[..2])]));
    p.fetch();
    checks::no_crash(&p.run(&["zippy", "env"]));
    let data = next_version(&p);
    p.push();
    fresh_reads(&scenario, &scenario.url, "a.docx", &data);
}

/// The origin's container lists a tree this clone also has, then no longer.
/// Each push builds on the container the origin has now, with this clone's own
/// parts only: the entry is not sent back.
#[test]
fn entries_a_remote_listed_are_not_sent_back() {
    let (scenario, p) = one();
    let origin = &scenario.origin;
    let [notes, copy] = [&*p, origin].map(|r| r.tree(&[blob_line(&r.hash_object("NOTES"), "notes.txt")]));
    assert_eq!(notes, copy);
    let before = origin.rev_parse(PARTS).unwrap();
    origin.set_container(&origin.tree_with(&format!("{PARTS}^{{tree}}"), &key(&notes), |n| tree_line(&notes, n)));
    p.fetch();
    origin.run(&["update-ref", PARTS, &before]);
    for _ in 0..2 {
        next_version(&p);
        p.push();
    }
    p.run(&["zippy", "sync"]);
    assert!(!origin.listed(PARTS).contains(&notes));
}

/// A container that lists one large tree at all 65,536 places, and an entry
/// that is itself a tree with very many paths: commits, pushes and `env` go on
/// without delay.
#[test]
fn container_that_lists_one_tree_everywhere() {
    let (scenario, p) = one();
    let origin = &scenario.origin;
    let many = origin.repeating_tree(b"x", 8, 16);
    let empty = origin.tree(&[]);
    let sound: Vec<String> = origin.listed(PARTS).into_iter().chain([many]).collect();
    let others = (0..20_000).map(|i| tree_line(&empty, &format!("{i:040x}").chars().rev().collect::<String>()));
    let leaf = origin.tree(&others.chain(sound.iter().map(|t| tree_line(t, t))).collect::<Vec<_>>());
    let everywhere =
        |tree: &str| origin.tree(&(0..256).map(|i| tree_line(tree, &format!("{i:02x}"))).collect::<Vec<_>>());
    origin.set_container(&everywhere(&everywhere(&leaf)));
    p.fetch();
    within(60, || p.run(&["zippy", "env"]));
    let data = within(60, || {
        let data = next_version(&p);
        p.push();
        data
    });
    // what was sound in it is held, the push built on it, and a clone reads the document
    assert!(sound.iter().all(|t| holds(&p, PARTS, t)));
    fresh_reads(&scenario, &scenario.url, "a.docx", &data);
}

/// The origin's refs/zippy/parts is a tag of the container, a blob or a tree:
/// the next push builds on the tag's commit or replaces the object.
fn container_that_is_no_commit(what: &str) {
    let (scenario, p) = one();
    let origin = &scenario.origin;
    let object = match what {
        "tag" => {
            origin.run(&["tag", "-a", "-m", "t", "container-tag", PARTS]);
            origin.git(&["rev-parse", "refs/tags/container-tag"])
        }
        "blob" => origin.hash_object("not a container"),
        _ => origin.tree(&[]),
    };
    origin.try_run(&["tag", "-d", "container-tag"]);
    origin.run(&["update-ref", "--no-deref", PARTS, &object]);
    p.fetch();
    let data = next_version(&p);
    p.push();
    assert_eq!(origin.git(&["cat-file", "-t", PARTS]), "commit");
    assert!(holds(origin, PARTS, &tree_of(&p, "a.docx")));
    if what != "tag" {
        p.run(&["zippy", "sync"]); // the replaced container lost the first version: sync gives it back
    }
    fresh_reads(&scenario, &scenario.url, "a.docx", &data);
    checks::verify(&p, &["HEAD"]);
}

cases! { container_that_is_no_commit: tag => ("tag"), blob => ("blob"), tree => ("tree") }

/// Fetch, the origin drops a version from its container, fetch again, with no
/// zippy command in between: the version the first fetch brought stays held
/// across gc.
#[test]
fn container_seen_only_between_two_plain_fetches_is_held() {
    let (scenario, p) = one();
    let origin = &scenario.origin;
    let reader = scenario.clone("reader");
    let data = next_version(&p);
    p.push();
    let (commit, tree) = (p.head(), tree_of(&p, "a.docx"));
    reader.fetch();
    origin.set_container(&origin.git(&["rev-parse", &format!("{PARTS}~1^{{tree}}")]));
    reader.fetch();
    assert!(!reader.listed(TRACKING).contains(&tree));
    reader.remove("a.docx");
    reader.run(&["checkout", "--", "a.docx"]); // the filter runs, and takes in what the fetches brought
    reader.gc_prune();
    assert!(reader.listed(PARTS).contains(&tree));
    assert!(reader.checkout_bytes(&commit, "a.docx") == data);
}

/// The same when the container ref names a tag for a while, and when it is gone
/// for one fetch.
#[test]
fn tagged_container_and_a_deleted_one_are_held() {
    let (scenario, p) = one();
    let origin = &scenario.origin;
    let reader = scenario.clone("reader");
    next_version(&p);
    p.push();
    let tree = tree_of(&p, "a.docx");
    let full = origin.rev_parse(PARTS).unwrap();
    let small = origin.git(&["commit-tree", &format!("{PARTS}~1^{{tree}}"), "-m", "small"]);
    let tag = format!("object {full}\ntype commit\ntag c\ntagger a <a@example.invalid> 0 +0000\n\nc\n");
    let tag = origin.cmd(&["mktag"]).input(tag).run().check().stdout();
    origin.run(&["update-ref", PARTS, tag.trim()]);
    reader.fetch();
    origin.run(&["update-ref", PARTS, &small]);
    reader.fetch();
    assert!(!reader.listed(TRACKING).contains(&tree));
    reader.remove("a.docx");
    reader.run(&["checkout", "--", "a.docx"]);
    assert!(reader.listed(PARTS).contains(&tree));
    // gone while zippy fetches; the ref's log is there for the next plain fetches
    origin.run(&["update-ref", "-d", PARTS]);
    reader.try_run(&["zippy", "sync"]);
    origin.run(&["update-ref", PARTS, &full]);
    reader.fetch();
    assert!(reader.path.join(".git/logs").join(TRACKING).is_file(), "no log of the ref");
}

// --- refs that stay in this clone ---

/// Someone who fetches from this clone does not see the refs with unpushed
/// versions.
#[test]
fn unpushed_versions_are_not_shown_to_others() {
    let (scenario, p) = one();
    next_version(&p);
    p.add_document("a.docx", document("docx").text(3, 77));
    assert!(p.rev_parse(STAGED).is_some() && p.rev_parse(LOCAL).is_some());
    let listed = scenario.origin.git(&["ls-remote", &scenario::file_url(&p.path)]);
    assert!(listed.contains("refs/heads/main"));
    assert!(!listed.contains(STAGED) && !listed.contains(LOCAL), "{listed}");
}

/// That setting is put back when it is gone; only then is the repository
/// marked as set up.
#[test]
fn hidden_refs_are_part_of_the_setup() {
    let (_scenario, p) = one();
    let hidden = || {
        let refs = p.git(&["config", "--get-all", "transfer.hideRefs"]);
        assert!(refs.contains(STAGED) && refs.contains(LOCAL), "{refs}");
    };
    hidden();
    p.run(&["config", "--unset-all", "transfer.hideRefs"]);
    p.run(&["config", "--unset", "zippy.setup"]);
    next_version(&p);
    hidden();
    assert_ne!(p.git(&["config", "zippy.setup"]), "");
}

/// Unpushed versions stay behind after uninstall: their ref is named.
#[test]
fn uninstall_says_what_stays_behind() {
    let (_scenario, p) = one();
    next_version(&p);
    let said = p.run(&["zippy", "uninstall", "--local"]).stdout();
    assert!(said.contains(LOCAL) && said.contains("never pushed"), "{said}");
}

/// A pointer whose TREE is a blob leaves refs/zippy/local a valid tree.
#[test]
fn local_ref_holds_only_trees() {
    let (_scenario, p) = one();
    let blob = p.hash_object("not a tree");
    let text = rewrite_pointer(&p.pointer_text("HEAD", "a.docx"), &[("TREE", Some(&blob))]);
    p.commit_pointer("b.docx", text);
    assert!(!p.listed(LOCAL).contains(&blob));
    p.run(&["fsck", "--no-dangling"]);
}

// --- a remote that does not stay still ---

/// Another push reaches the origin's container each time just before this one:
/// after three attempts the push ends, without the branch, and says so.
#[test]
fn container_that_moves_at_every_push() {
    let (scenario, p) = one();
    let before = scenario.origin.rev_parse("main").unwrap();
    let empty = scenario.origin.mktree("");
    // its own objects and refs, not those of the push it is in the middle of
    let script = format!(
        "while read old new ref; do\n  [ \"$ref\" = {PARTS} ] || continue\n  \
         unset GIT_QUARANTINE_PATH GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES\n  \
         git update-ref {PARTS} $(git commit-tree -m \"$new\" {empty})\ndone\n"
    );
    scenario.origin_hook("pre-receive", &script);
    next_version(&p);
    let out = p.try_run(&["push", "origin", "main"]);
    checks::no_crash(&out);
    let said = out.stderr();
    assert!(said.contains("the remote container moved; building on it (attempt 2)"), "{said}");
    assert!(!out.ok() && said.contains("after 3 attempts; the branch was not pushed"), "{said}");
    checks::on_origin_at(&scenario, "main", &before);
    std::fs::remove_file(scenario.origin.path.join("hooks/pre-receive")).unwrap();
    p.push();
    p.run(&["zippy", "sync"]); // the earlier versions, which the others removed
    checks::fresh_clone(&scenario);
}

/// What git runs on the origin's side for a fetch: it works `times` times.
fn fetches_work(scenario: &Scenario, p: &Client, times: usize) {
    let count = scenario::quoted(&scenario.dir.join("fetches"));
    let script = scenario.dir.join("some-fetches.sh");
    let line =
        format!("#!/bin/sh\necho x >> {count}\n[ $(wc -l < {count}) -le {times} ] || exit 1\ngit upload-pack \"$@\"\n");
    std::fs::write(&script, line).unwrap();
    p.run(&["config", "remote.origin.uploadpack", &format!("sh {}", scenario::quoted(&script))]);
}

/// The container moved and cannot be fetched: the push ends with the reason.
#[test]
fn moved_container_cannot_be_fetched() {
    let (scenario, p) = one();
    let other = scenario.fresh_clone();
    next_version(&other);
    other.push();
    p.create_branch("mine");
    p.add_document("b.docx", "small");
    p.commit("b");
    fetches_work(&scenario, &p, 0);
    let out = p.try_run(&["push", "origin", "mine"]);
    checks::no_crash(&out);
    assert!(!out.ok() && out.stderr().contains("moved, and fetching it failed, so the branch was not pushed"), "{out}");
    checks::not_on_origin(&scenario, "mine");
}

/// sync reads the container, and then cannot ask what branches there are.
#[test]
fn branches_of_a_remote_cannot_be_listed() {
    let (scenario, p) = one();
    next_version(&p);
    p.run(&["push", "-q", "--no-verify", "origin", "main"]);
    fetches_work(&scenario, &p, 1);
    let out = p.run(&["zippy", "sync"]);
    assert!(out.stderr().contains("could not list the branches of origin; nothing is published for them"), "{out}");
}

/// sync names ten refs it does not repair, then says that there are more.
#[test]
fn sync_names_ten_refs_at_most() {
    let (_scenario, p) = one();
    p.run(&["checkout", "-q", "--detach"]);
    for i in 0..12 {
        next_version(&p);
        p.run(&["tag", &format!("v{i:02}")]);
    }
    let without_documents = p.git(&["commit-tree", "-m", "notes", &p.mktree("")]);
    p.run(&["tag", "a-first", &without_documents]);
    p.run(&["push", "-q", "--no-verify", "origin", "--tags"]);
    let said = p.run(&["zippy", "sync"]).stderr();
    assert_eq!(said.matches("NOT repaired").count(), 10, "{said}");
    assert!(said.contains("... and more refs like these") && !said.contains("a-first"), "{said}");
}

/// git's own lines are read one by one; one this cannot read stops the push.
#[test]
fn hook_line_it_cannot_read() {
    let (_scenario, p) = one();
    let hook = |input: &str| p.cmd(&["zippy", "hook", "pre-push", "origin", "url"]).input(input).run();
    let out = hook("refs/heads/main 1234\n");
    checks::no_crash(&out);
    assert!(!out.ok() && out.stderr().contains("cannot read this line of the push: refs/heads/main 1234"), "{out}");
    hook("\n").check();
}

/// A commit with more folder levels than any project has is not walked: the
/// push is refused.
#[test]
fn commit_with_too_many_folder_levels() {
    let (_scenario, p) = one();
    let tree = p.repeating_tree(&p.pointer_text("HEAD", "a.docx"), 520, 1);
    let commit = p.git(&["commit-tree", "-p", "HEAD", "-m", "deep", &tree]);
    let out = within(60, || p.try_run(&["push", "origin", &format!("{commit}:refs/heads/deep")]));
    checks::no_crash(&out);
    assert!(!out.ok() && out.stderr().contains("more than 512 folder levels"), "{out}");
}

// --- who and where ---

/// Without a name and an address the refs of zippy still get their commits
/// (git itself asks for both before a commit; some tools do not).
#[test]
fn nobody_is_named_in_the_configuration() {
    let (scenario, p) = one();
    p.add_paragraph("a.docx");
    p.run(&["-c", "core.hooksPath=/nowhere", "commit", "-q", "-m", "by a tool that runs no hooks"]);
    let nobody = ["GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "GIT_COMMITTER_NAME", "GIT_COMMITTER_EMAIL"].map(|n| (n, ""));
    // a home folder without a configuration
    let home = ["HOME", "HOMEDRIVE", "USERPROFILE", "XDG_CONFIG_HOME"].map(|n| (n, scenario.dir.to_str().unwrap()));
    p.cmd(&["zippy", "hook", "post-commit"]).envs(&nobody).envs(&home).env("HOMEPATH", "").run().check();
    assert_eq!(p.git(&["log", "-1", "--format=%an <%ae>", LOCAL]), "git-zippy <git-zippy@localhost>");
}
