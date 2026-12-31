//! Golden pointers: what an earlier, trusted build wrote, kept as files.
//!
//!     tests/golden/<pointer version>/<case>/
//!         document.<ext>   the document, exactly as it was added
//!         pointer          the pointer clean wrote for it
//!         parts.bundle     the parts tree the pointer names (a git bundle)
//!         lfs/             the LFS objects of its parts, if any
//!         track            the LFS option `git zippy track` was given, if any
//!
//! Every build rebuilds every golden document, whatever pointer version it was
//! stored with, and writes the same pointer as before for the same document: a
//! change in the choice of profile, in an attribute or in the LFS split shows
//! here, where the round trips see nothing.
//!
//! `ZIPPY_UPDATE_GOLDEN=1` writes the set for the version this build writes, from
//! the documents of the newest set; older sets are never changed. For a new
//! case, add a folder with its document (and `track`) and its name below, then
//! update. Real documents (`ZIPPY_CORPUS`) keep their golden pointers next to
//! them, in <corpus>/.golden/<version>/: a pointer shows names, sizes and
//! hashes of parts.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use crate::framework::documents::{KINDS, STRUCTURES, Spec, structure};
use crate::framework::env::ENV;
use crate::framework::git::fields;
use crate::framework::scenario::PATTERNS;
use crate::framework::zip::{DEFLATE, Deflate, Entry, raw_zip};
use crate::framework::*;

const REF: &str = "refs/golden/parts";

fn sets() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

fn updating() -> bool {
    std::env::var("ZIPPY_UPDATE_GOLDEN").is_ok_and(|v| v == "1")
}

/// The pointer version this build writes.
static VERSION: LazyLock<String> = LazyLock::new(|| {
    let dir = TestDir::new();
    let repo = tracking(&dir.join("r"), "");
    fields(&clean(&repo, "v.docx", &document("docx").bytes()))["VERSION"].clone()
});

/// A repository that tracks documents with this LFS option.
fn tracking(path: &Path, lfs: &str) -> Repo {
    let repo = Repo::init(path);
    repo.cmd(&["zippy", "track"])
        .args(PATTERNS)
        .args(&git::words(lfs).iter().map(String::as_str).collect::<Vec<_>>())
        .run()
        .check();
    repo
}

fn clean(repo: &Repo, name: &str, data: &[u8]) -> Vec<u8> {
    repo.write(name, data);
    repo.run(&["add", "--", name]);
    repo.index_blob(name)
}

/// The path and bytes of a case's document.
fn document_in(fixture: &Path) -> (String, Vec<u8>) {
    let files = std::fs::read_dir(fixture).unwrap_or_else(|e| panic!("{}: {e}", fixture.display()));
    let name = files
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .find(|n| n.starts_with("document."))
        .unwrap_or_else(|| panic!("no document in {}", fixture.display()));
    let data = std::fs::read(fixture.join(&name)).unwrap();
    (name, data)
}

fn lfs_option(fixture: &Path) -> String {
    std::fs::read_to_string(fixture.join("track")).unwrap_or_default().trim().to_string()
}

fn fetch_parts(repo: &Repo, fixture: &Path) {
    let bundle = fixture.join("parts.bundle");
    repo.run(&["fetch", "-q", bundle.to_str().unwrap(), &format!("{REF}:{REF}")]);
    copy_all(&fixture.join("lfs"), &repo.path.join(".git/lfs/objects"));
}

fn copy_all(from: &Path, to: &Path) {
    for e in std::fs::read_dir(from).into_iter().flatten().flatten() {
        let target = to.join(e.file_name());
        if e.path().is_dir() {
            copy_all(&e.path(), &target);
        } else {
            std::fs::create_dir_all(to).unwrap();
            std::fs::copy(e.path(), target).unwrap();
        }
    }
}

fn versions() -> Vec<String> {
    let mut all: Vec<String> =
        std::fs::read_dir(sets()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    all.sort_by_key(|v| v.split('.').map(|n| n.parse::<u32>().unwrap()).collect::<Vec<_>>());
    all
}

/// A pointer of any version, with the parts stored at the time, gives the
/// document back.
fn rebuilds(case: &str) {
    for version in versions() {
        let fixture = sets().join(&version).join(case);
        if !fixture.join("pointer").is_file() {
            continue;
        }
        let dir = TestDir::new();
        let repo = tracking(&dir.join("r"), &lfs_option(&fixture));
        fetch_parts(&repo, &fixture);
        let pointer = std::fs::read(fixture.join("pointer")).unwrap();
        assert_eq!(repo.git(&["rev-parse", &format!("{REF}^{{tree}}")]), fields(&pointer)["TREE"]);
        let (name, data) = document_in(&fixture);
        let out = repo.cmd(&["zippy", "smudge", &name]).input(&pointer).run().check();
        assert!(out.out == data, "pointer {version} does not give the document back:\n{}", out.stderr());
    }
}

/// The same document gets the pointer it got when the golden set was made.
fn same_pointer(case: &str) {
    let newest = sets().join(versions().last().unwrap()).join(case);
    let (name, data) = document_in(&newest);
    let lfs = lfs_option(&newest);
    let fixture = sets().join(&*VERSION).join(case);
    let dir = TestDir::new();
    let repo = tracking(&dir.join("r"), &lfs);
    let pointer = clean(&repo, &name, &data);
    if updating() {
        return write_fixture(&fixture, &repo, &name, &data, &pointer, &lfs);
    }
    let golden = std::fs::read(fixture.join("pointer")).unwrap_or_else(|_| {
        panic!("no golden pointer for {case} at version {}; check it, then run with ZIPPY_UPDATE_GOLDEN=1", *VERSION)
    });
    same(&golden, &pointer);
}

#[track_caller]
fn same(golden: &[u8], now: &[u8]) {
    let text = |b| String::from_utf8_lossy(b).into_owned();
    assert!(golden == now, "clean writes another pointer.\n--- golden\n{}\n--- now\n{}", text(golden), text(now));
}

fn write_fixture(fixture: &Path, repo: &Repo, name: &str, data: &[u8], pointer: &[u8], lfs: &str) {
    let _ = std::fs::remove_dir_all(fixture);
    std::fs::create_dir_all(fixture).unwrap();
    std::fs::write(fixture.join(name), data).unwrap();
    std::fs::write(fixture.join("pointer"), pointer).unwrap();
    std::fs::write(fixture.join("track"), format!("{lfs}\n")).unwrap();
    let when = "2000-01-01T00:00:00Z";
    let commit = repo
        .cmd(&["commit-tree", &fields(pointer)["TREE"], "-m", "golden parts"])
        .envs(&[("GIT_AUTHOR_DATE", when), ("GIT_COMMITTER_DATE", when)])
        .run()
        .check();
    repo.run(&["update-ref", REF, commit.stdout().trim()]);
    repo.run(&["bundle", "create", "-q", fixture.join("parts.bundle").to_str().unwrap(), REF]);
    copy_all(&repo.path.join(".git/lfs/objects"), &fixture.join("lfs"));
}

macro_rules! golden_tests {
    ($($name:ident)*) => {
        cases! { rebuilds: $($name => (stringify!($name))),* }
        cases! { same_pointer: $($name => (stringify!($name))),* }

        const CASES: &[&str] = &[$(stringify!($name)),*];
    };
}

golden_tests! {
    chromium_zlib_1 chromium_zlib_6 docx_image_in_git docx_image_in_lfs docx_small docx_stored docx_zipfile_9
    epub_small infozip_1 infozip_9 mixed_producers odt_small original_in_lfs sharepoint_like word_like
    word_web_like zip_archive_comment zip_bare_data_descriptors zip_bytes_before zip_bytes_between zip_bzip2 zip_data_descriptors
    zip_directory_entries zip_duplicate_names zip_empty_deflate_data zip_encrypted_entry zip_header_flags_differ
    zip_header_times_differ zip_level_9 zip_lzma zip_non_ascii_part_names zip_not_a_zip zip_part_and_folder
    zip_stub_prepended zip_trailing_bytes zip_truncated_deflate zip_unknown_full_flushes
    zip_unknown_huffman_only zip_unknown_method zip_unknown_partial_sync_tail zip_unknown_sync_flushes
    zip_unknown_zlib_settings zip_unmodellable_part zip_unsafe_names zip_wrong_crc zip_zip64
    zip_zip64_data_descriptors
}

#[test]
fn every_golden_document_is_tested() {
    for version in versions() {
        let mut have: Vec<String> = std::fs::read_dir(sets().join(&version))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        have.sort();
        let unknown: Vec<_> = have.iter().filter(|h| !CASES.contains(&h.as_str())).collect();
        assert!(unknown.is_empty(), "{version}: folders without a test: {unknown:?}");
        if version == *VERSION {
            assert_eq!(have, CASES, "{version}: golden folders and tests");
        }
    }
    assert!(versions().contains(&VERSION), "no golden set for {}: run with ZIPPY_UPDATE_GOLDEN=1", *VERSION);
}

/// The generator still makes the documents the golden set was made from.
#[test]
fn generated_documents_are_the_golden_ones() {
    let set = sets().join("1.0");
    for name in STRUCTURES {
        assert!(structure(name).0 == document_in(&set.join(format!("zip_{name}"))).1, "{name}");
    }
    let presets = [("docx_image_in_git", "with_image"), ("docx_zipfile_9", "zipfile-9"), ("docx_stored", "stored")];
    let small = KINDS.map(|k| (k, format!("{k}_small"), "small"));
    let all = presets.iter().map(|(case, preset)| ("docx", case.to_string(), *preset)).chain(small);
    for (kind, case, preset) in all {
        let made = Spec::from(preset).at(&format!("a.{kind}"), 7).bytes();
        assert!(made == document_in(&set.join(&case)).1, "{case}");
    }
}

// --- real documents ---

/// The documents under `ZIPPY_CORPUS`; none without it.
pub fn corpus() -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())).flatten() {
            let path = e.path();
            let kind = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_lowercase();
            if path.is_dir() {
                walk(&path, out);
            } else if KINDS.contains(&kind.as_str()) {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    match std::env::var_os("ZIPPY_CORPUS") {
        Some(dir) => {
            walk(Path::new(&dir), &mut out);
            assert!(!out.is_empty(), "no documents in ZIPPY_CORPUS");
        }
        None => println!("not tested: set ZIPPY_CORPUS to a folder of documents"),
    }
    out.sort();
    out
}

/// Four documents at a time; every one that fails is named.
pub fn for_each(documents: &[PathBuf], test: impl Fn(&Path) + Sync) {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let failed = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                while let Some(path) = documents.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| test(path))).is_err() {
                        failed.lock().unwrap().push(path);
                    }
                }
            });
        }
    });
    let failed = failed.into_inner().unwrap();
    assert!(failed.is_empty(), "failed for: {failed:#?}");
}

#[test]
fn corpus_pointers() {
    let documents = corpus();
    for_each(&documents, |path| {
        let root = PathBuf::from(std::env::var_os("ZIPPY_CORPUS").unwrap());
        let name = path.strip_prefix(&root).unwrap().to_str().unwrap().replace(['/', '\\'], "__");
        let golden = root.join(".golden").join(&*VERSION).join(name + ".pointer");
        let dir = TestDir::new();
        let repo = tracking(&dir.join("r"), "--lfs");
        let kind = path.extension().unwrap().to_str().unwrap().to_lowercase();
        let pointer = clean(&repo, &format!("document.{kind}"), &std::fs::read(path).unwrap());
        if updating() {
            std::fs::create_dir_all(golden.parent().unwrap()).unwrap();
            std::fs::write(golden, pointer).unwrap();
        } else if let Ok(golden) = std::fs::read(&golden) {
            same(&golden, &pointer);
        } else {
            println!("no golden pointer yet for {}: run with ZIPPY_UPDATE_GOLDEN=1", path.display());
        }
    });
}

// --- pointer versions ---

/// A document stored with an older pointer version checks out, shows as
/// unmodified and keeps its pointer through `git add`; a full clean writes the
/// current version. (Nothing to test while there is only one version.)
fn older_pointer_stays_until_the_document_changes(case: &str) {
    for older in versions().iter().filter(|v| **v != *VERSION) {
        let fixture = sets().join(older).join(case);
        let dir = TestDir::new();
        let repo = tracking(&dir.join("r"), "");
        fetch_parts(&repo, &fixture);
        let (name, data) = document_in(&fixture);
        repo.stage_blob(&name, std::fs::read(fixture.join("pointer")).unwrap());
        repo.run(&["add", ".gitattributes", ".gitignore"]);
        repo.commit("stored by an older build");
        repo.run(&["checkout", "--", &name]);
        assert!(repo.read(&name) == data);
        checks::status_clean(&repo);
        repo.touch_documents();
        repo.run(&["add", "--renormalize", "."]);
        checks::status_clean(&repo);
        assert_eq!(repo.pointer("", &name)["VERSION"], *older);
        repo.cmd(&["add", "--renormalize", "."]).env("ZIPPY_FULL_CLEAN", "1").run().check();
        same(&std::fs::read(sets().join(&*VERSION).join(case).join("pointer")).unwrap(), &repo.index_blob(&name));
        repo.remove(&name);
        repo.run(&["checkout", "--", &name]);
        assert!(repo.read(&name) == data);
    }
}

cases! { older_pointer_stays_until_the_document_changes:
    docx_small => ("docx_small"),
    word_like => ("word_like"),
    mixed_producers => ("mixed_producers"),
    zip64 => ("zip_zip64"),
}

/// Lines and keys of a newer minor version that this build does not know are
/// skipped.
#[test]
fn newer_minor_version_still_rebuilds() {
    let fixture = sets().join("1.0/word_like");
    let dir = TestDir::new();
    let repo = tracking(&dir.join("r"), "");
    fetch_parts(&repo, &fixture);
    let pointer = std::fs::read_to_string(fixture.join("pointer")).unwrap();
    let newer = pointer.replace("VERSION 1.0", "VERSION 1.7") + "FUTURE x\n";
    assert!(newer.contains("VERSION 1.7"));
    let (name, data) = document_in(&fixture);
    let out = repo.cmd(&["zippy", "smudge", &name]).input(newer).run().check();
    assert!(out.out == data, "{}", out.stderr());
}

/// A pointer says what the compressor does, so a reader needs no table entry
/// for it: zlib level 4 is in no table, and a pointer that gives it as PROFILE
/// still rebuilds the document.
#[test]
fn unlisted_profile_rebuilds_from_its_description() {
    let how = Deflate { level: 4, ..DEFLATE };
    let parts = document("docx").text(400, 11).parts();
    let entries: Vec<Entry> = parts.iter().map(|(n, d, _)| Entry::new(n, 0, 8, how.run(d), d)).collect();
    let data = raw_zip(&entries);
    let dir = TestDir::new();
    let repo = tracking(&dir.join("r"), "");
    let pointer = clean(&repo, "document.docx", &data);
    assert!(!repo.git(&["zippy", "profiles"]).contains("zlib-4-8-15-0"));
    // the larger parts get a deduced model; the small ones come out the same at level 6
    let model = " deflate=zlib-4-8-15-0";
    assert!(String::from_utf8_lossy(&pointer).contains(model));
    let by_hand = tasks::rewrite_pointer(&pointer, &[("PROFILE", Some("zlib-4-8-15-0"))]);
    let by_hand = String::from_utf8(by_hand).unwrap().replace(model, "");
    assert!(!by_hand.contains(" deflate=") && !by_hand.contains(" preflate="), "{by_hand}");
    let out = repo.cmd(&["zippy", "smudge", "document.docx"]).input(by_hand).run().check();
    assert!(out.out == data, "{}", out.stderr());
}

/// `git zippy profiles` lists every profile a pointer names, with the name
/// people know it by.
#[test]
fn profiles_command_explains_every_profile() {
    let out = Repo::new(&ENV.home).git(&["zippy", "profiles"]);
    let listed: std::collections::BTreeMap<&str, &str> = out
        .lines()
        .filter(|l| l.starts_with("zlib-") || l.starts_with("ng-"))
        .filter_map(|l| Some((l.split_whitespace().next()?, l.split_whitespace().nth(1)?)))
        .collect();
    assert_eq!(listed["zlib-6-8-15-0"], "python-docx");
    assert_eq!(listed["zlib-6-7-15-0+tune8.4.258.32+full"], "msword");
    assert!(out.contains(&format!("pointer format {}", *VERSION)), "{out}");
    let mut used = std::collections::BTreeSet::new();
    for case in CASES {
        let pointer = std::fs::read(sets().join(&*VERSION).join(case).join("pointer")).unwrap();
        for word in String::from_utf8_lossy(&pointer).split_whitespace() {
            used.extend(word.strip_prefix("profile=").map(String::from));
        }
        used.insert(fields(&pointer)["PROFILE"].clone());
    }
    let missing: Vec<_> = used
        .iter()
        .filter(|u| !["fallback", "original"].contains(&u.as_str()) && !listed.contains_key(u.as_str()))
        .collect();
    assert!(used.len() > 2 && missing.is_empty(), "not listed: {missing:?}");
}
