//! One document, one repository: it goes in, is stored as a pointer, and comes
//! back byte-identical, in the same clone and in a new one.

use std::collections::BTreeSet;

use crate::framework::documents::{Producer, Spec, structure};
use crate::framework::git::is_pointer;
use crate::framework::scenario::PATTERNS;
use crate::framework::*;

fn checks_out_identical(kind: &str, producer: Producer) {
    let doc = document(kind).images(1, 50_000, 0).producer(producer);
    let (scenario, publisher) = pushed(Pushed::doc(&format!("doc.{kind}"), doc));
    assert_eq!(checks::worktree(&publisher), 1);
    checks::verify(&publisher, &["HEAD"]);
    checks::fresh_clone(&scenario);
}

cases! { checks_out_identical:
    docx_zipfile => ("docx", Producer::Zipfile),
    docx_zipfile_9 => ("docx", Producer::Zipfile9),
    docx_stored => ("docx", Producer::Stored),
    odt_zipfile => ("odt", Producer::Zipfile),
    odt_zipfile_9 => ("odt", Producer::Zipfile9),
    odt_stored => ("odt", Producer::Stored),
    epub_zipfile => ("epub", Producer::Zipfile),
    epub_zipfile_9 => ("epub", Producer::Zipfile9),
    epub_stored => ("epub", Producer::Stored),
}

#[test]
fn a_pointer_is_what_git_stores() {
    let (_scenario, p) = pushed(Pushed::default());
    assert!(is_pointer(&p.index_blob("a.docx")));
    assert!(is_pointer(&p.pointer_text("HEAD", "a.docx")));
    assert!(p.read("a.docx").starts_with(b"PK"));
}

/// Track, add, commit, push; a second user clones, edits and pushes; the
/// first pulls.
#[test]
fn happy_path() {
    let scenario = Scenario::new();
    let alice = scenario.clone("alice");
    alice.track();
    alice.add_documents(&[("a.docx", "with_image"), ("b.odt", "text"), ("c.epub", "small")]);
    alice.commit("add");
    alice.push();
    let bob = scenario.clone("bob");
    assert_eq!(checks::worktree(&bob), 3);
    bob.edit_and_commit("a.docx", "bob edits a");
    bob.push();
    alice.pull(None);
    checks::worktree(&alice);
    assert!(alice.read("a.docx") == bob.read("a.docx"));
    checks::verify(&alice, &["HEAD"]);
    checks::fresh_clone(&scenario);
}

/// Spaces, non-ASCII, .lock, report.docx beside report.odt, shell characters,
/// a hidden file, an upper-case extension, a long name.
#[test]
fn odd_filenames() {
    // with the clone's folder over Windows' limit for a path
    let long = format!("long/{}.docx", "n".repeat(150));
    let mut names = [
        "with space/a b.docx",
        "ünïcödé/čćžšđ.docx",
        "deep/er/still/c.odt",
        "UPPER.DOCX",
        "x.lock.docx",
        "dir.lock/y.docx",
        "report.docx",
        "report.odt",
        "-dash #hash [brackets] (parens) 'quote'.docx",
        ".hidden.docx",
        &long,
    ];
    let documents: Vec<(&str, &str)> = names.iter().map(|n| (*n, "small")).collect();
    let (scenario, p) = pushed(Pushed { patterns: &["*.docx", "*.DOCX", "*.odt"], ..named(&documents) });
    names.sort_unstable();
    assert_eq!(p.documents("HEAD"), names);
    checks::fresh_clone(&scenario);
}

fn named(documents: &[(&str, &str)]) -> Pushed {
    let documents = documents.iter().map(|(p, _)| (p.to_string(), Spec::from("small"))).collect();
    Pushed { documents, ..Pushed::default() }
}

/// Three documents that differ only in extension stay three.
#[test]
fn same_name_different_extensions() {
    let docs = [("report.docx", "with_image"), ("report.odt", "with_image"), ("report.epub", "with_image")];
    let (scenario, p) = pushed(Pushed::docs(&docs));
    let trees = checks::trees_at(&p, "HEAD");
    assert_eq!(trees.values().collect::<BTreeSet<_>>().len(), 3);
    p.edit_and_commit("report.odt", "edit only the odt");
    p.push();
    let after = checks::trees_at(&p, "HEAD");
    let changed: Vec<_> = trees.keys().filter(|k| trees[*k] != after[*k]).collect();
    assert_eq!(changed, ["report.odt"]);
    checks::fresh_clone(&scenario);
}

/// Twelve documents in three folders.
pub fn many() -> Pushed {
    let kinds = ["docx", "odt", "epub"];
    let documents =
        (0..12).map(|i| (format!("folder{}/doc{i}.{}", i % 3, kinds[i % 3]), Spec::from("with_image"))).collect();
    Pushed { documents, ..Pushed::default() }
}

/// One clone checks out twelve documents; one branch switch rewrites all.
#[test]
fn many_documents_in_one_checkout() {
    let (scenario, p) = pushed(many());
    p.create_branch("all-edited");
    let paths = p.documents("HEAD");
    for path in &paths {
        p.edit(path);
    }
    p.commit("edit all twelve");
    p.push();
    let fresh = checks::fresh_clone(&scenario);
    assert_eq!(fresh.documents("HEAD").len(), 12);
    fresh.checkout("all-edited");
    checks::worktree(&fresh);
    assert!(paths.iter().all(|d| fresh.read(d) == p.read(d)));
}

/// A plain `git clone` gives documents, a clean status, the hooks, and a
/// container that verifies, with no further command.
#[test]
fn clean_clone() {
    let (scenario, p) = pushed(Pushed::default());
    let fresh = scenario.fresh_clone();
    assert_eq!(checks::worktree(&fresh), 1);
    checks::hooks_installed(&fresh);
    checks::verify(&fresh, &["HEAD", "origin/main"]);
    assert!(fresh.read("a.docx") == p.read("a.docx"));
}

/// An .odt committed before .odt was tracked stays a plain file until it
/// changes; `git zippy track` names the command that converts it now.
#[test]
fn adding_another_extension() {
    let scenario = Scenario::new();
    let p = scenario.clone("publisher");
    p.track_as(&["*.docx"], Lfs::Images);
    p.add_documents(&[("a.docx", "text"), ("notes.odt", "with_image")]);
    p.commit("add");
    assert_eq!(p.documents("HEAD"), ["a.docx"]);
    p.push();
    let said = p.run(&["zippy", "track", "*.odt"]).stdout();
    assert!(said.contains("1 file(s) matching \"*.odt\" are already committed"), "{said}");
    assert!(said.contains("git zippy convert \"*.odt\""), "{said}");
    p.run(&["add", "--renormalize", "."]);
    assert!(!is_pointer(&p.index_blob("notes.odt")), "an unchanged plain document was converted");
    p.run(&["zippy", "convert", "*.odt"]);
    p.run(&["add", ".gitattributes"]);
    p.commit("track odt");
    assert_eq!(p.documents("HEAD"), ["a.docx", "notes.odt"]);
    p.add_document("new.odt", "small");
    p.commit("add another odt");
    p.push();
    let fresh = checks::fresh_clone(&scenario);
    assert_eq!(fresh.documents("HEAD"), ["a.docx", "new.odt", "notes.odt"]);
    assert!(fresh.read("notes.odt") == p.read("notes.odt"));
}

/// With --lfs the images are in the LFS store and not in git; without it they
/// are blobs. Both check out, and adding an image works.
fn images(lfs: Lfs, in_lfs: bool) {
    let docs = [("a.docx", "with_image"), ("b.odt", "with_image")];
    let (scenario, p) = pushed(Pushed { lfs, ..Pushed::docs(&docs) });
    for (path, _) in docs {
        for (_, image) in p.document(path).made().images {
            checks::lfs_on_origin(&scenario, &image, in_lfs);
        }
    }
    let doc = p.add_image("a.docx", 50_000);
    p.commit("another image");
    p.push();
    checks::lfs_on_origin(&scenario, &doc.images.last().unwrap().1, in_lfs);
    checks::fresh_clone(&scenario);
}

cases! { images:
    in_lfs => (Lfs::Images, true),
    in_git => (Lfs::No, false),
}

#[test]
fn identical_documents_share_parts() {
    let doc = document("docx").text(20, 7);
    let documents = vec![("a.docx".into(), doc.clone().into()), ("copy/a.docx".into(), doc.into())];
    let (scenario, p) = pushed(Pushed { documents, ..Pushed::default() });
    let trees = checks::trees_at(&p, "HEAD");
    assert_eq!(trees["a.docx"], trees["copy/a.docx"]);
    checks::fresh_clone(&scenario);
}

/// The same image in two different documents is stored once, whatever the
/// kind of document or the name of the part.
fn shared_image_is_stored_once(lfs: Lfs) {
    let documents = vec![
        ("a.docx".into(), document("docx").text(20, 1).add_image(42, 50_000).into()),
        ("b.odt".into(), document("odt").text(20, 2).add_image(42, 50_000).into()),
    ];
    let (scenario, p) = pushed(Pushed { documents, lfs, ..Pushed::default() });
    let trees = checks::trees_at(&p, "HEAD");
    assert_ne!(trees["a.docx"], trees["b.odt"]);
    let a = p.git(&["rev-parse", &format!("{}:word/media/image1.png", trees["a.docx"])]);
    let b = p.git(&["rev-parse", &format!("{}:Pictures/image1.png", trees["b.odt"])]);
    assert_eq!(a, b);
    checks::fresh_clone(&scenario);
}

cases! { shared_image_is_stored_once: in_lfs => (Lfs::Images), in_git => (Lfs::No) }

/// Stored whole, and checks out as it was.
fn no_zip_at_all(name: &str, data: Vec<u8>) {
    let (scenario, p) = pushed(Pushed::doc(name, data));
    assert_eq!(p.pointer("HEAD", name)["PROFILE"], "original");
    let fresh = checks::fresh_clone(&scenario);
    assert!(fresh.read(name) == p.read(name));
}

cases! { no_zip_at_all:
    other_bytes => ("broken.docx", not_a_zip(0, 3000)),
    empty => ("empty.docx", Vec::new()),
}

/// Every zip checks out byte-identical, stored the way the pointer format
/// says (see `documents::structure`), and whole only when it is no readable
/// zip.
fn zip_structure(name: &str) {
    let (data, expect) = structure(name);
    let expect: Vec<&str> = expect.split(' ').collect();
    let (scenario, p) = pushed(Pushed::doc("odd.docx", data));
    let text = String::from_utf8(p.pointer_text("HEAD", "odd.docx")).unwrap();
    let profile = &p.pointer("HEAD", "odd.docx")["PROFILE"];
    assert_eq!(profile == "original", expect.contains(&"original"), "PROFILE {profile}, expected {expect:?}");
    assert!(!text.contains(" raw=1"), "{text}");
    for (what, mark) in [
        ("residual", " residual=1"),
        ("part", " part="),
        ("codec", " codec="),
        ("opaque", " opaque=1"),
        ("layout", "layout=1"),
    ] {
        assert_eq!(text.contains(mark), expect.contains(&what), "{what}: {text}");
    }
    if expect.contains(&"deduced") {
        assert!(text.contains(" deflate=") && !text.contains(" preflate="), "{text}");
    }
    checks::fresh_clone(&scenario);
}

macro_rules! structure_tests {
    ($($name:ident)*) => {
        cases! { zip_structure: $($name => (stringify!($name))),* }

        #[test]
        fn every_structure_is_tested() {
            assert_eq!([$(stringify!($name)),*], documents::STRUCTURES);
        }
    };
}

structure_tests! {
    archive_comment data_descriptors directory_entries non_ascii_part_names level_9 unmodellable_part
    empty_deflate_data unknown_zlib_settings unknown_huffman_only unknown_partial_sync_tail
    unknown_full_flushes unknown_sync_flushes zip64 zip64_data_descriptors lzma bzip2 encrypted_entry
    unknown_method truncated_deflate duplicate_names unsafe_names part_and_folder trailing_bytes
    stub_prepended bytes_before bytes_between header_times_differ header_flags_differ wrong_crc not_a_zip
}

/// Cleaning an unchanged document again gives the same pointer, so git sees
/// no change.
#[test]
fn status_is_clean_after_a_touch() {
    let (_scenario, p) = pushed(Pushed::default());
    p.touch_documents();
    checks::status_clean(&p);
}

#[test]
fn every_version_checks_out() {
    let (scenario, p) = pushed(Pushed::docs(&[("a.docx", "text"), ("b.odt", "with_image")]));
    for _ in 0..3 {
        p.edit_and_commit("a.docx", "edit a");
    }
    p.add_paragraph("b.odt");
    p.commit("grow b");
    p.add_image("b.odt", 50_000);
    p.commit("image in b");
    p.push();
    let fresh = checks::fresh_clone(&scenario);
    assert_eq!(checks::all_versions(&fresh, &["origin/main"]), 2 + 3 + 2);
}

#[test]
fn checkout_of_an_old_revision() {
    let (_scenario, p) = pushed(Pushed::default());
    let first = p.head();
    p.edit_and_commit("a.docx", "edit");
    p.checkout(&first);
    checks::worktree(&p);
    p.checkout("main");
    checks::worktree(&p);
}

/// Word's and `LibreOffice`'s lock files go into .gitignore once, so that
/// `git add -A` beside an open document does not commit them.
#[test]
fn track_ignores_office_lock_files() {
    let scenario = Scenario::new();
    let p = scenario.clone("publisher");
    p.track_as(&["*.docx"], Lfs::Images);
    p.track_as(&["*.odt"], Lfs::Images);
    let ignore = p.read_text(".gitignore");
    for pattern in ["~$*", ".~lock.*#"] {
        assert_eq!(ignore.lines().filter(|l| *l == pattern).count(), 1, "{ignore}");
    }
    p.write("~$a.docx", b"\x05owner lock file");
    p.write(".~lock.a.docx#", b"lock");
    p.run(&["add", "-A"]);
    assert_eq!(p.git(&["ls-files"]).lines().collect::<Vec<_>>(), [".gitattributes", ".gitignore"]);
}

/// Real documents (`ZIPPY_CORPUS=folder)`: stored, pushed, checked out anew.
#[test]
fn corpus_documents() {
    let documents = crate::golden::corpus();
    crate::golden::for_each(&documents, |path| {
        let scenario = Scenario::new();
        let p = scenario.clone("publisher");
        p.track_as(PATTERNS, Lfs::Images);
        let name = format!("doc.{}", path.extension().unwrap().to_str().unwrap().to_lowercase());
        p.add_document(&name, std::fs::read(path).unwrap());
        p.commit("add");
        p.push();
        checks::worktree(&p);
        let fresh = checks::fresh_clone(&scenario);
        // a choice of profile that depends on the run shows up as a change
        fresh.touch_documents();
        checks::status_clean(&fresh);
        fresh.run(&["add", "--renormalize", "."]);
        checks::status_clean(&fresh);
    });
}
