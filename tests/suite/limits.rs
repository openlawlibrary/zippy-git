//! Add, checkout and the hooks take a bounded amount of memory and time,
//! whatever a document, a pointer or a tree says. A document over a limit is
//! stored another way and still comes back byte for byte; a pointer over one is
//! refused with a reason.

use std::time::{Duration, Instant};

use crate::framework::container::{blob_line, tree_line};
use crate::framework::documents::base_and;
use crate::framework::git::{fields, head};
use crate::framework::random::Random;
use crate::framework::tasks::rewrite_pointer;
use crate::framework::zip::{DEFLATE, DEFLATED, Deflate, Entry, crc32, deflate, raw_zip};
use crate::framework::*;
use crate::remotes::{one, tree_of};
use crate::robustness::{add_and_check_out, needs_fault_injection, smudge_refuses};

/// Ten times as long while coverage is measured, which slows zippy down.
#[track_caller]
pub fn within<T>(seconds: u64, what: impl FnOnce() -> T) -> T {
    let limit = Duration::from_secs(if cfg!(coverage) { 10 * seconds } else { seconds });
    let start = Instant::now();
    let result = what();
    let took = start.elapsed();
    assert!(took < limit, "took {took:?}, limit {limit:?}");
    result
}

/// a.docx's pointer.
fn pointer(p: &Client) -> String {
    String::from_utf8(p.pointer_text("HEAD", "a.docx")).unwrap()
}

/// With another parts tree.
fn with_tree(pointer: &str, tree: &str) -> Vec<u8> {
    rewrite_pointer(pointer.as_bytes(), &[("TREE", Some(tree))])
}

/// The first entry of a pointer that has no attributes.
fn plain_entry(pointer: &str) -> &str {
    pointer.lines().find(|l| l.starts_with("ENTRY ") && !l.contains('=')).unwrap()
}

#[track_caller]
fn smudge(p: &Client, pointer: &[u8]) -> Output {
    let out = within(60, || p.cmd(&["zippy", "smudge", "a.docx"]).input(pointer).run());
    checks::no_crash(&out);
    out
}

#[track_caller]
fn rebuilds(p: &Client, pointer: &[u8]) {
    let out = smudge(p, pointer);
    assert!(out.out == p.read("a.docx"), "not the document: {}: {}", head(&out.out), out.stderr());
}

#[track_caller]
fn refused(p: &Client, pointer: &[u8], reason: &str) {
    within(60, || smudge_refuses(p, pointer, reason));
}

// --- documents ---

/// 2,000 directory records for one 200 KB entry: stored whole, not unpacked
/// 2,000 times.
#[test]
fn entries_that_share_one_local_header() {
    let (_scenario, p) = one();
    let one = raw_zip(&[Entry::stored("f.xml", &vec![b'A'; 200_000])]);
    let at = one.len() - 22; // the end record; the directory's only record is before it
    let start = u32::from_le_bytes(one[at + 16..at + 20].try_into().unwrap()) as usize;
    let mut data = one[..start].to_vec();
    data.extend(one[start..at].repeat(2000));
    let size = (data.len() - start) as u32;
    let count = 2000u16.to_le_bytes();
    data.extend([b"PK\x05\x06\0\0\0\0", &count[..], &count, &size.to_le_bytes(), &one[at + 16..]].concat());
    let text = within(60, || add_and_check_out(&p, "shared.docx", data));
    assert!(text.contains("\nPROFILE original\n"), "{text}");
}

/// A name with many folder levels is stored under .zippy/part/<n>, and the
/// parts tree stays shallow.
fn deep_entry_name(depth: usize) {
    let (_scenario, p) = one();
    let entries = base_and(vec![Entry::deflated("a/".repeat(depth) + "x.xml", b"<x/>")]);
    let text = within(60, || add_and_check_out(&p, "deep.docx", raw_zip(&entries)));
    let paths = p.git(&["ls-tree", "-r", "--name-only", &fields(text.as_bytes())["TREE"]]);
    assert!(paths.lines().all(|l| l.matches('/').count() <= 3), "{paths}");
    assert!(text.contains(" part="));
}

cases! { deep_entry_name: levels_40 => (40), levels_30000 => (30_000) }

/// Entries with long extra fields and comments would give a pointer over 1 MiB,
/// which the hooks do not read: the document is stored whole and published like
/// any other.
#[test]
fn document_whose_pointer_would_be_too_large() {
    let (scenario, p) = one();
    let bytes: Vec<u8> = (0..=255).collect::<Vec<u8>>().repeat(234); // 59,904
    let (mut data, mut directory) = (Vec::new(), Vec::new());
    for i in 0..6u8 {
        let name = format!("f{i}.xml");
        let one = raw_zip(&[Entry::stored(&name, b"<x/>")]);
        let local = 30 + name.len() + 4;
        // the directory record with an extra field and a comment, different in every entry
        let mut record = one[local..local + 46 + name.len()].to_vec();
        let extra = [&[0x99, 0x99][..], &59_996u16.to_le_bytes(), &bytes, &[0; 91], &[i]].concat();
        let comment = [&bytes[..], &[i]].concat();
        record[30..32].copy_from_slice(&(extra.len() as u16).to_le_bytes());
        record[32..34].copy_from_slice(&(comment.len() as u16).to_le_bytes());
        record[42..46].copy_from_slice(&(data.len() as u32).to_le_bytes());
        directory.extend([record, extra, comment].concat());
        data.extend(&one[..local]);
    }
    let sizes = [directory.len() as u32, data.len() as u32].map(u32::to_le_bytes).concat();
    let data = [&data[..], &directory, b"PK\x05\x06\0\0\0\0\x06\0\x06\0", &sizes, &[0, 0]].concat();
    let text = add_and_check_out(&p, "wide.docx", data.clone());
    assert!(text.len() < 1 << 20 && text.contains("\nPROFILE original\n"), "{} bytes", text.len());
    p.commit("wide");
    p.push();
    assert!(scenario.fresh_clone().read("wide.docx") == data);
}

/// Past the limit for a document's unpacked size (here 1 MiB), entries keep
/// their packed bytes.
#[test]
fn unpacked_size_of_a_document() {
    let (_scenario, p) = one();
    p.set_env("ZIPPY_MAX_UNPACKED_MB", "1");
    let digits = format!("<w>{}</w>", "0123456789".repeat(300_000));
    let reversed: String = digits.chars().rev().collect();
    let entries = [("word/big1.xml", &digits), ("word/big2.xml", &reversed)];
    let entries = base_and(entries.map(|(n, d)| Entry::deflated(n, d.as_bytes())).to_vec());
    let text = add_and_check_out(&p, "big.docx", raw_zip(&entries));
    assert_eq!(text.matches(" opaque=1").count(), 2, "{text}");
}

/// 300 small entries that each declare 4 GiB.
#[test]
fn declared_sizes_do_not_reserve_memory() {
    let (_scenario, p) = one();
    let entries: Vec<Entry> = (0..300).map(|i| Entry::deflated(format!("f{i}.xml"), b"<x/>")).collect();
    let mut data = raw_zip(&entries);
    let sizes = [&crc32(b"<x/>").to_le_bytes()[..], &(deflate(b"<x/>").len() as u32).to_le_bytes()].concat();
    let places: Vec<usize> = data.windows(8).enumerate().filter(|(_, w)| *w == sizes).map(|(i, _)| i + 8).collect();
    assert_eq!(places.len(), 600);
    places.iter().for_each(|at| data[*at..at + 4].copy_from_slice(&0xFFFF_FFFEu32.to_le_bytes()));
    within(60, || add_and_check_out(&p, "sizes.docx", data));
}

/// One block end or flush point every 40 bytes, 7,500 of them.
fn stream_in_thousands_of_pieces(flush: i32) {
    let (_scenario, p) = one();
    let plain: String = (0..7500).map(|i| format!("<w:p>{i:06} some text of a paragraph</w:p>")).collect();
    let comp = Deflate { flush_every: 40, flush, ..DEFLATE }.run(plain.as_bytes());
    let entries = base_and(vec![Entry::new("word/cut.xml", 0, DEFLATED, comp, plain.as_bytes())]);
    within(120, || add_and_check_out(&p, "cut.docx", raw_zip(&entries)));
}

cases! { stream_in_thousands_of_pieces:
    blocks => (libz_sys::Z_BLOCK),
    full_flushes => (libz_sys::Z_FULL_FLUSH),
}

/// A document whose stream starts with empty blocks, `times` 4 of them.
fn empty_blocks(times: usize) -> Vec<u8> {
    let plain = b"<w:p>some text of a paragraph</w:p>".repeat(2000);
    // four empty blocks with fixed codes, 10 bits each
    let comp = [[0b10, 0b1000, 0b10_0000, 0b1000_0000, 0].repeat(times), deflate(&plain)].concat();
    raw_zip(&base_and(vec![Entry::new("word/blocks.xml", 0, DEFLATED, comp, &plain)]))
}

#[test]
fn stream_with_millions_of_empty_blocks() {
    let (_scenario, p) = one();
    within(60, || add_and_check_out(&p, "blocks.docx", empty_blocks(500_000)));
}

/// Larger preflate corrections are applied in a process of their own with a
/// limit on its memory; over it the pointer text is what comes out.
/// (preflate-helper sends a small one there too.)
#[cfg_attr(not(feature = "fault-injection"), ignore = "needs --features fault-injection")]
#[test]
fn preflate_rebuild_has_a_memory_limit() {
    needs_fault_injection();
    let (_scenario, p) = one();
    let data = empty_blocks(15_000);
    let text = add_and_check_out(&p, "blocks.docx", data.clone());
    assert!(text.contains(" preflate="), "{text}");
    let smudge = |limit: &[(&str, &str)]| {
        let cmd = p.cmd(&["zippy", "smudge", "blocks.docx"]).input(&text).envs(limit);
        cmd.env("ZIPPY_DEBUG_FAIL", "preflate-helper").run()
    };
    let out = smudge(&[]);
    assert!(out.out == data, "{}", out.stderr());
    let out = smudge(&[("ZIPPY_PREFLATE_MAX_MB", "1")]);
    checks::no_crash(&out);
    assert!(out.out == text.as_bytes() && out.stderr().contains("ZIPPY_PREFLATE_MAX_MB"), "{}", out.stderr());
}

/// Two parts of about 700 KB from a compressor no profile names. Both are
/// searched and get a model. With 1 MiB of search per document the larger one
/// is searched and the other is stored another way; the document comes back
/// either way, and the same setting gives the same pointer again.
#[test]
fn compressor_search_has_a_budget_per_document() {
    let (_scenario, p) = one();
    let how = Deflate { level: 2, memlevel: 3, wbits: -12, ..DEFLATE };
    let part = |name: &str, seed, size| {
        let mut random = Random::new(seed);
        let mut word =
            |_| (0..3 + random.below(7)).map(|_| (b'a' + random.below(26) as u8) as char).collect::<String>();
        let words: Vec<String> = (0..400).map(&mut word).collect();
        let mut text = String::from("<w>");
        while text.len() < size {
            let word: &String = random.choice(&words);
            text += word;
            text.push(' ');
        }
        text += "</w>";
        Entry::new(name, 0, DEFLATED, how.run(text.as_bytes()), text.as_bytes())
    };
    let data = raw_zip(&base_and(vec![part("word/a.xml", 1, 700_000), part("word/b.xml", 2, 650_000)]));
    let add = || {
        let text = add_and_check_out(&p, "odd.docx", data.clone());
        p.run(&["rm", "-q", "--cached", "odd.docx"]);
        text
    };
    let full = add();
    assert_eq!(full.matches(" deflate=").count(), 2, "{full}");
    p.set_env("ZIPPY_MAX_SEARCH_MB", "1");
    p.set_env("ZIPPY_LOG", "info");
    p.set_env("ZIPPY_FULL_CLEAN", "1");
    let less = add();
    let line = |name: &str| less.lines().find(|l| l.starts_with(&format!("ENTRY word/{name}"))).unwrap();
    let (a, b) = (line("a.xml"), line("b.xml"));
    assert!(a.contains(" deflate=") && !a.contains(" residual="), "{a}");
    assert!(!b.contains(" deflate=zlib-2-3-12-0") || b.contains(" residual=1"), "{b}");
    assert_eq!(add(), less);
    assert!(p.read_text("zippy_clean.log").contains("word/b.xml is not searched for its compressor"));
}

// --- pointers ---

/// Three default fields of 64 KB times 50,000 short ENTRY lines.
#[test]
fn default_fields_times_entries() {
    let (_scenario, p) = one();
    let text = pointer(&p);
    let start = text.split("\nENTRY ").next().unwrap();
    let long = " lextra=(65535) cextra=(65535) comment=(65535)";
    let entries: String = (0..50_000).map(|i| format!("\nENTRY e{i}")).collect();
    let text = start.replace(" lextra= cextra= comment=", long) + &entries + "\n";
    assert!(text.contains(long) && text.len() < 1 << 20);
    refused(&p, text.as_bytes(), "add up to more than 64 MiB");
}

#[test]
fn one_part_named_many_times() {
    let (_scenario, p) = one();
    let text = pointer(&p);
    let line = format!("{}\n", plain_entry(&text));
    refused(&p, text.replacen(&line, &line.repeat(300), 1).as_bytes(), "two entries are named");
}

fn entry_name(name: &str, reason: &str) {
    let (_scenario, p) = one();
    refused(&p, format!("{}ENTRY {name}\n", pointer(&p)).as_bytes(), reason);
}

cases! { entry_name:
    very_long => (&("a/".repeat(500_000) + "x"), "longer than 65535 bytes"),
    many_folders => (&("a/".repeat(40) + "x"), "more folder levels"),
}

/// A newer minor version may have keys this build skips.
#[test]
fn many_unknown_keys() {
    let (_scenario, p) = one();
    let text = pointer(&p).replacen("VERSION 1.0", "VERSION 1.9", 1);
    let line = plain_entry(&text);
    let keys: String = (0..100_000).map(|i| format!(" k{i}=1")).collect();
    let text = text.replacen(line, &format!("{line}{keys}"), 1);
    assert!(text.len() < 1 << 20);
    rebuilds(&p, text.as_bytes());
}

fn entry_attributes(attributes: &str, reason: &str) {
    let (_scenario, p) = one();
    let text = pointer(&p);
    let line = plain_entry(&text);
    refused(&p, text.replacen(line, &format!("{line} {attributes}"), 1).as_bytes(), reason);
}

cases! { entry_attributes:
    lzma_dictionary => ("method=14 codec=lzma-6-091405005dffffffff", "LZMA dictionary"),
    // it can be read, but compressing with it takes far more
    lzma_dictionary_for_compressing => ("method=14 codec=lzma-6-091405005d00000008", "limit for compressing"),
}

fn profile(profile: &str) {
    let (_scenario, p) = one();
    let text = rewrite_pointer(pointer(&p).as_bytes(), &[("PROFILE", Some(profile))]);
    refused(&p, &text, "compression profile");
}

cases! { profile:
    long_match_search => ("zlib-9-9-15-0+tune32768.32768.32768.32768"),
    endless_match_search => ("zlib-6-8-15-0+tune8.4.258.0"),
}

// --- trees ---

/// A parts tree with very many more paths: checkout opens what the entries name
/// and nothing else.
#[test]
fn checkout_reads_only_the_parts_a_pointer_names() {
    let (_scenario, p) = one();
    let more = p.repeating_tree(&vec![0; 1 << 20], 6, 16);
    let tree = p.tree_with(&tree_of(&p, "a.docx"), "junk", |n| tree_line(&more, n));
    rebuilds(&p, &with_tree(&pointer(&p), &tree));
}

/// The same when git adds the document, and when a delayed checkout sizes it.
fn document_with_a_repeating_parts_tree(file: &[u8], env: &[(&str, &str)]) {
    let (_scenario, p) = one();
    let text = pointer(&p);
    let more = p.repeating_tree(file, 6, 16);
    let other = with_tree(&text, &p.tree_with(&tree_of(&p, "a.docx"), "junk", |n| tree_line(&more, n)));
    p.commit_pointer("c.docx", &other);
    p.write("c.docx", p.read("a.docx"));
    within(60, || p.run(&["add", "c.docx"]));
    // kept (it does rebuild the document) or cleaned again
    let staged = p.index_blob("c.docx");
    assert!(staged == other || staged == text.as_bytes());
    p.stage_blob("c.docx", &other);
    p.remove("c.docx");
    checks::no_crash(&within(60, || p.cmd(&["checkout", "--", "c.docx"]).envs(env).run().check()));
    assert!(p.read("c.docx") == p.read("a.docx"));
}

cases! { document_with_a_repeating_parts_tree:
    as_installed => (b"x", &[]),
    delayed => (b"", &[("ZIPPY_JOBS", "4"), ("ZIPPY_DELAY_MIN", "65536")]),
}

/// A tree that lists `a` four times on each of 30 levels: 4^30 ways to an
/// entry named a/a/.../x.
#[test]
fn parts_tree_that_repeats_a_folder_name() {
    let (_scenario, p) = one();
    let mut level = p.tree(&[blob_line(&p.hash_object("<x/>"), "x")]);
    for _ in 0..30 {
        level =
            p.tree(&[tree_line(&level, "a"), tree_line(&level, "a"), tree_line(&level, "a"), tree_line(&level, "a")]);
    }
    if p.tree_lines(&level).len() < 4 {
        println!("not tested: this git writes no tree with a repeated name");
        return;
    }
    let tree = p.tree_with(&tree_of(&p, "a.docx"), "a", |n| tree_line(&level, n));
    let text = format!("{}ENTRY {}x\n", pointer(&p), "a/".repeat(30));
    refused(&p, &with_tree(&text, &tree), "more than once");
}

/// A commit is no parts tree, though it leads to one.
#[test]
fn parts_tree_must_be_a_tree() {
    let (_scenario, p) = one();
    let commit = p.git(&["commit-tree", &tree_of(&p, "a.docx"), "-m", "wrapped"]);
    refused(&p, &with_tree(&pointer(&p), &commit), "is not in this repository");
}

/// A commit with HEAD's files and one more tree.
fn commit_with(p: &Client, more: &str) -> String {
    let tree = p.tree_with("HEAD^{tree}", "junk", |n| tree_line(more, n));
    p.git(&["commit-tree", &tree, "-p", "HEAD", "-m", "one more folder"])
}

/// verify looks at a subtree once. A tree 600 folders deep is refused.
#[test]
fn verify_of_a_repeating_tree() {
    let (_scenario, p) = one();
    let commit = commit_with(&p, &p.repeating_tree(b"x", 8, 16));
    let said = within(60, || p.run(&["zippy", "verify", &commit])).stdout();
    assert!(said.contains("1 ok, 0 problem(s)"), "{said}");
    let commit = commit_with(&p, &p.repeating_tree(b"x", 600, 1));
    let out = within(60, || p.try_run(&["zippy", "verify", &commit]));
    checks::no_crash(&out);
    assert!(!out.ok() && out.stderr().contains("not verified"), "{out}");
}

/// prune, push and sync read what a commit changes, not every path of it.
#[test]
fn hooks_with_a_repeating_tree() {
    let (_scenario, p) = one();
    let commit = commit_with(&p, &p.repeating_tree(b"x", 8, 16));
    p.run(&["update-ref", "refs/heads/main", &commit]);
    p.run(&["read-tree", "HEAD~1"]); // the index and the working tree stay small
    within(60, || p.run(&["zippy", "prune"]));
    within(60, || p.run(&["push", "-q", "origin", &format!("{commit}:refs/heads/more")]));
    within(60, || p.run(&["zippy", "sync"]));
}

// --- fetches ---

/// `git-lfs` as a shell script, first on PATH.
#[cfg(unix)]
fn stand_in_for_git_lfs(scenario: &Scenario, script: &str) {
    let bin = scenario.dir.join("bin");
    std::fs::create_dir(&bin).unwrap();
    std::fs::write(bin.join("git-lfs"), format!("#!/bin/sh\n{script}")).unwrap();
    tasks::make_executable(&bin.join("git-lfs"));
    scenario.origin.set_env("PATH", crate::robustness::path_with(&bin));
}

/// a.docx's pointer with images that are LFS objects nobody has.
#[cfg(unix)]
fn with_missing_images(p: &Client, count: usize) -> Vec<u8> {
    use std::fmt::Write as _;
    let mut lines = p.tree_lines(&tree_of(p, "a.docx"));
    let mut text = pointer(p);
    for i in 0..count {
        let lfs = format!("version https://git-lfs.github.com/spec/v1\noid sha256:{i:064x}\nsize 5\n");
        lines.push(blob_line(&p.hash_object(lfs), &format!("img{i:03}.png")));
        writeln!(text, "ENTRY img{i:03}.png").unwrap();
    }
    with_tree(&text, &p.tree(&lines))
}

/// One missing LFS object stops the downloads for that document: git-lfs is
/// started for a few of 300 images, not for all.
#[cfg(unix)]
#[test]
fn missing_lfs_objects_of_one_document() {
    let (scenario, p) = one();
    let count = scenario.dir.join("count");
    let text = with_missing_images(&p, 300);
    stand_in_for_git_lfs(&scenario, &format!("echo x >> {}\nexit 2\n", scenario::quoted(&count)));
    let out = smudge(&p, &text).check();
    assert!(git::is_pointer(&out.out), "{}", out.stderr());
    let started = std::fs::read_to_string(count).unwrap().lines().count();
    assert!((1..=16).contains(&started), "git-lfs was started {started} times");
}

/// A git-lfs that writes a megabyte of errors does not block the filter, and a
/// login in a URL of that text is left out of the report.
#[cfg(unix)]
#[test]
fn long_error_text_from_git_lfs() {
    let (scenario, p) = one();
    let text = with_missing_images(&p, 1);
    let script = "echo 'batch: https://ana:s3cret@lfs.example/x: 403' >&2\n\
                  head -c 1000000 /dev/zero | tr '\\0' e >&2\nexit 2\n";
    stand_in_for_git_lfs(&scenario, script);
    let out = within(60, || smudge(&p, &text)).check();
    assert!(git::is_pointer(&out.out));
    let said = out.stderr();
    assert!(said.contains("https://lfs.example/x") && !said.contains("s3cret"), "{}", &said[..said.len().min(300)]);
    assert!(!p.text_or_empty("zippy_smudge.log").contains("s3cret"));
}

/// The single-file filter is one process per document. A fetch that did not
/// bring the parts is not repeated for the next document a moment later;
/// `ZIPPY_FETCH_NOW` (`git zippy checkout`) always fetches.
#[test]
fn single_file_smudge_does_not_fetch_every_time() {
    let (scenario, p) = one();
    let text = with_tree(&pointer(&p), &"1".repeat(40));
    let trace = scenario.dir.join("trace");
    let fetches = |env: &[(&str, &str)]| {
        std::fs::write(&trace, "").unwrap();
        let cmd = p.cmd(&["zippy", "smudge", "a.docx"]).input(&text).env("GIT_TRACE", &trace).envs(env);
        assert!(cmd.run().check().out == text);
        String::from_utf8_lossy(&std::fs::read(&trace).unwrap()).matches("built-in: git fetch").count()
    };
    assert!(fetches(&[]) >= 1);
    assert_eq!(fetches(&[]), 0);
    assert!(fetches(&[("ZIPPY_FETCH_NOW", "1")]) >= 1);
}

// --- pointers already in the index ---

/// The index has, for new.docx, a pointer with that document's hash and the
/// parts of another: adding the document stores it instead of keeping that.
#[test]
fn index_pointer_with_other_parts_is_not_kept() {
    let (scenario, p) = one();
    p.add_document("b.docx", "small");
    let doc = scenario.register(document("docx").text(6, 42));
    let other = rewrite_pointer(&p.index_blob("b.docx"), &[("HASH", Some(&sha256(&doc)))]);
    p.commit_pointer("new.docx", &other);
    p.write("new.docx", &doc);
    p.run(&["add", "new.docx"]);
    assert!(p.index_blob("new.docx") != other, "the other pointer was kept for the document");
    p.commit("the document");
    p.push();
    assert!(scenario.fresh_clone().read("new.docx") == doc);
}

/// An unchanged document in a new clone keeps its pointer and is not unpacked
/// again.
#[cfg_attr(not(feature = "fault-injection"), ignore = "needs --features fault-injection")]
#[test]
fn unchanged_document_is_not_unpacked_again() {
    needs_fault_injection();
    let (scenario, _p) = one();
    let clone = scenario.clone("reader");
    let before = clone.index_blob("a.docx");
    clone.touch_documents();
    clone.cmd(&["add", "-A"]).env("ZIPPY_DEBUG_FAIL", "plan").run().check();
    assert!(clone.index_blob("a.docx") == before);
    checks::status_clean(&clone);
}

/// Before an index pointer is kept in a clone that has not rebuilt it yet, zippy
/// checks that it does rebuild. An internal error there means that the document
/// is cleaned again.
fn index_pointer_whose_check_fails(single: bool) {
    needs_fault_injection();
    let (scenario, _p) = one();
    let clone = scenario.clone("reader");
    let before = clone.index_blob("a.docx");
    let _ = std::fs::remove_file(clone.path.join(".git/zippy/verified"));
    clone.touch_documents();
    let cmd = if single {
        clone.cmd(&["zippy", "clean", "a.docx"]).input(clone.read("a.docx"))
    } else {
        clone.cmd(&["add", "-A"])
    };
    let out = cmd.env("ZIPPY_DEBUG_FAIL", "panic-kept").run().check();
    assert!((if single { out.out.clone() } else { clone.index_blob("a.docx") }) == before);
    let said = out.stderr() + &clone.text_or_empty("zippy_clean.log");
    assert!(said.contains("does not rebuild"), "the check did not run: {said}");
    checks::status_clean(&clone);
}

cases! { #[cfg_attr(not(feature = "fault-injection"), ignore = "needs --features fault-injection")]
    index_pointer_whose_check_fails: long_running => (false), one_per_document => (true)
}

/// Without the long-running filter an internal error in one document leaves its
/// pointer text, and git goes on.
#[cfg_attr(not(feature = "fault-injection"), ignore = "needs --features fault-injection")]
#[test]
fn single_file_smudge_survives_an_internal_error() {
    needs_fault_injection();
    let (_scenario, p) = one();
    let text = pointer(&p);
    let out = p.cmd(&["zippy", "smudge", "a.docx"]).input(&text).env("ZIPPY_DEBUG_FAIL", "panic-smudge").run().check();
    assert!(out.out == text.as_bytes());
}

#[cfg(target_os = "linux")]
#[test]
fn single_file_smudge_of_a_name_that_is_not_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let (_scenario, p) = one();
    let name = std::ffi::OsStr::from_bytes(b"caf\xe9.docx");
    let out = p.cmd(&["zippy", "smudge"]).arg(name).input(pointer(&p)).run().check();
    checks::no_crash(&out);
    assert!(out.out == p.read("a.docx"));
}

/// Two names that differ only in bytes that are not UTF-8 are both written by a
/// delayed checkout.
#[cfg(target_os = "linux")]
#[test]
fn delayed_checkout_of_names_that_are_not_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let (_scenario, p) = one();
    let names = [&b"caf\xe9.docx"[..], b"caf\xe8.docx", b"end\n.docx"];
    let documents = [0, 1, 2].map(|i| {
        let path = p.path.join(std::ffi::OsStr::from_bytes(names[i]));
        (path, document("docx").text(3, 20 + i as u64).bytes())
    });
    documents.iter().for_each(|(path, data)| std::fs::write(path, data).unwrap());
    p.run(&["add", "-A"]);
    p.commit("names");
    documents.iter().for_each(|(path, _)| std::fs::remove_file(path).unwrap());
    p.cmd(&["checkout", "--", "."]).envs(&[("ZIPPY_JOBS", "4"), ("ZIPPY_DELAY_MIN", "0")]).run().check();
    for (path, data) in &documents {
        assert!(std::fs::read(path).unwrap() == *data, "{path:?}");
    }
}
