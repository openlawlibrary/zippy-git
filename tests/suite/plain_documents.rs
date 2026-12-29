//! Documents git holds as themselves: committed where zippy was not installed,
//! or before the repository used zippy. While such a document is unchanged it
//! checks out as it is and shows as unmodified, so old history needs no
//! rewrite; the first change stores the new version unpacked. `git zippy
//! convert` does that on request, and `git zippy verify` lists them as a note.

use crate::framework::documents::Document;
use crate::framework::git::is_pointer;
use crate::framework::*;

fn doc(seed: u64) -> Document {
    document("docx").text(20, seed)
}

/// Commit documents on a computer without zippy. Returns their bytes.
fn commit_plain(p: &Client, documents: &[(&str, Vec<u8>)]) -> Vec<Vec<u8>> {
    let config = p.scenario.config_without_zippy();
    let run = |args: &[&str]| p.cmd(args).env("GIT_CONFIG_GLOBAL", &config).run().check();
    for (name, data) in documents {
        p.write(name, p.scenario.register(data.clone()));
        run(&["add", "--", name]);
    }
    run(&["commit", "-qm", "added without zippy"]);
    documents.iter().map(|(_, d)| d.clone()).collect()
}

fn stored_as_pointer(p: &Repo, rev: &str, path: &str) -> bool {
    is_pointer(&p.pointer_text(rev, path))
}

/// Not in the clone that made it, not after a touch or `add -A`, not in a new
/// clone.
#[test]
fn plain_document_shows_unmodified_everywhere() {
    let (scenario, p) = pushed(Pushed::default());
    let data = &commit_plain(&p, &[("contract.docx", doc(3).bytes())])[0];
    p.run(&["push", "-q", "--no-verify", "origin", "main"]);
    checks::status_clean(&p);
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
    tasks::set_time(&p.path.join("contract.docx"), later);
    checks::status_clean(&p);
    p.run(&["add", "-A"]);
    p.run(&["add", "--renormalize", "."]);
    checks::status_clean(&p);
    assert!(!stored_as_pointer(&p, "", "contract.docx"));
    let clone = scenario.fresh_clone();
    checks::status_clean(&clone);
    assert!(clone.read("contract.docx") == *data);
    checks::verify(&clone, &["HEAD"]);
}

/// The first edit is stored as a pointer and published by the push; the old
/// version stays the blob it was, and both check out.
#[test]
fn plain_document_is_unpacked_when_it_changes() {
    let (scenario, p) = pushed(Pushed::default());
    let old = &commit_plain(&p, &[("contract.docx", doc(4).bytes())])[0];
    let first = p.head();
    let new = scenario.register(doc(4).edit_text(17));
    p.write("contract.docx", &new);
    assert_eq!(p.git(&["status", "--porcelain"]), "M contract.docx");
    p.run(&["add", "contract.docx"]);
    p.commit("edited with zippy");
    assert!(stored_as_pointer(&p, "HEAD", "contract.docx") && !stored_as_pointer(&p, &first, "contract.docx"));
    p.push();
    checks::verify(&p, &["HEAD"]);
    let clone = scenario.fresh_clone();
    assert!(clone.read("contract.docx") == new);
    clone.checkout(&first);
    assert!(clone.read("contract.docx") == *old);
    checks::status_clean(&clone);
}

/// Stages plain documents as pointers and names each; documents that are
/// pointers already and other files stay, and it says when there is nothing to
/// do.
#[test]
fn convert_stores_plain_documents_unpacked() {
    let (scenario, p) = pushed(Pushed::default());
    // a name that is also a pattern; Windows has no "*" in file names
    let star = if cfg!(windows) { "sub dir/two[1].docx" } else { "sub dir/two*.docx" };
    let data = commit_plain(
        &p,
        &[("one.docx", doc(5).bytes()), (star, doc(6).bytes()), ("notes.txt", b"line one\r\nline two\r\n".to_vec())],
    );
    let others = || ["a.docx", "notes.txt"].map(|n| p.git(&["rev-parse", &format!(":{n}")]));
    let before = others();
    // from a folder, without a path: the whole repository
    let said = scenario.at(p.path.join("sub dir")).run(&["zippy", "convert"]).stdout();
    for text in ["converted  one.docx", &format!("converted  {star}"), "2 document(s) staged"] {
        assert!(said.contains(text), "{text}: {said}");
    }
    assert!(stored_as_pointer(&p, "", "one.docx") && stored_as_pointer(&p, "", star));
    assert_eq!(others(), before);
    p.commit("converted");
    p.push();
    checks::verify(&p, &["HEAD"]);
    assert!(p.run(&["zippy", "convert"]).stdout().contains("nothing to convert"));
    let clone = scenario.fresh_clone();
    assert!(clone.read("one.docx") == data[0] && clone.read(star) == data[1]);
}

#[test]
fn convert_one_path_only() {
    let (_scenario, p) = pushed(Pushed::default());
    commit_plain(&p, &[("one.docx", doc(5).bytes()), ("two.docx", doc(6).bytes())]);
    let said = p.run(&["zippy", "convert", "two.docx"]).stdout();
    assert!(said.contains("converted  two.docx") && !said.contains("one.docx"), "{said}");
    assert!(stored_as_pointer(&p, "", "two.docx") && !stored_as_pointer(&p, "", "one.docx"));
}

#[test]
fn convert_refuses_options_and_needs_a_repository() {
    let (scenario, p) = pushed(Pushed::default());
    assert_eq!(p.try_run(&["zippy", "convert", "--all"]).code, 2);
    let out = scenario.at(&*scenario.dir.path).try_run(&["zippy", "convert"]);
    assert!(out.code == 1 && out.stderr().contains("not inside a git repository"), "{out}");
}

/// `ZIPPY_FULL_CLEAN=1` cleans everything again, plain documents too.
#[test]
fn full_clean_converts_too() {
    let (_scenario, p) = pushed(Pushed::default());
    commit_plain(&p, &[("one.docx", doc(5).bytes())]);
    p.cmd(&["add", "--renormalize", "."]).env("ZIPPY_FULL_CLEAN", "1").run().check();
    assert!(stored_as_pointer(&p, "", "one.docx"));
}

/// The same for a file that is no zip at all.
#[test]
fn plain_file_with_a_document_name() {
    let (scenario, p) = pushed(Pushed::default());
    let data = commit_plain(&p, &[("scan.docx", not_a_zip(0, 3000))]).remove(0);
    checks::status_clean(&p);
    assert!(p.read("scan.docx") == data);
    let changed = scenario.register([&data[..], b"more"].concat());
    p.write("scan.docx", &changed);
    p.run(&["add", "scan.docx"]);
    p.commit("changed");
    assert!(stored_as_pointer(&p, "HEAD", "scan.docx"));
    p.remove("scan.docx");
    p.run(&["checkout", "--", "scan.docx"]);
    assert!(p.read("scan.docx") == changed);
}

/// A repository with documents in its history starts to use zippy: no document
/// changes, and new ones are unpacked from then on.
#[test]
fn repository_that_adopts_zippy_later() {
    let scenario = Scenario::new();
    let p = scenario.clone("publisher");
    let names = ["d0.docx", "d1.docx", "d2.docx"];
    let old = commit_plain(&p, &[0, 1, 2].map(|n| (names[n], doc(20 + n as u64).bytes())));
    p.track();
    checks::status_clean(&p);
    assert!(names.iter().all(|n| !stored_as_pointer(&p, "HEAD", n)));
    let new = p.add_document("new.docx", doc(30));
    p.commit("a new document");
    assert!(stored_as_pointer(&p, "HEAD", "new.docx"));
    p.push();
    let clone = scenario.fresh_clone();
    checks::status_clean(&clone);
    assert!(clone.read("new.docx") == new && clone.read("d0.docx") == old[0]);
    let said = clone.run(&["zippy", "verify"]).stdout();
    assert!(said.contains("1 pointer(s) at HEAD: 1 ok, 0 problem(s); 3 document(s) stored whole"), "{said}");
}
