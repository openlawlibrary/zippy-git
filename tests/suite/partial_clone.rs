//! Partial clones. A CI job that only validates history needs the commits, not
//! the documents: `--filter=tree:0 --no-checkout` downloads commits only, and
//! without a checkout smudge never runs.

use std::collections::BTreeMap;

use crate::framework::git::words;
use crate::framework::*;
use crate::local_ref::PARTS;

const TRACKING: &str = "refs/zippy-remotes/origin/parts";

/// Object ids by type.
fn objects(repo: &Repo) -> BTreeMap<String, Vec<String>> {
    let all = repo.git(&["cat-file", "--batch-all-objects", "--batch-check=%(objecttype) %(objectname)"]);
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (kind, oid) in all.lines().filter_map(|l| l.split_once(' ')) {
        out.entry(kind.into()).or_default().push(oid.into());
    }
    out
}

/// What a validator does with commits alone: each one's content hashes to its
/// id, and its parents are in the chain. Reads no tree.
fn commit_chain(repo: &Repo, tip: &str) -> usize {
    let list = repo.git(&["rev-list", "--parents", tip]);
    for line in list.lines() {
        let ids = words(line);
        let body = repo.run(&["cat-file", "commit", &ids[0]]).out;
        assert_eq!(git2::Oid::hash_object(git2::ObjectType::Commit, &body).unwrap().to_string(), ids[0]);
        let body = String::from_utf8_lossy(&body).into_owned();
        let header = body.split("\n\n").next().unwrap();
        let parents: Vec<&str> = header.lines().filter_map(|l| l.strip_prefix("parent ")).collect();
        assert_eq!(parents, ids[1..]);
    }
    list.lines().count()
}

#[test]
fn clone_with_commits_only() {
    let (scenario, _p) = pushed(Pushed { versions: 3, ..Pushed::default() });
    let origin = &scenario.origin;
    origin.run(&["config", "uploadpack.allowFilter", "true"]);
    let ci = scenario.clone_with("ci", &["--filter=tree:0", "--no-checkout"], &[]);
    ci.run(&["fetch", "--filter=tree:0", "origin", &format!("+{PARTS}:{TRACKING}")]);
    assert_eq!(ci.rev_parse(TRACKING), origin.rev_parse(PARTS));

    // commits only, except main's root tree: clone fetches that one even with --no-checkout
    let before = objects(&ci);
    assert!(!before.contains_key("blob"), "{before:?}");
    let root = ci.git(&["rev-parse", "origin/main^{tree}"]);
    assert!(before.get("tree").is_none_or(|t| *t == [root]), "{before:?}");
    assert_eq!(commit_chain(&ci, "origin/main"), origin.commits(&["main"]).len());
    assert_eq!(commit_chain(&ci, TRACKING), origin.commits(&[PARTS]).len());
    assert_eq!(objects(&ci), before, "validating fetched objects");
    assert_eq!(ci.rev_parse("origin/main"), origin.rev_parse("main"));
    assert!(!ci.exists("a.docx"));
}

/// A `--filter=blob:none` clone cannot rebuild documents. It finishes, the
/// document holds its pointer text, and the report says that it is a partial
/// clone and what to do.
#[test]
fn clone_without_blobs_is_explained() {
    let (scenario, _p) = pushed(Pushed::default());
    scenario.origin.run(&["config", "uploadpack.allowFilter", "true"]);
    let args = ["clone", "-q", "--filter=blob:none", &scenario.url, "partial"];
    let said = scenario.at(scenario.client_dir()).run(&args).stderr();
    checks::holds_pointer_text(&scenario.at(scenario.client_dir().join("partial")), "a.docx");
    assert!(said.contains("partial clone") && said.contains("without --filter"), "{said}");
}

/// Earlier versions of git mark the repository instead of the remote.
#[test]
fn partial_clone_of_an_earlier_git_is_explained() {
    let (_scenario, p) = pushed(Pushed::docs(&[("a.docx", "small")]));
    p.run(&["config", "extensions.partialClone", "origin"]);
    let text = tasks::rewrite_pointer(&p.pointer_text("HEAD", "a.docx"), &[("TREE", Some(&"1".repeat(40)))]);
    crate::robustness::smudge_refuses(&p, &text, "partial clone");
}
