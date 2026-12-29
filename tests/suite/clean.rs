//! The clean filter on documents that did not change: when the bytes are the
//! ones the index's pointer describes, clean returns that pointer instead of
//! unpacking the document again, as long as the parts would still be split
//! between git and LFS the same way. `ZIPPY_FULL_CLEAN=1` forces the full clean.

use crate::framework::*;

/// Stage a document with a pointer that stores it whole, built by hand. A full
/// clean would describe it with a profile. Returns the pointer.
fn stage_original_pointer(p: &Client, path: &str, data: &[u8]) -> Vec<u8> {
    p.write(path, data);
    let inner = p.mktree(format!("100644 blob {}\toriginal\n", p.hash_object(data)));
    let tree = p.mktree(format!("040000 tree {inner}\t.zippy\n"));
    let other = String::from_utf8(p.index_blob(&p.documents("HEAD")[0])).unwrap();
    let notice = other.lines().next().unwrap();
    let text = format!("{notice}\nVERSION 1.0\nTREE {tree}\nHASH {}\nPROFILE original\n", sha256(data));
    p.stage_blob(path, &text);
    text.into_bytes()
}

#[test]
fn unchanged_document_keeps_its_pointer() {
    let (scenario, p) = pushed(Pushed { lfs: Lfs::No, ..Pushed::docs(&[("a.docx", "text")]) });
    let data = scenario.register(document("docx").text(20, 41));
    let text = stage_original_pointer(&p, "b.docx", &data);
    p.commit("b.docx with a hand-made pointer");

    // the index has no stat data for b.docx, so status cleans it again
    checks::status_clean(&p);
    p.run(&["add", "--renormalize", "--", "b.docx"]);
    assert!(p.index_blob("b.docx") == text);
    p.touch_documents();
    checks::status_clean(&p);
    p.push();
    checks::fresh_clone(&scenario);

    p.cmd(&["add", "--renormalize", "--", "b.docx"]).env("ZIPPY_FULL_CLEAN", "1").run().check();
    assert_ne!(p.pointer(":0", "b.docx")["PROFILE"], "original");
    p.commit("full clean");
    p.push();
    checks::fresh_clone(&scenario);
}

/// Changing zippy-lfs and adding again moves the image into or out of LFS: the
/// old pointer describes the same bytes, but no longer the right split.
fn lfs_change_splits_the_parts_again(before: Lfs, after: Lfs, to_lfs: bool) {
    let (scenario, p) = pushed(Pushed { lfs: before, ..Pushed::default() });
    let old = p.pointer("HEAD", "a.docx")["TREE"].clone();
    p.track_as(&["*.docx"], after);
    p.run(&["add", "--renormalize", "."]);
    p.commit("change zippy-lfs");
    let new = p.pointer("HEAD", "a.docx")["TREE"].clone();
    assert_ne!(old, new);
    let image = p.pointer_text(&new, "word/media/image1.png");
    assert_eq!(image.starts_with(b"version https://git-lfs.github.com/spec/v1"), to_lfs);
    checks::status_clean(&p);
    p.push();
    checks::fresh_clone(&scenario);
}

cases! { lfs_change_splits_the_parts_again:
    git_to_lfs => (Lfs::No, Lfs::Images, true),
    lfs_to_git => (Lfs::Images, Lfs::No, false),
}

/// Two compressors in one document, one of which ends its blocks early: each
/// part gets the profile that writes it, and the places of the cuts.
#[test]
fn each_part_has_its_own_profile() {
    use crate::framework::zip::{DEFLATE, DEFLATED, Deflate, Entry, raw_zip};
    let (_scenario, p) = pushed(Pushed::docs(&[("a.docx", "small")]));
    let mut x = 1u32;
    let mut word = |_| {
        x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        format!("<w:t>word{} text</w:t>", (x >> 16) % 300).into_bytes()
    };
    let text: Vec<u8> = (0..8000).flat_map(&mut word).collect();
    let cut = Deflate { flush_every: 130_000, flush: libz_sys::Z_BLOCK, ..DEFLATE };
    let other = Deflate { level: 9, memlevel: 9, ..DEFLATE };
    let parts = [("cut.xml", cut), ("other.xml", other)];
    let data = raw_zip(&parts.map(|(name, how)| Entry::new(name, 0, DEFLATED, how.run(&text), &text)));
    let pointer = crate::robustness::add_and_check_out(&p, "two.docx", data);
    assert!(pointer.contains(" breaks=130000") && pointer.contains(" profile="), "{pointer}");
}

/// The same document cleaned twice before a commit is protected once.
#[test]
fn cleaned_twice_before_a_commit() {
    let (_scenario, p) = pushed(Pushed::docs(&[("a.docx", "small")]));
    let data = document("docx").text(3, 9).bytes();
    let clean = || p.cmd(&["zippy", "clean", "b.docx"]).input(&data).run().check().out;
    let pointer = clean();
    let staged = p.rev_parse(crate::local_ref::STAGED);
    std::thread::sleep(std::time::Duration::from_millis(1100)); // a commit made again would have another time
    assert!(staged.is_some() && clean() == pointer && p.rev_parse(crate::local_ref::STAGED) == staged);
}
