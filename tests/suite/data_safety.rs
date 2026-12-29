//! Nothing people have gets lost:
//!
//! - a remote gets the parts of every commit it is sent, also when another
//!   remote already has them; verify judges each remote by its own container;
//! - track and untrack keep what else is in .gitattributes and .gitignore;
//! - uninstall gives a repository that uses git-lfs its hooks back;
//! - where zippy's hooks cannot run, adding a document says so, and `git zippy
//!   sync` publishes what they would have;
//! - a version staged or checked out in one worktree survives what happens in
//!   another.

use std::collections::BTreeSet;

use crate::framework::git::fields;
use crate::framework::tasks::make_executable;
use crate::framework::*;
use crate::local_ref::{LOCAL, PARTS, STAGED, holds};

/// The parts trees that refs/zippy/staged keeps.
fn staged_trees(p: &Repo) -> BTreeSet<String> {
    if p.rev_parse(STAGED).is_none() {
        return BTreeSet::new();
    }
    let list = p.git(&["ls-tree", "-r", "-d", STAGED]);
    let deep = list.lines().filter(|l| l.split('\t').nth(1).unwrap().matches('/').count() == 2);
    deep.map(|l| git::words(l)[2].clone()).collect()
}

// --- a second remote ---

/// Bob pulled Ana's version and pushes to a backup. "The origin has it" says
/// nothing about the backup: it has to get Ana's parts too.
#[test]
fn second_remote_gets_parts_another_one_already_has() {
    let (scenario, ana) = pushed(Pushed::default());
    let bob = scenario.clone("bob");
    let (backup, url) = scenario.bare("backup.git");
    bob.run(&["remote", "add", "backup", &url]);
    bob.edit_and_commit("a.docx", "bob's edit");
    bob.push();
    bob.run(&["push", "-q", "backup", "main"]);
    ana.pull(None);
    ana.edit_and_commit("a.docx", "ana's edit");
    ana.push();
    let tree = &ana.pointer("HEAD", "a.docx")["TREE"];
    bob.pull(None);
    assert!(!holds(&backup, PARTS, tree), "the backup should lack ana's tree here");
    bob.run(&["push", "-q", "backup", "main"]);
    assert!(holds(&backup, PARTS, tree), "the backup lacks the parts of a commit it was sent");
    let clone = scenario.clone_from(&url, "from-backup", &[], &[]);
    checks::worktree(&clone);
    assert_eq!(checks::all_versions(&clone, &["origin/main"]), 3);
}

/// A branch pushed to a second remote without the hook: verify names that
/// remote, and `git zippy sync REMOTE` publishes the parts there.
#[test]
fn verify_judges_each_remote_and_sync_repairs_it() {
    let (scenario, _p) = pushed(Pushed::default());
    let bob = scenario.clone("bob");
    let (_, url) = scenario.bare("backup.git");
    bob.run(&["remote", "add", "backup", &url]);
    bob.run(&["push", "-q", "--no-verify", "backup", "main"]);
    bob.run(&["fetch", "-q", "backup"]);
    let out = bob.try_run(&["zippy", "verify"]);
    assert!(!out.ok(), "{out}");
    for text in ["NOT PUBLISHED  a.docx", "backup", "git zippy sync"] {
        assert!(out.stdout().contains(text), "{text}: {out}");
    }
    bob.run(&["zippy", "sync", "backup"]);
    checks::verify(&bob, &["HEAD"]);
    checks::worktree(&scenario.clone_from(&url, "from-backup", &[], &[]));
}

/// Documents committed without zippy are no pointers; the summary counts them
/// apart.
#[test]
fn verify_counts_plain_documents_apart() {
    let scenario = Scenario::new();
    let p = scenario.clone("publisher");
    p.track();
    for name in ["one.docx", "two.docx"] {
        p.stage_blob(name, document("docx").bytes());
    }
    p.commit("committed without zippy");
    let said = p.run(&["zippy", "verify", "HEAD"]).stdout();
    assert!(said.contains("PLAIN DOCUMENT  one.docx"), "{said}");
    assert!(said.contains("0 pointer(s) at HEAD: 0 ok, 0 problem(s); 2 document(s) stored whole"), "{said}");
}

// --- track and untrack ---

/// Bytes that are not UTF-8, CRLF line ends, other patterns and other
/// attributes on the same pattern survive.
#[test]
fn track_keeps_everything_else_in_the_files() {
    let scenario = Scenario::new();
    let p = scenario.clone("publisher");
    let others = b"# caf\xe9 rules\r\n*.png filter=lfs diff=lfs merge=lfs -text\r\n";
    let ignored = b"# r\xe9sum\xe9\nbuild/\nsecret.env\n";
    let is = |line: &str| assert!(p.read(".gitattributes") == [&others[..], line.as_bytes()].concat(), "not {line}");
    p.write(".gitattributes", [&others[..], b"*.docx diff=word\r\n"].concat());
    p.write(".gitignore", ignored);
    p.run(&["zippy", "track", "*.docx", "--lfs"]);
    is("*.docx filter=zippy merge=binary -text zippy-lfs=jpg,jpeg,png diff=word\r\n");
    assert!(p.read(".gitignore").starts_with(ignored));
    assert!(String::from_utf8_lossy(&p.read(".gitignore")).contains("~$*"));
    let said = p.run(&["zippy", "track", "*.docx"]).stdout(); // no --lfs: documented to drop zippy-lfs
    assert!(said.contains("zippy-lfs removed"), "{said}");
    let docx = "*.docx filter=zippy merge=binary -text diff=word\r\n";
    is(docx);
    p.run(&["zippy", "track", "*.odt"]);
    let both = format!("{docx}*.odt filter=zippy merge=binary -text\r\n");
    is(&both);
    assert!(p.run(&["zippy", "untrack", "*.epub"]).stdout().contains("was not tracked"));
    is(&both);
    p.run(&["zippy", "untrack", "*.odt"]);
    is(docx);
}

#[test]
fn untrack_without_gitattributes_creates_nothing() {
    let scenario = Scenario::new();
    let p = scenario.clone("publisher");
    p.run(&["zippy", "untrack", "*.docx"]);
    assert!(!p.exists(".gitattributes"));
}

/// An unreadable .gitattributes is an error, not an empty file to overwrite.
#[cfg(unix)]
#[test]
fn track_refuses_a_file_it_cannot_read() {
    use std::os::unix::fs::PermissionsExt;
    if unsafe { libc::geteuid() } == 0 {
        println!("not tested: root can read everything");
        return;
    }
    let scenario = Scenario::new();
    let p = scenario.clone("publisher");
    p.write(".gitattributes", "*.png filter=lfs\n");
    let mode = |m| std::fs::set_permissions(p.path.join(".gitattributes"), std::fs::Permissions::from_mode(m)).unwrap();
    mode(0);
    let out = p.try_run(&["zippy", "track", "*.docx"]);
    mode(0o644);
    checks::no_crash(&out);
    assert!(!out.ok() && out.stderr().contains("cannot read"), "{out}");
    assert_eq!(p.read_text(".gitattributes"), "*.png filter=lfs\n");
}

// --- hooks ---

/// zippy's pre-push replaced git-lfs's and ran it. After uninstall git-lfs's
/// own is there again, or pushes would stop uploading LFS objects.
#[test]
fn uninstall_restores_git_lfs_hooks() {
    let (_scenario, p) = pushed(Pushed::default());
    p.install_hook("pre-push", "command -v git-lfs >/dev/null 2>&1 || exit 2\ngit lfs pre-push \"$@\"\n");
    p.run(&["config", "--unset", "zippy.setup"]);
    assert!(p.run(&["zippy", "install"]).stdout().contains("replaced git-lfs"));
    let said = p.run(&["zippy", "uninstall"]).stdout();
    assert!(said.contains("git-lfs") && said.contains("restored"), "{said}");
    let hook = p.read_text(".git/hooks/pre-push");
    assert!(hook.contains("git lfs pre-push") && !hook.contains("zippy"), "{hook}");
}

/// With core.hooksPath no zippy hook runs: every add of a document says so
/// with the lines to add, a push sends no parts, verify reports it and `git
/// zippy sync` publishes the version. Once the team's hooks call zippy, the
/// warning stops and pushes publish.
#[test]
fn hooks_path_warns_on_add_and_sync_publishes() {
    let (scenario, p) = pushed(Pushed::default());
    let shared = scenario.dir.join("team-hooks");
    std::fs::create_dir(&shared).unwrap();
    p.run(&["config", "core.hooksPath", shared.to_str().unwrap()]);
    p.run(&["config", "--unset", "zippy.setup"]);
    let doc = p.edit("a.docx");
    p.write("a.docx", scenario.register(doc.edit_text(901)));
    let said = p.run(&["add", "a.docx"]).stderr();
    for text in ["hooks do not run", "hook pre-push", "git zippy sync"] {
        assert!(said.contains(text), "{text}: {said}");
    }
    p.commit("no hooks here");
    let tree = p.pointer("HEAD", "a.docx")["TREE"].clone();
    p.push();
    assert!(!holds(&scenario.origin, PARTS, &tree));
    let report = p.try_run(&["zippy", "verify"]);
    assert!(!report.ok() && report.stdout().contains("NOT PUBLISHED  a.docx"), "{report}");
    p.run(&["zippy", "sync", "origin"]);
    assert!(holds(&scenario.origin, PARTS, &tree));
    checks::verify(&p, &["HEAD"]);
    checks::fresh_clone(&scenario);
    // the team adds the lines the warning printed
    for (name, args) in [("pre-push", " \"$@\""), ("post-commit", "")] {
        std::fs::write(shared.join(name), format!("#!/bin/sh\ngit zippy hook {name}{args}\n")).unwrap();
        make_executable(&shared.join(name));
    }
    p.write("a.docx", scenario.register(doc.edit_text(902)));
    let said = p.run(&["add", "a.docx"]).stderr();
    assert!(!said.contains("hooks do not run"), "{said}");
    p.commit("hooks in the team folder");
    p.push();
    assert!(holds(&scenario.origin, PARTS, &p.pointer("HEAD", "a.docx")["TREE"]));
    checks::fresh_clone(&scenario);
}

// --- linked worktrees ---

pub fn worktree(p: &Client, name: &str, args: &[&str]) -> Client {
    let path = p.path.with_file_name(name);
    p.run(&[&["worktree", "add", "-q", path.to_str().unwrap()], args].concat());
    p.scenario.client_at(path)
}

/// refs/zippy/staged is shared by all worktrees. A commit in one must not drop
/// the version staged in another.
#[test]
fn version_staged_in_another_worktree_survives_a_commit() {
    let (_scenario, p) = pushed(Pushed::default());
    let other = worktree(&p, "other", &["-b", "other"]);
    let data = other.edit("a.docx").bytes();
    let tree = fields(&other.index_blob("a.docx"))["TREE"].clone();
    assert!(staged_trees(&p).contains(&tree));
    p.edit_and_commit("a.docx", "commit in the main worktree");
    assert!(staged_trees(&p).contains(&tree), "a commit dropped another worktree's staged version");
    p.gc_prune();
    other.commit("the staged version");
    other.remove("a.docx");
    other.run(&["checkout", "--", "a.docx"]);
    assert!(other.read("a.docx") == data);
}

/// No branch names a commit on a detached HEAD in a linked worktree; prune in
/// the main one keeps its parts.
#[test]
fn prune_keeps_what_another_worktree_has_checked_out() {
    let (_scenario, p) = pushed(Pushed::default());
    let other = worktree(&p, "detached", &["--detach"]);
    other.edit_and_commit("a.docx", "on a detached HEAD");
    let tree = other.pointer("HEAD", "a.docx")["TREE"].clone();
    assert!(holds(&p, LOCAL, &tree));
    p.run(&["zippy", "prune"]);
    assert!(holds(&p, LOCAL, &tree), "prune dropped the parts of another worktree's HEAD");
    p.gc_prune();
    assert_eq!(checks::all_versions(&other, &["HEAD"]), 2);
}

/// Commit, `reset --soft` and expired reflogs: only the index still names the
/// version, and prune keeps its parts.
#[test]
fn prune_keeps_a_version_only_the_index_names() {
    let (_scenario, p) = pushed(Pushed::default());
    let doc = p.edit_and_commit("a.docx", "to be un-committed");
    let tree = p.pointer("HEAD", "a.docx")["TREE"].clone();
    p.run(&["reset", "-q", "--soft", "HEAD~1"]);
    p.run(&["reflog", "expire", "--expire=now", "--all"]);
    p.run(&["zippy", "prune"]);
    assert!(holds(&p, LOCAL, &tree) || staged_trees(&p).contains(&tree), "prune dropped it");
    p.gc_prune();
    p.commit("committed again");
    p.remove("a.docx");
    p.run(&["checkout", "--", "a.docx"]);
    assert!(p.read("a.docx") == doc.bytes());
}

/// zlib decides the bytes of every rebuilt document, so it has to be the one
/// inside the program, never the machine's library.
#[test]
fn zlib_is_built_in() {
    let out = Repo::new(&env::ENV.home).git(&["zippy", "env"]);
    let line = out.lines().find(|l| l.starts_with("zlib ")).unwrap();
    assert!(line.contains("built in"), "{line}");
}
