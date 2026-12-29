//! What a user can set: the search cache, the logs, the checks and searches
//! that can be turned off, and where Git LFS keeps its objects. None of it
//! changes a document, and the cache does not change a pointer either.

use crate::framework::documents::{base_entries, structure};
use crate::framework::zip::{BZIP2, DEFLATE, DEFLATED, Deflate, Entry, bzip2, raw_zip};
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

/// The clean filter by hand: the pointer, and what the log says about it.
#[track_caller]
fn clean(p: &Client, data: &[u8], env: &[(&str, &str)]) -> (String, String) {
    let _ = std::fs::remove_file(p.path.join("zippy_clean.log"));
    let out = p.zippy(&["clean", "x.docx"]).env("ZIPPY_LOG", "debug").envs(env).input(data).run().check();
    checks::no_crash(&out);
    (out.stdout(), p.read_text("zippy_clean.log"))
}

const HIT: &str = "deduce cache hit";
const CACHE: &[(&str, &str)] = &[("ZIPPY_CACHE", "1")];

/// `ZIPPY_CACHE=1`: a part seen before is not searched again, and the pointer is
/// the same as without the cache. Entries that were damaged, or say something
/// else than the truth, are not used.
#[test]
fn search_cache() {
    let (_scenario, p) = empty();
    let folder = p.path.join(".git/zippy/deduce");
    for data in [searched(), unexplained()] {
        let (pointer, log) = clean(&p, &data, &[]);
        assert!(!log.contains(HIT) && !folder.exists(), "off unless asked for");
        for expected in [false, true] {
            let (again, log) = clean(&p, &data, CACHE);
            assert_eq!(log.contains(HIT), expected, "{log}");
            assert!(again == pointer);
        }
        let entries = || {
            let folders = std::fs::read_dir(&folder).unwrap();
            folders.flat_map(|d| std::fs::read_dir(d.unwrap().path()).unwrap()).map(|f| f.unwrap().path())
        };
        assert!(entries().count() > 0);
        for text in ["nonsense", "what 5\n", "model x\n", "model zlib-1-9-9-0 5000000S\n", "model zlib-0-8-15-0 -\n"] {
            entries().for_each(|f| std::fs::write(f, text).unwrap());
            let (again, log) = clean(&p, &data, CACHE);
            assert!(again == pointer && !log.contains(HIT), "{text}: {log}");
        }
        env::remove_all(&folder);
    }
    // it cannot be written: the search is done each time
    std::fs::write(&folder, "in the way").unwrap();
    for _ in 0..2 {
        let (_, log) = clean(&p, &searched(), CACHE);
        assert!(log.contains("deduce cache: cannot write") && !log.contains(HIT), "{log}");
    }
}

/// The result for a part with thousands of flushes is long: not kept.
#[test]
fn search_cache_keeps_short_results_only() {
    let (_scenario, p) = empty();
    let part: Vec<u8> = (0..70_000u32).flat_map(|i| (i % 251).to_string().into_bytes()).collect();
    let how = Deflate { level: 4, memlevel: 6, wbits: -14, flush_every: 7, ..DEFLATE };
    let data = raw_zip(&[Entry::new("a.xml", 0, DEFLATED, how.run(&part), &part)]);
    let (pointer, _) = clean(&p, &data, CACHE);
    let (again, log) = clean(&p, &data, CACHE);
    assert!(again == pointer && !log.contains(HIT), "{log}");
}

/// With a search or a check turned off, documents still come back exactly.
fn documents_come_back_with(name: &str, value: &str, pointer_has: &str) {
    let (_scenario, p) = empty();
    p.set_env("ZIPPY_LOG", "info");
    p.set_env(name, value);
    let documents = [searched(), unexplained(), structure("bzip2").0, structure("not_a_zip").0];
    let mut pointers = String::new();
    for (i, data) in documents.into_iter().enumerate() {
        pointers += &add_and_check_out(&p, &format!("d{i}.docx"), data);
    }
    assert!(pointers.contains(pointer_has), "{pointers}");
}

cases! { documents_come_back_with:
    no_search => ("ZIPPY_DEDUCE", "0", " preflate="),
    no_check_of_the_pointer => ("ZIPPY_VERIFY_CLEAN", "0", " deflate="),
    little_search => ("ZIPPY_MAX_SEARCH_MB", "0", " deflate="),
    detailed_log => ("ZIPPY_LOG", "debug", " deflate="),
    log_of_steps => ("ZIPPY_LOG", "info", " deflate="),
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

/// One document has 32 MiB of bzip2 parts searched; the next part gets the
/// first guess and a patch.
#[test]
fn bzip2_parts_past_the_search_budget() {
    let (_scenario, p) = empty();
    let large = vec![b'x'; 33 << 20];
    let parts = [Entry::new("a.bin", 0, BZIP2, bzip2(&large), &large)];
    let pointer = add_and_check_out(&p, "d.docx", raw_zip(&parts));
    assert!(pointer.contains(" codec=bzip2-") && pointer.contains(" residual=1"), "{pointer}");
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
