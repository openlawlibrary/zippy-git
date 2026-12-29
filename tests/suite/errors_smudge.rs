//! Smudge on pointers it cannot use: written by another tool, mangled by a
//! merge or an editor, from a newer version, or with parts that are not here.
//! Whatever the cause:
//!
//! - the git command finishes, and HEAD, index and other documents are right;
//! - the document holds its pointer text, never wrong or partial bytes;
//! - the failure is reported with the path, a reason and how to recover;
//! - `git status` stays clean, and `git zippy verify` fails.
//!
//! And pointers that differ only in ways the format allows check out.

use crate::framework::git::is_pointer;
use crate::framework::tasks::rewrite_pointer;
use crate::framework::*;

const OTHER_FORMAT: &str = "pointer of another format";

fn two() -> (Scenario, Client) {
    pushed(Pushed { lfs: Lfs::No, ..Pushed::docs(&[("a.docx", "with_image"), ("b.docx", "text")]) })
}

/// The pointer broken in one way, and what the report must say.
fn broken(case: &str, text: &[u8], p: &Repo) -> (Vec<u8>, &'static str) {
    let set = |key, value: &str| rewrite_pointer(text, &[(key, Some(value))]);
    let drop = |key| rewrite_pointer(text, &[(key, None)]);
    let string = String::from_utf8(text.to_vec()).unwrap();
    match case {
        "other_hash" => (set("HASH", &sha256(b"other bytes")), "does not match the committed hash"),
        "newer_major" => (set("VERSION", "99.0"), "newer than this extension"),
        "older_major" => (set("VERSION", "0.9"), "never released"),
        "malformed_version" => (set("VERSION", "one.zero"), "malformed pointer version"),
        "no_version" => (drop("VERSION"), "no VERSION line"),
        // a pointer describes the compressor; what this build cannot run is refused, never guessed
        "unknown_profile" => (set("PROFILE", "no-such-profile#1"), OTHER_FORMAT),
        "profile_with_unknown_flag" => (set("PROFILE", "zlib-6-8-15-0+dict"), OTHER_FORMAT),
        "profile_out_of_range" => (set("PROFILE", "zlib-6-8-16-0"), OTHER_FORMAT),
        // builds from before the format was final named the profile
        "profile_name" => (set("PROFILE", "python-docx"), OTHER_FORMAT),
        "unknown_line" => ([text, b"FUTURE x\n"].concat(), "unknown line"),
        "no_tree" => (drop("TREE"), "no TREE line"),
        "tree_not_hex" => (set("TREE", "zzzz"), "bad TREE"),
        "tree_absent" => (set("TREE", &"1".repeat(40)), "not in this repository"),
        "tree_is_a_blob" => (set("TREE", &p.hash_object("not a tree\n")), "a.docx"),
        "tree_is_empty" => (set("TREE", &p.mktree("")), "parts tree has no"),
        "first_line_only" => ([text.split(|b| *b == b'\n').next().unwrap(), b"\n"].concat(), "no VERSION line"),
        "first_word_only" => (b"ZIPPY-POINTER".to_vec(), "no VERSION line"),
        "bad_escape_in_a_name" => {
            (string.replace("ENTRY word/document.xml", "ENTRY word/doc%ZZument.xml").into(), "bad escape")
        }
        "entry_dropped" => {
            let kept: Vec<&str> = string.split('\n').filter(|l| !l.starts_with("ENTRY word/document")).collect();
            (kept.join("\n").into(), "does not match the committed hash")
        }
        "not_utf8" => ([text, b"\xff\xfe\x00junk\n"].concat(), "a.docx"),
        "over_1_mb" => ([text, b"COMMENT ", &vec![b'x'; 2 << 20], b"\n"].concat(), "a.docx"),
        _ => panic!("no such case: {case}"),
    }
}

/// Commit a.docx's pointer broken in one way. Returns it and the reason.
fn commit_broken(p: &Client, case: &str) -> (Vec<u8>, &'static str) {
    let text = p.pointer_text("HEAD", "a.docx");
    let (broken, reason) = broken(case, &text, p);
    assert!(broken != text);
    p.commit_pointer("a.docx", &broken);
    (broken, reason)
}

fn check_out_again(p: &Client, paths: &[&str]) -> Output {
    paths.iter().for_each(|path| p.remove(path));
    let out = p.try_run(&[&["checkout", "--"], paths].concat());
    checks::no_crash(&out);
    out.check()
}

/// `single`: git runs the filter once per document.
fn unusable_pointer_holds_its_text(case: &str, single: bool) {
    let (scenario, p) = two();
    if single {
        scenario.single_filter();
    }
    let b = p.read("b.docx");
    let (broken, reason) = commit_broken(&p, case);
    let said = check_out_again(&p, &["a.docx", "b.docx"]).stderr();
    assert!(p.read("a.docx") == broken, "a broken pointer must check out as its own text");
    assert!(p.read("b.docx") == b);
    assert!(said.contains("a.docx") && said.contains(reason), "{said}");
    assert!(said.contains("git zippy checkout") && !said.contains("b.docx"), "{said}");
    checks::status_clean(&p);
    let report = p.try_run(&["zippy", "verify"]);
    checks::no_crash(&report);
    assert!(report.code == 1 && report.stdout().contains("POINTER TEXT  a.docx"), "{report}");
}

/// Every case with the long-running filter and with one process per document.
macro_rules! each_filter {
    ($f:ident: $($name:ident)*) => {
        mod $f {
            fn long_running(case: &str) {
                super::$f(case, false);
            }
            fn one_per_document(case: &str) {
                super::$f(case, true);
            }
            cases! { long_running: $($name => (stringify!($name))),* }
            cases! { one_per_document: $($name => (stringify!($name))),* }
        }
    };
}

each_filter! { unusable_pointer_holds_its_text:
    other_hash newer_major older_major malformed_version no_version unknown_profile profile_with_unknown_flag
    profile_out_of_range profile_name unknown_line no_tree tree_not_hex tree_absent tree_is_a_blob tree_is_empty
    first_line_only first_word_only bad_escape_in_a_name entry_dropped not_utf8 over_1_mb
}

/// `git cat-file --filters` gives the pointer text, not a wrong document.
fn unusable_pointer_in_cat_file(case: &str) {
    let (_scenario, p) = two();
    let (broken, _) = commit_broken(&p, case);
    assert!(p.checkout_bytes("HEAD", "a.docx") == broken);
}

cases! { unusable_pointer_in_cat_file:
    other_hash => ("other_hash"),
    tree_absent => ("tree_absent"),
    newer_major => ("newer_major"),
}

/// CRLF line ends, no final newline, and a newer minor version with a line
/// this build does not know: the document checks out, nothing is reported.
fn pointer_variant_checks_out(case: &str, single: bool) {
    let (scenario, p) = two();
    if single {
        scenario.single_filter();
    }
    let original = p.read("a.docx");
    let text = String::from_utf8(p.pointer_text("HEAD", "a.docx")).unwrap();
    let text = match case {
        "crlf" => text.replace('\n', "\r\n").into_bytes(),
        "no_final_newline" => text.trim_end().as_bytes().to_vec(),
        "newer_minor" => [&rewrite_pointer(text.as_bytes(), &[("VERSION", Some("1.9"))])[..], b"FUTURE x\n"].concat(),
        _ => panic!("no such case: {case}"),
    };
    p.commit_pointer("a.docx", text);
    let said = check_out_again(&p, &["a.docx"]).stderr();
    assert!(!said.contains("could not be rebuilt"), "{said}");
    assert!(p.read("a.docx") == original);
    checks::status_clean(&p);
}

each_filter! { pointer_variant_checks_out: crlf no_final_newline newer_minor }

/// A pushed pointer whose rebuild does not match its HASH: a new clone
/// finishes, reports the document and writes the other one, and `git zippy
/// checkout` fails instead of claiming success.
#[test]
fn broken_pointer_on_the_origin_does_not_break_a_clone() {
    let (scenario, p) = two();
    commit_broken(&p, "other_hash");
    p.push();
    let out = scenario.at(scenario.client_dir()).run(&["clone", "-q", &scenario.url, "late"]);
    checks::no_crash(&out);
    assert!(out.stderr().contains("a.docx") && out.stderr().contains("does not match"), "{out}");
    let late = scenario.client_at(scenario.client_dir().join("late"));
    checks::holds_pointer_text(&late, "a.docx");
    assert!(late.read("b.docx") == p.read("b.docx"));
    let again = late.try_run(&["zippy", "checkout"]);
    checks::no_crash(&again);
    assert!(again.code == 1 && again.stdout().contains("restored 0 of 1"), "{again}");
    checks::holds_pointer_text(&late, "a.docx");
}

/// A commit whose pointer names a missing parts tree cannot be pushed, even
/// with a fix on top; the push names the document. Without that commit the
/// document can be pushed and checks out everywhere.
#[test]
fn repair_by_committing_the_document_again() {
    let (scenario, p) = two();
    let good = p.head();
    let original = p.read("a.docx");
    commit_broken(&p, "tree_absent");
    p.run(&["checkout", &good, "--", "a.docx"]);
    assert!(p.read("a.docx") == original);
    p.commit("restore a.docx");
    checks::verify(&p, &["HEAD"]);
    let said = p.push_rejected(&["main"]).stderr();
    assert!(said.contains("a.docx") && said.contains("not pushing"), "{said}");
    checks::on_origin_at(&scenario, "main", &good);

    p.run(&["reset", "-q", "--soft", "HEAD~2"]); // drop both commits, keep the files
    p.edit_and_commit("a.docx", "the edit, without the broken pointer");
    checks::verify(&p, &["HEAD"]);
    p.push();
    checks::fresh_clone(&scenario);
}

/// Several different failures in one command are reported together, and every
/// good document is written.
#[test]
fn switch_with_many_broken_pointers() {
    let (_scenario, p) = two();
    let text = p.pointer_text("HEAD", "a.docx");
    let original = p.read("a.docx");
    p.create_branch("broken");
    let bad = [("bad0.docx", "other_hash"), ("bad1.docx", "newer_major"), ("bad2.docx", "tree_absent")];
    for (path, case) in bad {
        p.stage_blob(path, broken(case, &text, &p).0);
    }
    p.commit("three broken pointers");
    p.checkout("main");
    let out = p.run(&["switch", "-q", "broken"]);
    checks::no_crash(&out);
    assert_eq!(p.current_branch(), "broken");
    for (path, _) in bad {
        checks::holds_pointer_text(&p, path);
        assert!(out.stderr().contains(path), "{out}");
    }
    assert!(p.read("a.docx") == original);
    checks::status_clean(&p);
}

/// A pointer that names its profile (written before the format was final) is
/// not read. Checkout and verify say how to rewrite it, and that way works.
fn pointer_of_another_format_says_how_to_rewrite_it(single: bool) {
    let advice = "git add --renormalize";
    let (scenario, p) = two();
    if single {
        scenario.single_filter();
    }
    let original = p.read("a.docx");
    let good = p.pointer_text("HEAD", "a.docx");
    commit_broken(&p, "profile_name");
    let said = check_out_again(&p, &["a.docx"]).stderr();
    assert!(said.contains(OTHER_FORMAT), "{said}");
    assert_eq!(said.matches(advice).count(), 1, "{said}");
    let report = p.try_run(&["zippy", "verify", "HEAD"]);
    let said = report.stdout();
    assert!(report.code == 1 && said.contains("UNREADABLE POINTER  a.docx"), "{report}");
    assert!(said.contains(OTHER_FORMAT) && said.contains(advice), "{said}");
    // as advised
    p.write("a.docx", &original);
    p.run(&["add", "--renormalize", "--", "a.docx"]);
    assert!(is_pointer(&good) && p.index_blob("a.docx") == good);
    p.commit("pointer rewritten");
    let said = p.run(&["zippy", "verify", "HEAD"]).stdout();
    assert!(!said.contains("UNREADABLE") && !said.contains("renormalize"), "{said}");
    check_out_again(&p, &["a.docx"]);
    assert!(p.read("a.docx") == original);
}

cases! { pointer_of_another_format_says_how_to_rewrite_it: long_running => (false), one_per_document => (true) }

/// A pointer that reads well and describes what cannot be: said, and the
/// pointer text comes out.
#[test]
fn pointer_that_cannot_be_rebuilt() {
    let (_scenario, p) = two();
    let refuses = |path: &str, from: &str, to: &str, reason: &str| {
        let text = String::from_utf8(p.index_blob(path)).unwrap();
        assert!(text.contains(from), "{from} is not in {text}");
        crate::robustness::smudge_refuses(&p, text.replacen(from, to, 1).as_bytes(), reason);
    };
    p.write("odd.docx", documents::structure("unmodellable_part").0);
    p.write("stored.docx", documents::structure("not_a_zip").0);
    let entries =
        zip::raw_zip(&documents::base_entries(zip::Deflate { level: 2, memlevel: 3, wbits: -12, ..zip::DEFLATE }));
    p.write("deduced.docx", entries);
    p.run(&["add", "."]);
    // LFS content of 5 TB, more than a document may need
    let tree = p.pointer("HEAD", "a.docx")["TREE"].clone();
    let huge =
        format!("version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize 5000000000000\n", "1".repeat(64));
    let huge = p.hash_object(huge);
    let huge = p.tree_with(&tree, "word/document.xml", |name| container::blob_line(&huge, name));
    refuses("a.docx", &tree, &huge, "the most a document can need");
    let text = String::from_utf8(p.index_blob("deduced.docx")).unwrap();
    let model = text.split_whitespace().find(|w| w.starts_with("deflate=")).unwrap();
    refuses("deduced.docx", &format!(" {model}"), "", "nothing says how it was compressed");
    // a bzip2 part without the settings that wrote it
    p.write("bzip2.docx", documents::structure("bzip2").0);
    p.run(&["add", "bzip2.docx"]);
    let text = String::from_utf8(p.index_blob("bzip2.docx")).unwrap();
    let codec = text.split_whitespace().find(|w| w.starts_with("codec=")).unwrap();
    refuses("bzip2.docx", &format!(" {codec}"), "", "Unsupported method 12");
    // a part preflate describes: by another version of it, and damaged
    p.write("fallback.docx", p.read("deduced.docx"));
    p.cmd(&["add", "fallback.docx"]).env("ZIPPY_DEDUCE", "0").run().check();
    refuses(
        "fallback.docx",
        "FALLBACK preflate-rs/",
        "FALLBACK preflate-rs/0.",
        "use a git-zippy build with preflate-rs/0.",
    );
    let text = String::from_utf8(p.index_blob("fallback.docx")).unwrap();
    let corrections = text.split_whitespace().find(|w| w.starts_with("preflate=")).unwrap();
    for size in [40, 4000] {
        refuses(
            "fallback.docx",
            corrections,
            &format!("preflate={}", "QUFB".repeat(size)),
            "preflate could not recreate",
        );
    }
}
