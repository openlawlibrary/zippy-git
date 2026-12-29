//! Clean on input it cannot, or must not, turn into a pointer, and `git add`
//! when the filter cannot run. A failure fails `git add` with a message and
//! stages nothing, and never crashes. Damaged zips are no failure: they are
//! stored so that they check out byte-identical.

use std::sync::LazyLock;

use crate::framework::git::is_pointer;
use crate::framework::zip::{Part, Writer, zip};
use crate::framework::*;

static BASE: LazyLock<Vec<u8>> = LazyLock::new(|| document("docx").text(20, 60).bytes());

fn end_record() -> usize {
    BASE.windows(4).rposition(|w| w == b"PK\x05\x06").unwrap()
}

/// BASE with other bytes at some place in its end record.
fn with(at: usize, bytes: &[u8]) -> Vec<u8> {
    let mut data = BASE.clone();
    let at = end_record() + at;
    data[at..at + bytes.len()].copy_from_slice(bytes);
    data
}

fn with_empty_part() -> Vec<u8> {
    let parts = document("docx").text(20, 60).parts();
    let mut all: Vec<(&str, &[u8])> = parts.iter().map(|(n, d, _)| (n.as_str(), d.as_slice())).collect();
    all.push(("word/empty.xml", b""));
    zip(&all)
}

/// Added without error, every clone gets exactly these bytes, and cleaning
/// them again gives the same pointer.
fn damaged_zip_checks_out_as_it_was(data: Vec<u8>) {
    let (scenario, p) = pushed(Pushed { lfs: Lfs::No, ..Pushed::doc("d.docx", data) });
    assert_eq!(checks::worktree(&p), 1);
    p.touch_documents();
    checks::status_clean(&p);
    let fresh = checks::fresh_clone(&scenario);
    assert!(fresh.read("d.docx") == p.read("d.docx"));
}

cases! { damaged_zip_checks_out_as_it_was:
    first_half => (BASE[..BASE.len() / 2].to_vec()),
    no_end_record => (BASE[..BASE.len() - 10].to_vec()),
    local_header_only => ([b"PK\x03\x04", &[0; 26][..], b"junk"].concat()),
    end_record_only => (Writer::default().write(&[] as &[Part])),
    directory_offset_past_the_end => (with(16, &0xFFFF_FFF0u32.to_le_bytes())),
    directory_offset_zero => (with(16, &[0; 4])),
    entry_count_too_high => (with(8, &[0xF4, 1, 0xF4, 1])),
    two_end_records => ([&BASE[..], &BASE[end_record()..]].concat()),
    empty_part => (with_empty_part()),
    text_that_starts_with_pk => (b"PK is how this text file starts\n".to_vec()),
    nul_bytes => (vec![0; 4096]),
}

/// The same path holds a document, a text file, an empty file and a document
/// again: every version checks out as written.
#[test]
fn document_becomes_something_else_and_back() {
    let (scenario, p) = pushed(Pushed::default());
    p.add_document("a.docx", b"saved as text by mistake\n".to_vec());
    p.commit("text");
    p.add_document("a.docx", Vec::new());
    p.commit("empty");
    p.add_document("a.docx", document("docx").text(20, 61));
    p.commit("a document again");
    p.push();
    let fresh = checks::fresh_clone(&scenario);
    assert_eq!(checks::all_versions(&fresh, &["origin/main"]), 4);
}

/// Pointer text copied to another path is refused, with the file's name and
/// how to restore it; nothing is staged.
#[test]
fn pointer_text_at_a_new_path_is_refused() {
    let (_scenario, p) = pushed(Pushed::default());
    p.write("copy.docx", p.pointer_text("HEAD", "a.docx"));
    let out = p.try_run(&["add", "copy.docx"]);
    checks::no_crash(&out);
    let said = out.stderr();
    assert!(!out.ok() && said.contains("copy.docx") && said.contains("pointer text"), "{out}");
    assert!(!p.git(&["ls-files"]).contains("copy.docx"));
}

/// A file that starts like a pointer and is not the one in the index is
/// refused, not stored as a broken pointer.
fn text_that_looks_like_a_pointer_is_refused(content: &[u8]) {
    let (_scenario, p) = pushed(Pushed::default());
    let before = p.git(&["rev-parse", ":a.docx"]);
    p.write("a.docx", content);
    let out = p.try_run(&["add", "a.docx"]);
    checks::no_crash(&out);
    assert!(!out.ok() && out.stderr().contains("a.docx"), "{out}");
    assert_eq!(p.git(&["rev-parse", ":a.docx"]), before);
}

cases! { text_that_looks_like_a_pointer_is_refused:
    first_word_only => (b"ZIPPY-POINTER"),
    a_note => (b"ZIPPY-POINTER but this is a note, not a pointer\n"),
    binary => (&[b"ZIPPY-POINTER".to_vec(), (0..=255).collect::<Vec<u8>>().repeat(10)].concat()),
}

/// The object store cannot be written (permissions, a full disk): `git add`
/// fails with the reason and the index keeps the previous pointer; once it can
/// be written again the same add succeeds.
#[cfg(unix)]
#[test]
fn unwritable_object_store() {
    use std::os::unix::fs::PermissionsExt;
    fn chmod(dir: &std::path::Path, mode: u32) {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        for e in std::fs::read_dir(dir).unwrap().flatten().filter(|e| e.path().is_dir()) {
            chmod(&e.path(), mode);
        }
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    if unsafe { libc::geteuid() } == 0 {
        println!("not tested: root can write everywhere");
        return;
    }
    let (scenario, p) = pushed(Pushed::default());
    let new = scenario.register(p.document("a.docx").made().edit_text(7));
    p.write("a.docx", &new);
    let before = p.git(&["rev-parse", ":a.docx"]);
    let objects = p.path.join(".git/objects");
    chmod(&objects, 0o555);
    let out = p.try_run(&["add", "a.docx"]);
    chmod(&objects, 0o755);
    checks::no_crash(&out);
    let said = out.stderr();
    assert!(!out.ok() && said.contains("a.docx") && said.to_lowercase().contains("permission"), "{out}");
    assert_eq!(p.git(&["rev-parse", ":a.docx"]), before);
    p.stage("a.docx", &new);
    p.commit("after fixing permissions");
    p.push();
    checks::fresh_clone(&scenario);
}

/// The configured program is gone: `git add` stages nothing, and a checkout
/// fails instead of writing pointer text or something else as the document.
/// Restoring the configuration restores everything.
#[test]
fn filter_program_missing() {
    let (scenario, p) = pushed(Pushed::default());
    let original = p.read("a.docx");
    p.write("a.docx", scenario.register(p.document("a.docx").made().edit_text(8)));
    let before = p.git(&["rev-parse", ":a.docx"]);
    for (key, command) in [("process", "filter-process"), ("clean", "clean %f"), ("smudge", "smudge %f")] {
        p.run(&["config", &format!("filter.zippy.{key}"), &format!("/no/such/dir/git-zippy {command}")]);
    }
    assert!(!p.try_run(&["add", "a.docx"]).ok());
    assert_eq!(p.git(&["rev-parse", ":a.docx"]), before);

    p.remove("a.docx");
    assert!(!p.try_run(&["checkout", "--", "a.docx"]).ok());
    assert!(!p.exists("a.docx") || p.read("a.docx").is_empty(), "a wrong document was written");

    for key in ["process", "clean", "smudge"] {
        p.run(&["config", "--unset", &format!("filter.zippy.{key}")]);
    }
    p.run(&["checkout", "--", "a.docx"]);
    assert!(p.read("a.docx") == original);
    checks::worktree(&p);
}

/// `git add` and `git zippy checkout` from a folder, with paths relative to it.
#[test]
fn relative_paths_in_a_folder() {
    let (scenario, p) = pushed(Pushed::default());
    p.add_document("sub/dir/d.docx", "small");
    p.commit("sub");
    let sub = scenario.at(p.path.join("sub"));
    let data = scenario.register(document("docx").text(20, 77));
    p.write("sub/dir/d.docx", &data);
    sub.run(&["add", "dir/d.docx"]);
    assert_eq!(p.pointer(":0", "sub/dir/d.docx")["HASH"], sha256(&data));
    p.commit("edit from a folder");
    let pointer = p.pointer_text("HEAD", "sub/dir/d.docx");
    assert!(is_pointer(&pointer));
    p.write("sub/dir/d.docx", pointer);
    let said = sub.run(&["zippy", "checkout", "dir/d.docx"]).stdout();
    assert!(said.contains("restored 1 of 1"), "{said}");
    assert!(p.read("sub/dir/d.docx") == data);
    checks::worktree(&p);
}
