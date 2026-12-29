//! Part names a Windows file system cannot hold. Parts never touch the file
//! system: clean and smudge work in memory, and the names live in git trees.
//! So such a document is stored and rebuilt the same way on every system, and
//! gets the same pointer everywhere.

use crate::framework::git::words;
use crate::framework::zip::{Entry, raw_zip};
use crate::framework::*;

/// sha256 of the pointer made on Linux; Windows has to write the same.
const POINTER: &str = "23e844ae93c042280f639e50999c8f10e81a6d19e808d8a348c806f76960d62b";

#[test]
fn part_names_windows_cannot_hold() {
    let long = format!("word/{}.xml", "n".repeat(240));
    let names = [
        "word/what?.xml",
        "word/star*.xml",
        "word/lt<gt>.xml",
        "word/quote\".xml",
        "word/pipe|.xml",
        "word/CON",
        "word/nul.xml",
        "word/AUX.txt",
        "word/trailing dot.",
        "word/trailing space ",
        "word/Case.xml",
        "word/case.xml",
        "word/CASE.XML",
        "Word/case.xml",
        &long,
    ];
    let mut entries = documents::base_entries(zip::DEFLATE);
    for (i, name) in names.iter().enumerate() {
        entries.push(Entry::deflated(name, format!("<x n='{i}'/>").repeat(40).as_bytes()));
    }
    let (scenario, p) = pushed(Pushed { lfs: Lfs::No, ..Pushed::docs(&[("a.docx", "text")]) });
    let data = p.add_document("names.docx", raw_zip(&entries));
    p.commit("names");
    let text = p.pointer_text("HEAD", "names.docx");
    let said = String::from_utf8(text.clone()).unwrap();
    assert!(!words(&said).iter().any(|w| w == "original" || w.starts_with("part=")), "{said}");
    let listed = p.git(&["ls-tree", "-r", "--name-only", "-z", &p.pointer("HEAD", "names.docx")["TREE"]]);
    let listed: Vec<&str> = listed.split('\0').collect();
    assert!(names.iter().all(|n| listed.contains(n)), "each part is a path under its own name: {listed:?}");
    assert_eq!(sha256(&text), POINTER);
    p.remove("names.docx");
    p.run(&["checkout", "--", "names.docx"]);
    assert!(p.read("names.docx") == data);
    p.touch_documents();
    checks::status_clean(&p);
    p.push();
    checks::fresh_clone(&scenario);
    checks::verify(&p, &["HEAD"]);
}
