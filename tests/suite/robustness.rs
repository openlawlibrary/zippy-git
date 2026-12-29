//! Input nobody foresaw: one document's trouble stays that document's.
//!
//! - checkout and add use a bounded amount of memory;
//! - a document clean cannot describe is stored whole, never refused;
//! - an internal error in one document does not end the filter for the others;
//! - separate git directory and work tree, unusual bytes in file names, output
//!   into a closed pipe, git gc at the same time, an upgrade into another
//!   folder.
//!
//! `ZIPPY_DEBUG_FAIL` makes a step fail; only a `--features fault-injection`
//! build reads it.

use crate::framework::documents::{Spec, base_entries, structure};
use crate::framework::git::{fields, is_pointer};
use crate::framework::tasks::rewrite_pointer;
use crate::framework::zip::{DEFLATE, DEFLATED, Deflate, Entry, Odd, odd_zip, raw_zip};
use crate::framework::*;
use crate::limits::within;
use crate::local_ref::{PARTS, holds};

fn one() -> (Scenario, Client) {
    pushed(Pushed { lfs: Lfs::No, ..Pushed::docs(&[("a.docx", "text")]) })
}

fn two() -> (Scenario, Client) {
    pushed(Pushed { lfs: Lfs::No, ..Pushed::docs(&[("a.docx", "text"), ("b.docx", "small")]) })
}

/// smudge gives an unusable pointer back as it is, with the reason.
#[track_caller]
pub fn smudge_refuses(p: &Repo, pointer: &[u8], reason: &str) -> Output {
    let out = p.cmd(&["zippy", "smudge", "a.docx"]).input(pointer).run();
    checks::no_crash(&out);
    assert!(out.out == pointer, "not the pointer: {}", git::head(&out.out));
    assert!(out.stderr().contains(reason), "{reason}: {}", out.stderr());
    out
}

/// The document is staged and comes back byte for byte. Returns its pointer.
#[track_caller]
pub fn add_and_check_out(p: &Client, path: &str, data: Vec<u8>) -> String {
    p.write(path, p.scenario.register(data.clone()));
    checks::no_crash(&p.run(&["add", path]));
    let pointer = String::from_utf8(p.index_blob(path)).unwrap();
    p.remove(path);
    p.run(&["checkout-index", "-f", "--", path]);
    assert!(p.read(path) == data, "{path} came back different");
    pointer
}

pub fn needs_fault_injection() {
    assert!(fault_injection_build(), "the program under test is not built with --features fault-injection");
}

// --- memory ---

/// `(N)` stands for N zero bytes. A zip header field holds 65,535 bytes at
/// most, and that is the limit.
fn zero_runs_in_a_pointer_are_limited(from: &str, to: &str) {
    let (_scenario, p) = one();
    let text = String::from_utf8(p.pointer_text("HEAD", "a.docx")).unwrap();
    let bad = text.replacen(from, &to.replace("BIG", &"(1073741824)".repeat(40)), 1);
    assert_ne!(bad, text);
    within(60, || smudge_refuses(&p, bad.as_bytes(), "longer than 65535 bytes"));
}

cases! { zero_runs_in_a_pointer_are_limited:
    in_defaults => (" comment=\n", " comment=BIG\n"),
    in_an_entry => ("ENTRY word/document.xml", "ENTRY word/document.xml lextra=BIG"),
    in_the_archive_line => ("DEFAULTS ", "ARCHIVE comment=BIG\nDEFAULTS "),
    one_byte_too_long => (" comment=\n", " comment=(65536)\n"),
}

#[test]
fn longest_zip_field_still_reads() {
    let (_scenario, p) = one();
    let data = odd_zip(&base_entries(DEFLATE), Odd { comment: &vec![0; 65535], ..Default::default() });
    assert!(add_and_check_out(&p, "c.docx", data).contains("comment=(65535)"));
}

/// The oid of a tree with one entry replaced.
pub fn replace_in_tree(p: &Repo, tree: &str, name: &str, new: impl Fn(&str) -> String) -> String {
    let list = p.git(&["ls-tree", tree]);
    let lines = list.lines().map(|line| {
        let (meta, path) = line.split_once('\t').unwrap();
        let oid = meta.split(' ').nth(2).unwrap();
        if path == name { line.replace(oid, &new(oid)) } else { line.to_string() }
    });
    p.mktree(lines.collect::<Vec<_>>().join("\n") + "\n")
}

/// A layout patch names each entry once; one that names an entry twice is
/// refused.
#[test]
fn layout_patch_cannot_repeat_an_entry() {
    let (_scenario, p) = one();
    let data = structure("trailing_bytes").0;
    let pointer = add_and_check_out(&p, "t.docx", data.clone());
    assert!(pointer.contains("layout=1"));
    let tree = &fields(pointer.as_bytes())["TREE"];
    let forged = replace_in_tree(&p, tree, ".zippy", |sub| {
        replace_in_tree(&p, sub, "layout", |blob| {
            let patch = p.run(&["cat-file", "blob", blob]).out;
            assert!(patch.starts_with(b"ZL1"));
            // no gap patch; copy entry 0; then the real patch
            p.hash_object([b"ZL1\x03\x01\x00", &patch[3..]].concat())
        })
    });
    smudge_refuses(&p, pointer.replace(tree, &forged).as_bytes(), "bad layout patch");
    let real = p.cmd(&["zippy", "smudge", "t.docx"]).input(&pointer).run();
    assert!(real.out == data, "the real one still rebuilds");
}

/// An entry whose header says 10 bytes and whose stream unpacks to 64 MiB is
/// damaged: clean keeps its stored bytes and still unpacks the rest.
#[test]
fn entry_that_unpacks_past_its_declared_size() {
    let (_scenario, p) = one();
    let comp = Deflate { level: 9, ..DEFLATE }.run(&vec![0; 64 << 20]);
    let mut entries = base_entries(DEFLATE);
    entries.push(Entry::new("word/bomb.bin", 0, DEFLATED, comp, b"0123456789"));
    let pointer = add_and_check_out(&p, "bomb.docx", raw_zip(&entries));
    assert!(pointer.contains("ENTRY word/bomb.bin") && pointer.contains("opaque=1"), "{pointer}");
    assert!(!pointer.contains("PROFILE original"));
}

// --- a document clean cannot describe ---

/// Parts of a method zippy does not unpack are kept as they are, also without any bytes.
#[test]
fn empty_entry_of_another_method() {
    let (_scenario, p) = one();
    // what bzip2, method 12, writes for no input
    let stream = b"BZh9\x17\x72\x45\x38\x50\x90\0\0\0\0";
    for (name, comp) in [("stream.docx", stream.to_vec()), ("nothing.docx", Vec::new())] {
        let mut entries = base_entries(DEFLATE);
        entries.push(Entry::new("word/empty.bin", 0, 12, comp, b""));
        let pointer = add_and_check_out(&p, name, raw_zip(&entries));
        assert!(pointer.contains(" opaque=1") && !pointer.contains("PROFILE original"), "{pointer}");
    }
}

/// Whatever fails while a document is described, `git add` succeeds, the
/// document is stored whole with a message that names it, and it checks out.
fn clean_failure_stores_the_document_whole(step: &str, single: bool) {
    needs_fault_injection();
    let (scenario, p) = two();
    if single {
        scenario.single_filter();
    }
    let data = scenario.register(document("docx").text(20, 77));
    p.write("new.docx", &data);
    let out = p.cmd(&["add", "new.docx"]).env("ZIPPY_DEBUG_FAIL", step).run().check();
    let said = out.stderr();
    assert!(said.contains("new.docx: stored whole") && said.contains("ZIPPY_DEBUG_FAIL"), "{said}");
    if !step.starts_with("panic") {
        checks::no_crash(&out);
    }
    assert_eq!(p.pointer(":0", "new.docx")["PROFILE"], "original");
    p.commit("stored whole");
    p.push();
    checks::verify(&p, &["HEAD"]);
    assert!(scenario.fresh_clone().read("new.docx") == data);
    // without the fault the same document is unpacked as usual
    p.cmd(&["add", "--renormalize", "new.docx"]).env("ZIPPY_FULL_CLEAN", "1").run().check();
    assert_ne!(p.pointer(":0", "new.docx")["PROFILE"], "original");
}

cases! { #[cfg_attr(not(feature = "fault-injection"), ignore = "needs --features fault-injection")]
    clean_failure_stores_the_document_whole:
    plan => ("plan", false),
    plan_one_per_document => ("plan", true),
    rebuild => ("rebuild", false),
    rebuild_one_per_document => ("rebuild", true),
    panic => ("panic-clean", false),
    panic_one_per_document => ("panic-clean", true),
}

/// An internal error while rebuilding is reported like any failed document:
/// git finishes, nothing hangs, the files hold their pointer text, and a
/// second checkout restores them.
fn panic_in_smudge_is_that_documents_failure(env: &[(&str, &str)]) {
    needs_fault_injection();
    let (_scenario, p) = two();
    let names = ["a.docx", "b.docx"];
    names.iter().for_each(|n| p.remove(n));
    let out = p.cmd(&["checkout", "--", "."]).env("ZIPPY_DEBUG_FAIL", "panic-smudge").envs(env).run().check();
    let said = out.stderr();
    for name in names {
        checks::holds_pointer_text(&p, name);
        assert!(said.contains(name), "{said}");
    }
    assert!(said.contains("internal error") && said.contains("git zippy checkout"), "{said}");
    p.run(&["zippy", "checkout"]);
    checks::worktree(&p);
}

cases! { #[cfg_attr(not(feature = "fault-injection"), ignore = "needs --features fault-injection")]
    panic_in_smudge_is_that_documents_failure:
    as_installed => (&[]),
    delayed => (&[("ZIPPY_JOBS", "4"), ("ZIPPY_DELAY_MIN", "0")]),
}

// --- where the repository is, and what files are called ---

/// `git --git-dir=X --work-tree=Y` from an unrelated folder: git tells the
/// filter where the repository is.
#[test]
fn separate_git_dir_and_work_tree() {
    let (scenario, p) = one();
    let elsewhere = scenario.at(scenario.dir.join("elsewhere"));
    std::fs::create_dir(&elsewhere.path).unwrap();
    let git_dir = format!("--git-dir={}", p.path.join(".git").display());
    let work_tree = format!("--work-tree={}", p.path.display());
    let run = |args: &[&str]| elsewhere.run(&[&[&git_dir[..], &work_tree], args].concat());
    let data = scenario.register(document("docx").text(20, 91));
    p.write("far.docx", &data);
    run(&["add", "far.docx"]);
    assert_ne!(p.pointer(":0", "far.docx")["PROFILE"], "original");
    run(&["commit", "-q", "-m", "from elsewhere"]);
    p.remove("far.docx");
    run(&["checkout", "--", "far.docx"]);
    assert!(p.read("far.docx") == data);
    p.push();
    checks::fresh_clone(&scenario);
}

/// On POSIX `a\b.docx` is one file name, in the index too: the unchanged
/// document keeps its pointer, and its pointer text on disk is accepted.
#[cfg(target_os = "linux")]
fn backslash_in_a_name_is_a_character(name: &str) {
    let (scenario, p) = one();
    let data = scenario.register(document("docx").text(20, 92));
    p.write(name, &data);
    p.run(&["add", "--", name]);
    p.commit("a backslash");
    let pointer = p.pointer_text("HEAD", name);
    // the fast path: where describing it fails, only the kept pointer is right
    p.touch_documents();
    if cfg!(feature = "fault-injection") {
        let out = p.cmd(&["status", "--porcelain"]).env("ZIPPY_DEBUG_FAIL", "plan").run().check();
        assert!(out.out.is_empty() && !out.stderr().contains("stored whole"), "{out}");
    }
    // pointer text on disk, as after a clone without zippy
    p.write(name, pointer);
    p.run(&["add", "-A"]);
    p.run(&["zippy", "checkout"]);
    assert!(p.read(name) == data);
}

#[cfg(target_os = "linux")]
cases! { backslash_in_a_name_is_a_character:
    in_a_file => ("back\\slash.docx"),
    in_a_folder => ("dir\\sub/x.docx"),
}

/// A Latin-1 file name does not stop the filter: that document and the ones
/// after it are added and checked out.
#[cfg(target_os = "linux")]
#[test]
fn name_that_is_not_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let (scenario, p) = two();
    let path = p.path.join(std::ffi::OsStr::from_bytes(b"caf\xe9.docx"));
    let data = scenario.register(document("docx").text(20, 93));
    std::fs::write(&path, &data).unwrap();
    let later = scenario.register(document("docx").text(20, 94));
    p.write("zz-later.docx", &later);
    checks::no_crash(&p.run(&["add", "-A"]));
    p.commit("a Latin-1 name");
    std::fs::remove_file(&path).unwrap();
    p.remove("zz-later.docx");
    p.remove("a.docx");
    p.run(&["checkout", "--", "."]);
    assert!(std::fs::read(&path).unwrap() == data);
    assert!(p.read("zz-later.docx") == later);
    checks::status_clean(&p);
}

/// `git zippy profiles | head -1`: no error text when the reader leaves.
#[cfg(unix)]
#[test]
fn closed_pipe_ends_quietly() {
    use std::process::Stdio;
    let dir = TestDir::new();
    for _ in 0..5 {
        let mut command = Repo::new(&dir.path).cmd(&["zippy", "profiles"]).into_command();
        let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        drop(child.stdout.take());
        let said = String::from_utf8_lossy(&child.wait_with_output().unwrap().stderr).into_owned();
        for text in ["internal error", "panicked", "Broken pipe"] {
            assert!(!said.contains(text), "{said}");
        }
    }
}

// --- pushes the hook must not block ---

/// A tag need not point at a commit; there is nothing in it to look through.
#[test]
fn tag_of_a_tree_or_blob_can_be_pushed() {
    let (scenario, p) = one();
    let blob = p.git(&["rev-parse", "HEAD:.gitattributes"]);
    p.run(&["tag", "a-tree", &p.git(&["rev-parse", "HEAD^{tree}"])]);
    p.run(&["tag", "a-blob", &blob]);
    p.run(&["tag", "-a", "-m", "annotated", "an-annotated-blob", &blob]);
    checks::no_crash(&p.run(&["push", "-q", "origin", "a-tree", "a-blob", "an-annotated-blob"]));
    p.edit_and_commit("a.docx", "and a branch with them");
    p.run(&["tag", "release"]);
    p.run(&["push", "-q", "origin", "main", "release", "a-tree"]);
    checks::fresh_clone(&scenario);
}

/// A file that starts with ZIPPY-POINTER where zippy tracks nothing (a test
/// fixture, documentation) is the project's own: it blocks no push, and verify
/// does not call it broken. The same text at a tracked path does.
#[test]
fn pointer_like_text_elsewhere_is_left_alone() {
    let (scenario, p) = one();
    let fixture = rewrite_pointer(&p.pointer_text("HEAD", "a.docx"), &[("TREE", Some(&"1".repeat(40)))]);
    p.write("tests/fixtures/sample.pointer", &fixture);
    p.write("docs/format.md", "ZIPPY-POINTER is the first word of a pointer file.\n");
    p.run(&["add", "tests", "docs"]);
    let said = p.run(&["commit", "-q", "-m", "fixtures"]).stderr();
    assert!(!said.contains("names no usable parts tree"), "{said}");
    p.push();
    let said = p.run(&["zippy", "verify"]).stdout();
    let expected = "1 pointer(s) at HEAD: 1 ok, 0 problem(s); 2 file(s) that only look like pointers ignored";
    assert!(said.contains(expected), "{said}");
    let clone = scenario.fresh_clone();
    assert!(clone.read("a.docx") == p.read("a.docx"));
    // an ordinary text file to git: with core.autocrlf it gets CRLF line ends
    assert_eq!(clone.read_text("tests/fixtures/sample.pointer").as_bytes(), fixture);
    assert_eq!(clone.status(), "");
    p.commit_pointer("broken.docx", &fixture);
    let out = p.push_rejected(&["main"]);
    assert!(out.stderr().contains("broken.docx"), "{}", out.output);
}

/// remote.origin.pushurl points at another server whose container has moved
/// on: the hook has to fetch and merge that container, not the fetch URL's.
#[test]
fn push_url_that_differs_from_the_fetch_url() {
    let (scenario, p) = one();
    let url = scenario.url.replace("repo.git", "target.git");
    let target = scenario.at(scenario.origin.path.with_file_name("target.git"));
    scenario.at(&*scenario.dir.path).run(&["clone", "-q", "--mirror", &scenario.url, "origin/target.git"]);
    p.run(&["config", "remote.origin.pushurl", &url]);
    // someone else publishes a version straight to the push target
    let other = scenario.clone("other");
    other.set_origin_url(&url);
    other.edit_and_commit("a.docx", "published to the push target");
    other.push();
    let theirs = other.pointer("HEAD", "a.docx")["TREE"].clone();
    // p, whose fetch URL knows nothing of that, pushes a new document
    p.add_document("mine.docx", document("docx").text(20, 95));
    p.commit("mine");
    let mine = p.pointer("HEAD", "mine.docx")["TREE"].clone();
    checks::no_crash(&p.run(&["push", "-q", "origin", "HEAD:refs/heads/mine"]));
    assert!(holds(&target, PARTS, &theirs) && holds(&target, PARTS, &mine));
}

/// 700 documents cloned before zippy was installed: `git zippy checkout`
/// restores every one (more paths than a command line holds on Windows).
#[test]
fn checkout_restores_many_pointer_files() {
    let name = |n: u64| format!("folder-{}/document number {n:04} with a long name.docx", n % 7);
    let documents = (0..700).map(|n| (name(n), Spec::from(document("docx").text(2, 1000 + n)))).collect();
    let scenario = Scenario::new();
    let p = scenario.clone("publisher");
    p.track_as(&["*.docx"], Lfs::No);
    let documents: Vec<(String, Spec)> = documents;
    let documents: Vec<(String, Vec<u8>)> =
        documents.into_iter().map(|(n, d)| (n, scenario.register(d.at("", 0)))).collect();
    documents.iter().for_each(|(n, d)| p.write(n, d));
    p.run(&["add", "-A"]);
    p.commit("700 documents");
    p.push();
    let config = scenario.config_without_zippy();
    let late = scenario.clone_with("late", &[], &[("GIT_CONFIG_GLOBAL", &config)]);
    assert!(is_pointer(&late.read(&documents[0].0)));
    within(120, || late.run(&["zippy", "checkout"]));
    for (name, data) in &documents {
        assert!(late.read(name) == *data, "{name}");
    }
    assert_eq!(late.status(), "");
}

/// PATH with one more folder in front.
#[cfg(unix)]
pub fn path_with(folder: &std::path::Path) -> std::ffi::OsString {
    let mut path = folder.as_os_str().to_owned();
    path.push(":");
    path.push(&env::ENV.vars.iter().find(|(k, _)| k == "PATH").unwrap().1);
    path
}

/// A background `git gc` can make git-lfs report an object as missing that gc
/// has just packed. The push is tried again; if it keeps failing, the message
/// says what is going on.
#[cfg(unix)] // a shell script stands in for git-lfs
fn push_survives_git_gc(failures: u32, succeeds: bool) {
    let (scenario, p) = one();
    p.edit_and_commit("a.docx", "a new version");
    let object = p.git(&["rev-parse", "HEAD^{tree}"]);
    let bin = scenario.dir.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let count = scenario.dir.join("count").display().to_string();
    let script = format!(
        "#!/bin/sh\n[ \"$1\" = pre-push ] || exit 0\ncat >/dev/null\n\
         n=$(cat '{count}' 2>/dev/null || echo 0); n=$((n + 1)); echo $n > '{count}'\n\
         if [ $n -le {failures} ]; then echo 'ref refs/zippy/parts:: missing object: {object}' >&2; exit 2; fi\n"
    );
    std::fs::write(bin.join("git-lfs"), script).unwrap();
    tasks::make_executable(&bin.join("git-lfs"));
    let push = p.cmd(&["push", "-q", "origin", "main"]).env("PATH", path_with(&bin)).env("ZIPPY_GC_WAIT_MS", "10");
    let out = push.run();
    checks::no_crash(&out);
    if succeeds {
        out.check();
        checks::fresh_clone(&scenario);
    } else {
        let said = out.stderr();
        assert!(!out.ok() && said.contains("git gc") && said.contains("push again"), "{out}");
        assert_ne!(checks::on_origin(&scenario, "main"), p.head(), "the branch went out without its parts");
    }
}

#[cfg(unix)]
cases! { push_survives_git_gc: twice => (2, true), always => (9, false) }

// --- upgrades ---

/// The hooks call the program by its path. After an upgrade into another
/// folder, with the old one removed, the new program's first filter run in a
/// repository rewrites its hooks.
#[cfg(unix)]
#[test]
fn upgrade_into_another_folder_rewrites_the_hooks() {
    let (scenario, p) = one();
    let program = env::ENV.bin.join(env::EXE).canonicalize().unwrap();
    let [old, new] = ["git-zippy-0.2", "git-zippy-0.3"].map(|n| scenario.dir.join(n));
    for folder in [&old, &new] {
        std::fs::create_dir(folder).unwrap();
        std::fs::copy(&program, folder.join("git-zippy")).unwrap();
    }
    let hook = || p.read_text(".git/hooks/pre-push");
    p.set_env("PATH", path_with(&old));
    p.run(&["zippy", "install"]);
    p.edit_and_commit("a.docx", "with the old program");
    assert!(hook().contains(old.to_str().unwrap()));
    p.push();

    p.set_env("PATH", path_with(&new));
    scenario.at(&*scenario.dir.path).run(&["zippy", "install"]); // outside any repository
    std::fs::remove_dir_all(&old).unwrap();
    p.edit_and_commit("a.docx", "with the new program");
    assert!(hook().contains(new.to_str().unwrap()) && !hook().contains(old.to_str().unwrap()), "{}", hook());
    let tree = &p.pointer("HEAD", "a.docx")["TREE"];
    assert!(holds(&p, crate::local_ref::LOCAL, tree), "post-commit did not run after the upgrade");
    p.push();
    checks::fresh_clone(&scenario);
}
