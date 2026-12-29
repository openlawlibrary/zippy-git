//! refs/zippy/local and refs/zippy/staged: clean records every new version in
//! staged, post-commit keeps the parts trees of new commits in local, and
//! neither is pushed. pre-push publishes only the trees of the commits it
//! pushes and drops them from local. So versions never pushed (other branches,
//! amended or squashed commits) stay on this machine.

use crate::framework::git::fields;
use crate::framework::*;

pub const LOCAL: &str = "refs/zippy/local";
pub const PARTS: &str = "refs/zippy/parts";
pub const STAGED: &str = "refs/zippy/staged";

/// Does a container ref have this parts tree?
pub fn holds(repo: &Repo, container: &str, tree: &str) -> bool {
    // not repo.rev_parse: its ^{object} would become part of the path
    let place = format!("{container}:{}/{}/{tree}", &tree[..2], &tree[2..4]);
    repo.succeeds(&["rev-parse", "-q", "--verify", &place])
}

fn tree_at_head(p: &Client) -> String {
    p.pointer("HEAD", "a.docx")["TREE"].clone()
}

fn staged_tree(p: &Client) -> String {
    fields(&p.index_blob("a.docx"))["TREE"].clone()
}

#[test]
fn unpushed_versions_stay_local() {
    let (scenario, p) = pushed(Pushed::default());
    p.edit_and_commit("a.docx", "draft");
    let amended_away = tree_at_head(&p);
    p.edit("a.docx");
    p.amend();
    let published = tree_at_head(&p);
    p.create_branch("draft");
    p.edit_and_commit("a.docx", "never pushed");
    let on_branch = tree_at_head(&p);
    checks::verify(&p, &["HEAD"]); // local versions are fine locally
    p.checkout("main");
    p.push();
    checks::origin_lacks(&scenario, [&amended_away, &on_branch]);
    assert!(holds(&p, PARTS, &published) && !holds(&p, LOCAL, &published));
    assert!(holds(&p, LOCAL, &on_branch) && holds(&p, LOCAL, &amended_away));
    assert_eq!(scenario.origin.rev_parse(LOCAL), None, "refs/zippy/local must never be pushed");
    checks::all_versions(&p, &["main", "draft"]);
    checks::fresh_clone(&scenario);
}

/// Commits on two branches: pushing one publishes its tree only, pushing the
/// other the rest, and local ends empty.
#[test]
fn branches_publish_one_at_a_time() {
    let (scenario, p) = pushed(Pushed::default());
    p.create_branch("a");
    p.edit_and_commit("a.docx", "on a");
    let on_a = tree_at_head(&p);
    p.run(&["checkout", "-q", "-b", "b", "main"]);
    p.edit_and_commit("a.docx", "on b");
    let on_b = tree_at_head(&p);
    assert!(holds(&p, LOCAL, &on_a) && holds(&p, LOCAL, &on_b));

    p.push_ref("a");
    assert!(holds(&p, PARTS, &on_a) && !holds(&p, PARTS, &on_b));
    assert!(!holds(&p, LOCAL, &on_a) && holds(&p, LOCAL, &on_b));
    checks::origin_lacks(&scenario, [&on_b]);

    p.push_ref("b");
    assert!(holds(&p, PARTS, &on_b));
    assert_eq!(p.rev_parse(LOCAL), None, "everything is published");
    checks::fresh_clone(&scenario);
}

/// `git zippy prune` keeps a deleted branch's trees while the reflog names its
/// commit, so that it can be recovered, and drops them afterwards.
#[test]
fn prune_keeps_what_the_reflog_names() {
    let (_scenario, p) = pushed(Pushed::default());
    p.create_branch("gone");
    p.edit_and_commit("a.docx", "on a branch that will be deleted");
    let (gone, tree) = (p.head(), tree_at_head(&p));
    p.checkout("main");
    p.run(&["branch", "-q", "-D", "gone"]);

    assert!(p.git(&["zippy", "prune"]).contains("0 parts tree(s) dropped"));
    assert!(holds(&p, LOCAL, &tree));
    p.run(&["branch", "recovered", &gone]);
    assert_eq!(checks::all_versions(&p, &["recovered"]), 2);
    p.run(&["branch", "-q", "-D", "recovered"]);

    p.run(&["reflog", "expire", "--expire=now", "--expire-unreachable=now", "--all"]);
    assert!(p.git(&["zippy", "prune"]).contains("1 parts tree(s) dropped"));
    assert_eq!(p.rev_parse(LOCAL), None);
    checks::verify(&p, &["main"]);
}

/// A version is in refs/zippy/staged as soon as it is staged. A commit made
/// without hooks stays protected and verifies, the push publishes it, and the
/// next commit with hooks empties the staged ref.
#[test]
fn versions_are_protected_before_any_commit() {
    let (_scenario, p) = pushed(Pushed::default());
    p.edit("a.docx");
    let tree = staged_tree(&p);
    let pointer = p.git(&["rev-parse", ":a.docx"]); // the key in staged
    let place = format!("{STAGED}:{}/{}/{pointer}", &pointer[..2], &pointer[2..4]);
    assert_eq!(p.git(&["rev-parse", "-q", "--verify", &place]), tree);
    assert!(!holds(&p, LOCAL, &tree));
    p.run(&["-c", "core.hooksPath=/nonexistent", "commit", "-q", "-m", "no hooks"]);
    checks::verify(&p, &["HEAD"]);
    p.push();
    assert!(holds(&p, PARTS, &tree));
    p.edit_and_commit("a.docx", "with hooks");
    assert_eq!(p.rev_parse(STAGED), None, "everything committed: nothing left staged");
}

/// A version that only a stash names stays in staged across commits, survives
/// gc, and `git stash pop` brings it back.
#[test]
fn stashed_version_survives_gc() {
    let (_scenario, p) = pushed(Pushed::default());
    p.edit("a.docx");
    let edited = p.read("a.docx");
    let tree = staged_tree(&p);
    p.run(&["stash", "-q"]);
    p.write("notes.txt", b"another commit while the stash waits\n");
    p.run(&["add", "notes.txt"]);
    p.commit("unrelated"); // post-commit tidies staged
    assert!(p.git(&["ls-tree", "-r", "-d", STAGED]).contains(&tree));
    p.run(&["gc", "-q", "--prune=now"]);
    p.run(&["stash", "pop", "-q"]);
    assert!(p.read("a.docx") == edited);
}

/// Two versions staged in a row, then a commit: the first leaves staged,
/// because nothing names it any more; the second is in local.
#[test]
fn replaced_staged_version_is_dropped_at_commit() {
    let (_scenario, p) = pushed(Pushed::default());
    p.edit("a.docx");
    let first = staged_tree(&p);
    p.edit("a.docx");
    let second = staged_tree(&p);
    let staged = p.git(&["ls-tree", "-r", "-d", STAGED]);
    assert!(staged.contains(&first) && staged.contains(&second));
    p.commit("second version");
    assert_eq!(p.rev_parse(STAGED), None);
    assert!(holds(&p, LOCAL, &second) && !holds(&p, LOCAL, &first));
}

/// Cleans at the same time (an editor's background status beside the user's
/// add) race on refs/zippy/staged; every version must be recorded.
#[test]
fn concurrent_cleans_record_every_version() {
    let (_scenario, p) = pushed(Pushed::default());
    for round in 0..3 {
        let paths: Vec<String> = (0..12).map(|i| format!("par{round}-{i}.docx")).collect();
        for (i, path) in paths.iter().enumerate() {
            p.write(path, document("docx").text(20, 1000 + 20 * round + i as u64).bytes());
        }
        let oids: Vec<String> = std::thread::scope(|s| {
            let clean = |path: &str| p.git(&["hash-object", "-w", "--path", path, path]);
            let running: Vec<_> = paths.iter().map(|path| s.spawn(move || clean(path))).collect();
            running.into_iter().map(|t| t.join().unwrap()).collect()
        });
        let staged = p.git(&["ls-tree", "-r", "-d", "--name-only", "-t", STAGED]);
        let lost: Vec<_> = paths.iter().zip(&oids).filter(|(_, oid)| !staged.contains(*oid)).collect();
        assert!(lost.is_empty(), "not recorded in {STAGED}: {lost:?}");
    }
}

/// A rebase puts a staged version aside (--autostash) and stops at a conflict:
/// a file of the rebase is all that names it. A commit meanwhile does not end
/// its protection from gc, and it is back after the rebase.
#[test]
fn version_put_aside_by_a_rebase_is_kept() {
    let (_scenario, p) = pushed(Pushed::docs(&[("a.docx", "text")]));
    p.create_branch("topic");
    for (branch, text) in [("topic", "one\n"), ("main", "two\n")] {
        p.checkout(branch);
        p.write("notes.txt", text);
        p.run(&["add", "notes.txt"]);
        p.commit(branch);
    }
    p.checkout("topic");
    p.edit("a.docx");
    let data = p.read("a.docx");
    let tree = git::fields(&p.index_blob("a.docx"))["TREE"].clone();
    assert!(!p.succeeds(&["rebase", "-q", "--autostash", "main"]));
    assert!(p.read("a.docx") != data, "put aside");
    p.run(&["zippy", "hook", "post-commit"]);
    assert!(p.git(&["ls-tree", "-r", "-d", STAGED]).contains(&tree));
    p.run(&["rebase", "--abort"]);
    assert!(p.read("a.docx") == data);
}
