//! What a user can set: the logs, the number of threads, and where Git LFS
//! keeps its objects. None of it changes a document or its pointer.

use crate::framework::documents::{base_entries, structure};
use crate::framework::zip::{DEFLATE, DEFLATED, Deflate, Entry, raw_zip};
use crate::framework::*;
use crate::robustness::add_and_check_out;

fn empty() -> (Scenario, Client) {
    let scenario = Scenario::new();
    let p = scenario.clone("client");
    p.track();
    (scenario, p)
}

/// The parts' compressor settings are in no profile: clean has to search.
fn searched() -> Vec<u8> {
    raw_zip(&base_entries(Deflate { level: 2, memlevel: 3, wbits: -12, ..DEFLATE }))
}

/// Parts nothing reproduces: the closest settings and a patch.
fn unexplained() -> Vec<u8> {
    structure("unmodellable_part").0
}

/// Documents come back exactly, stored the way that is expected.
fn documents_come_back_with(name: &str, value: &str, pointer_has: &str) {
    let (_scenario, p) = empty();
    p.set_env("ZIPPY_LOG", "info");
    p.set_env(name, value);
    let documents = [searched(), unexplained(), structure("not_a_zip").0];
    let mut pointers = String::new();
    for (i, data) in documents.into_iter().enumerate() {
        pointers += &add_and_check_out(&p, &format!("d{i}.docx"), data);
    }
    assert!(pointers.contains(pointer_has), "{pointers}");
}

cases! { documents_come_back_with:
    #[cfg_attr(not(feature = "fault-injection"), ignore = "needs --features fault-injection")]
    no_search => ("ZIPPY_MAX_SEARCH_MB", "0", " preflate="),
    one_thread => ("ZIPPY_JOBS", "1", " deflate="),
    detailed_log => ("ZIPPY_LOG", "debug", " deflate="),
    log_of_steps => ("ZIPPY_LOG", "info", " deflate="),
}

/// Limits, checks and searches are no settings: they would give one document
/// another pointer on another computer. The test build does read the limits,
/// so those are tried only when this suite runs without that feature.
#[test]
fn what_decides_a_pointer_cannot_be_set() {
    let (_scenario, p) = empty();
    let clean = |env: &[(&str, &str)]| p.zippy(&["clean", "x.docx"]).envs(env).input(searched()).run().check().out;
    let usual = clean(&[]);
    assert!(clean(&[("ZIPPY_DEDUCE", "0"), ("ZIPPY_VERIFY_CLEAN", "0"), ("ZIPPY_JOBS", "3")]) == usual);
    if !cfg!(feature = "fault-injection") {
        assert!(clean(&[("ZIPPY_MAX_SEARCH_MB", "0"), ("ZIPPY_MAX_UNPACKED_MB", "0")]) == usual);
    }
}

/// The list of documents already found to come back is a cache: damaged, it is
/// written anew.
#[test]
fn damaged_list_of_verified_documents() {
    let (_scenario, p) = pushed(Pushed::docs(&[("a.docx", "small")]));
    let list = p.path.join(".git/zippy/verified");
    let checked_out = || {
        p.remove("a.docx");
        p.run(&["checkout", "--", "a.docx"]);
    };
    std::fs::write(&list, "damaged").unwrap();
    checked_out();
    let ids = std::fs::read(&list).unwrap();
    assert_eq!(ids.len(), 20);
    checked_out();
    assert!(std::fs::read(&list).unwrap() == ids);
}

/// Parts that hold the text of an LFS pointer (a document about git-lfs) go to
/// LFS themselves, so that a checkout does not take them for one; `zippy-lfs`
/// without a value means the usual images. The same image twice is stored and
/// fetched once.
#[test]
fn what_goes_to_lfs() {
    let scenario = Scenario::new();
    let p = scenario.clone("client");
    p.write(".gitattributes", "*.docx filter=zippy merge=binary -text zippy-lfs\n");
    let image = document("docx").images(1, 3000, 3).images[0].1.to_vec();
    let text = format!("version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize 12\n", "ab".repeat(32));
    let parts = [("a.png", &image[..]), ("b.png", &image), ("notes.txt", text.as_bytes()), ("c.xml", b"<w/>")];
    let entries = parts.map(|(name, data)| Entry::new(name, 0, DEFLATED, DEFLATE.run(data), data));
    p.write("a.docx", scenario.register(raw_zip(&entries)));
    p.run(&["add", "."]);
    p.commit("one");
    let tree = p.pointer("HEAD", "a.docx")["TREE"].clone();
    for (name, data) in parts {
        let stored = p.run(&["cat-file", "blob", &format!("{tree}:{name}")]).out;
        assert_eq!(stored != data, name != "c.xml", "{name}");
    }
    p.push();
    checks::fresh_clone(&scenario);
}

/// lfs.storage names another folder, from the repository's git folder or
/// absolute. zippy uses the one git-lfs uses, which takes `~` as a name.
fn lfs_storage(setting: impl Fn(&Scenario) -> String, folder: &str) {
    let scenario = Scenario::new();
    let p = scenario.clone("client");
    p.run(&["config", "lfs.storage", &setting(&scenario)]);
    p.track_as(&["*.docx"], Lfs::Images);
    p.add_document("a.docx", "with_image");
    p.commit("one");
    assert!(scenario.dir.join(folder).join("objects").is_dir());
    assert!(!p.path.join(".git/lfs/objects").exists());
    p.push();
    checks::fresh_clone(&scenario);
}

cases! { lfs_storage:
    in_the_git_folder => (|_| "store".into(), "client/client/.git/store"),
    with_a_tilde => (|_| "~/store".into(), "client/client/.git/~/store"),
    somewhere_else => (|s| s.dir.join("store").to_str().unwrap().replace('\\', "/"), "store"),
}
