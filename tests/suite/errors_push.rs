//! Pushes that fail or go somewhere unusual, and repositories whose hooks are
//! not zippy's.
//!
//! - a branch reaches the origin only after the parts its pointers need;
//! - a failed push loses nothing: the versions stay in refs/zippy/local and a
//!   later push publishes them;
//! - every target (another remote, a tag, several refs at once) gets the parts
//!   of what it receives, and a clone of it checks out.

use crate::framework::tasks::{make_executable, rewrite_pointer};
use crate::framework::*;
use crate::local_ref::{LOCAL, PARTS, holds};

/// A commit whose pointer names something this clone does not have, or no
/// parts tree at all: refused with the document's name; neither the branch nor
/// the container moves.
#[track_caller]
fn refused(tree: impl Fn(&Client) -> Option<String>, reason: impl Fn(&Client, &str) -> String) {
    let (scenario, p) = pushed(Pushed::default());
    let (before, container) = (p.head(), scenario.origin.rev_parse(PARTS));
    let tree = tree(&p);
    let text = rewrite_pointer(&p.pointer_text("HEAD", "a.docx"), &[("TREE", tree.as_deref())]);
    p.commit_pointer("a.docx", text);
    let out = p.push_rejected(&["main"]);
    checks::no_crash(&out);
    let reason = reason(&p, &tree.unwrap_or_default());
    assert!(out.stderr().contains("a.docx") && out.stderr().contains(&reason), "{}", out.output);
    checks::on_origin_at(&scenario, "main", &before);
    assert_eq!(scenario.origin.rev_parse(PARTS), container);
}

#[test]
fn push_refuses_a_pointer_without_parts() {
    refused(|_| Some("3".repeat(40)), |_, tree| tree[..12].into());
}

#[test]
fn push_refuses_a_tree_that_is_no_tree() {
    refused(|p| Some(p.hash_object("not a tree\n")), |_, tree| tree[..12].into());
}

#[test]
fn push_refuses_an_unreadable_pointer() {
    refused(|_| None, |_, _| "no TREE line".into());
    refused(|_| None, |p, _| p.head()[..12].into()); // the commit is named too
}

#[test]
fn unreachable_origin_loses_nothing() {
    let (scenario, p) = pushed(Pushed::default());
    p.edit_and_commit("a.docx", "offline edit");
    let tree = p.pointer("HEAD", "a.docx")["TREE"].clone();
    let out = p.offline(|| p.try_run(&["push", "origin", "main"]));
    checks::no_crash(&out);
    assert!(!out.ok());
    assert!(holds(&p, LOCAL, &tree));
    checks::verify(&p, &["HEAD"]);
    p.push();
    assert!(holds(&p, PARTS, &tree) && !holds(&p, LOCAL, &tree));
    checks::fresh_clone(&scenario);
}

/// The origin takes the container and refuses the branch (a protected one):
/// the extra parts do no harm, and the same commits pushed to another branch
/// check out.
#[test]
fn branch_rejected_after_the_container_was_accepted() {
    let (scenario, p) = pushed(Pushed::default());
    let before = p.head();
    scenario.origin_hook(
        "pre-receive",
        "while read old new ref; do [ \"$ref\" = refs/heads/main ] && \
         { echo \"main is protected\" >&2; exit 1; }; done; exit 0\n",
    );
    p.edit_and_commit("a.docx", "for review");
    let out = p.push_rejected(&["main"]);
    assert!(out.stderr().contains("protected"), "{}", out.output);
    checks::on_origin_at(&scenario, "main", &before);
    p.push_ref("HEAD:refs/heads/review");
    checks::on_origin_at(&scenario, "review", &p.head());
    checks::fresh_clone(&scenario);
}

/// The origin's container was set to something that is no commit (a bad
/// force-push, a broken server tool): the next push replaces it with every
/// version this clone knows.
#[test]
fn origin_container_that_is_no_commit_is_replaced() {
    let (scenario, p) = pushed(Pushed::default());
    let origin = &scenario.origin;
    origin.run(&["update-ref", PARTS, &origin.hash_object("not a commit")]);
    p.edit_and_commit("a.docx", "edit");
    checks::no_crash(&p.push());
    assert_eq!(origin.git(&["cat-file", "-t", PARTS]), "commit");
    checks::on_origin_at(&scenario, "main", &p.head());
    checks::fresh_clone(&scenario);
    checks::verify(&p, &["HEAD~1"]);
}

/// The next push makes the container again, old versions included.
#[test]
fn origin_container_deleted() {
    let (scenario, p) = pushed(Pushed::default());
    p.edit_and_commit("a.docx", "v2");
    p.push();
    scenario.origin.run(&["update-ref", "-d", PARTS]);
    p.edit_and_commit("a.docx", "v3");
    p.push();
    let fresh = checks::fresh_clone(&scenario);
    assert_eq!(checks::all_versions(&fresh, &["origin/main"]), 3);
}

/// `git push origin main feature v1`: the parts of every pushed commit are
/// published, the annotated tag's too.
#[test]
fn several_refs_and_a_tag_in_one_push() {
    let (scenario, p) = pushed(Pushed::default());
    p.edit_and_commit("a.docx", "for the tag");
    p.run(&["tag", "-a", "v1", "-m", "release 1"]);
    let tagged = p.read("a.docx");
    p.create_branch("feature");
    p.edit_and_commit("a.docx", "on feature");
    p.checkout("main");
    p.edit_and_commit("a.docx", "main after the tag");
    p.run(&["push", "-q", "origin", "main", "feature", "v1"]);
    let fresh = checks::fresh_clone(&scenario);
    fresh.checkout("v1");
    assert!(fresh.read("a.docx") == tagged);
    checks::worktree(&fresh);
}

/// Only a tag, on a commit that no branch has.
#[test]
fn lightweight_tag_alone() {
    let (scenario, p) = pushed(Pushed::default());
    p.create_branch("tmp");
    p.edit_and_commit("a.docx", "only tagged");
    p.run(&["tag", "only-tag"]);
    let data = p.read("a.docx");
    p.checkout("main");
    p.run(&["branch", "-q", "-D", "tmp"]);
    p.run(&["push", "-q", "origin", "only-tag"]);
    let fresh = scenario.fresh_clone();
    fresh.checkout("only-tag");
    assert!(fresh.read("a.docx") == data);
}

#[test]
fn delete_a_remote_branch() {
    let (scenario, p) = pushed(Pushed::default());
    p.create_branch("gone");
    p.edit_and_commit("a.docx", "on gone");
    p.push();
    checks::no_crash(&p.run(&["push", "-q", "origin", "--delete", "gone"]));
    checks::not_on_origin(&scenario, "gone");
    checks::fresh_clone(&scenario);
}

/// A second remote (a backup, a fork) gets its own container, and its fetch
/// refspec is added.
#[test]
fn push_to_a_second_remote() {
    let (scenario, p) = pushed(Pushed::default());
    let (backup, url) = scenario.bare("backup.git");
    p.run(&["remote", "add", "backup", &url]);
    p.edit_and_commit("a.docx", "v2");
    p.run(&["push", "-q", "backup", "main"]);
    assert!(backup.rev_parse(PARTS).is_some(), "no container on the second remote");
    assert!(p.git(&["config", "--get-all", "remote.backup.fetch"]).contains("refs/zippy-remotes/backup/parts"));
    let clone = scenario.clone_from(&url, "from-backup", &[], &[]);
    checks::worktree(&clone);
    checks::verify(&clone, &["origin/main"]);
    assert_eq!(checks::all_versions(&clone, &["origin/main"]), 2);
}

/// `git push URL main`: the container goes to that URL too.
#[test]
fn push_to_a_url_without_a_remote() {
    let (scenario, p) = pushed(Pushed::default());
    let (_, url) = scenario.bare("by-url.git");
    p.edit_and_commit("a.docx", "v2");
    checks::no_crash(&p.run(&["push", "-q", &url, "main"]));
    assert_eq!(checks::worktree(&scenario.clone_from(&url, "from-url", &[], &[])), 1);
}

/// `git push --mirror` would send refs that never leave a clone: refused
/// before anything is sent, with what to run instead, and that works.
#[test]
fn mirror_push_does_not_publish_local_refs() {
    let (scenario, p) = pushed(Pushed::default());
    p.create_branch("unpushed");
    p.edit_and_commit("a.docx", "on a branch");
    p.checkout("main");
    p.edit("a.docx"); // staged, not committed
    let before = scenario.origin.git(&["for-each-ref"]);
    let out = p.try_run(&["push", "--mirror", "origin"]);
    checks::no_crash(&out);
    assert!(!out.ok() && out.stderr().contains(LOCAL) && out.stderr().contains("--all"), "{out}");
    assert_eq!(scenario.origin.git(&["for-each-ref"]), before);
    p.run(&["push", "-q", "origin", "--all"]);
    for prefix in [LOCAL, "refs/zippy/staged", "refs/zippy-remotes/"] {
        assert_eq!(scenario.origin.refs(prefix), [""; 0], "{prefix} reached the origin");
    }
    checks::fresh_clone(&scenario);
}

/// Moving a repository to another server (`clone --mirror`, then `push
/// --mirror`) works: a mirror clone has no local zippy refs. (Without LFS: its
/// objects take `git lfs push --all`.)
#[test]
fn mirror_of_a_mirror_clone() {
    let (scenario, p) = pushed(Pushed { lfs: Lfs::No, ..Pushed::default() });
    p.edit_and_commit("a.docx", "v2");
    p.push();
    scenario.at(&*scenario.dir.path).run(&["clone", "-q", "--mirror", &scenario.url, "mirror.git"]);
    let (_, url) = scenario.bare("new-server.git");
    scenario.at(scenario.dir.join("mirror.git")).run(&["push", "-q", "--mirror", &url]);
    let clone = scenario.clone_from(&url, "from-new-server", &[], &[]);
    checks::worktree(&clone);
    assert_eq!(checks::all_versions(&clone, &["origin/main"]), 2);
}

// --- hooks that are not zippy's ---

/// Someone's own pre-push hook is kept: install says what to add to it, env
/// flags it. --force replaces it, and pushes publish parts again.
#[test]
fn foreign_pre_push_hook_is_left_alone() {
    let (scenario, p) = pushed(Pushed::default());
    p.install_hook("pre-push", "echo my own checks\nexit 0\n");
    let said = p.run(&["zippy", "install"]).stdout();
    assert!(said.contains("pre-push: left alone") && said.contains("hook pre-push"), "{said}");
    assert!(p.read_text(".git/hooks/pre-push").starts_with("#!/bin/sh\necho my own checks"));
    assert!(p.git(&["zippy", "env"]).contains("foreign"));
    let said = p.run(&["zippy", "install", "--force"]).stdout();
    assert!(said.contains("pre-push: overwritten"), "{said}");
    checks::hooks_installed(&p);
    p.edit_and_commit("a.docx", "after --force");
    p.push();
    checks::fresh_clone(&scenario);
}

/// A pre-push hook that only runs git-lfs is replaced by zippy's, which runs
/// git-lfs after it.
#[test]
fn git_lfs_hook_is_replaced_and_chained() {
    let (scenario, p) = pushed(Pushed::default());
    p.install_hook("pre-push", "command -v git-lfs >/dev/null 2>&1 || exit 2\ngit lfs pre-push \"$@\"\n");
    p.run(&["config", "--unset", "zippy.setup"]); // set up again on the next filter run
    let said = p.run(&["zippy", "install"]).stdout();
    assert!(said.contains("replaced git-lfs"), "{said}");
    let doc = p.add_image("a.docx", 50_000);
    p.commit("new image");
    p.push();
    checks::lfs_on_origin(&scenario, &doc.images.last().unwrap().1, true);
    checks::fresh_clone(&scenario);
}

/// core.hooksPath (a team's folder): install writes nothing there and says the
/// hooks must be added by hand; env says so too.
#[test]
fn hooks_path_is_reported_and_not_written_to() {
    let (scenario, p) = pushed(Pushed::default());
    let shared = scenario.dir.join("team-hooks");
    std::fs::create_dir(&shared).unwrap();
    p.run(&["config", "core.hooksPath", shared.to_str().unwrap()]);
    let said = p.run(&["zippy", "install", "--local"]).stdout();
    assert_eq!(said.matches("core.hooksPath is set").count(), 2, "{said}");
    assert_eq!(std::fs::read_dir(&shared).unwrap().count(), 0);
    assert!(p.git(&["zippy", "env"]).contains("core.hooksPath"));
}

/// uninstall removes the filter configuration and zippy's hooks, and keeps
/// documents, pointers, the container and other hooks; install brings it all
/// back.
#[test]
fn uninstall_and_install_again() {
    let (scenario, p) = pushed(Pushed::default());
    let hooks = p.path.join(".git/hooks");
    std::fs::write(hooks.join("post-merge"), "#!/bin/sh\nexit 0\n").unwrap();
    make_executable(&hooks.join("post-merge"));
    let data = p.read("a.docx");
    let said = p.run(&["zippy", "uninstall"]).stdout();
    // other repositories cannot be found from here: the steps to clean them by hand
    for text in ["kept", "other repositories", "2. git zippy uninstall --local", ".git/hooks/pre-push"] {
        assert!(said.contains(text), "{text}: {said}");
    }
    assert!(!p.git(&["config", "--global", "--list"]).contains("filter.zippy"));
    assert!(!hooks.join("pre-push").exists() && !hooks.join("post-commit").exists());
    assert!(hooks.join("post-merge").exists());
    assert!(p.rev_parse(PARTS).is_some() && p.read("a.docx") == data);
    p.run(&["zippy", "install"]);
    p.edit_and_commit("a.docx", "after reinstall");
    checks::hooks_installed(&p);
    p.push();
    checks::fresh_clone(&scenario);
}
