//! The documents that are measured. Generated, so that everybody has the same
//! ones; sizes, number of parts and who wrote them follow a large real
//! collection. `ZIPPY_CORPUS` takes your own instead.

use std::path::{Path, PathBuf};

use crate::framework::document;
use crate::framework::documents::{Document, text};
use crate::framework::zip::{DEFLATE, DEFLATED, Deflate, Entry, raw_zip};

/// Name in the repository, and content.
pub type File = (String, Vec<u8>);

/// Desktop Word, `msword` in src/compression/profiles.json: a full flush after every piece it writes, the last too.
const WORD: Deflate = Deflate { memlevel: 7, tune: Some([8, 4, 258, 32]), flush_every: 30_000, tail: "F", ..DEFLATE };
/// Parts `SharePoint` rewrote, and parts it added.
const SHAREPOINT: Deflate = Deflate { memlevel: 9, tail: "S", ..DEFLATE };
const SHAREPOINT_ADDED: Deflate = Deflate { level: 1, memlevel: 9, tail: "S", ..DEFLATE };
const INFOZIP_9: Deflate = Deflate { level: 9, memlevel: 9, ..DEFLATE };

/// Text of ten documents in a row, in kB; every fiftieth has `LONG`.
const SIZES: [usize; 10] = [14, 40, 20, 138, 25, 56, 17, 400, 32, 90];
const LONG: usize = 1300;

/// What a document holds next to its text, in kB. Documents made from one
/// template share these parts.
const PARTS: [(&str, usize); 14] = [
    ("word/theme/theme1.xml", 8),
    ("word/settings.xml", 6),
    ("word/fontTable.xml", 2),
    ("word/webSettings.xml", 1),
    ("word/numbering.xml", 25),
    ("word/footnotes.xml", 2),
    ("word/endnotes.xml", 2),
    ("word/header1.xml", 3),
    ("word/header2.xml", 3),
    ("word/footer1.xml", 3),
    ("word/footer2.xml", 3),
    ("docProps/app.xml", 1),
    ("customXml/item1.xml", 1),
    ("customXml/item2.xml", 2),
];
const TEMPLATES: usize = 4;

fn xml(seed: u64, kb: usize) -> Vec<u8> {
    let lines: String = (0..kb as u64 * 8).map(|i| format!("<w:p w:id=\"{i}\">{}</w:p>", text(seed + i, 18))).collect();
    format!("<w:part>{lines}</w:part>").into_bytes()
}

/// The parts of every template, made once.
fn templates() -> Vec<Vec<File>> {
    let part = |t: usize, p: usize| (PARTS[p].0.to_string(), xml((t * 100 + p) as u64 * 10_000, PARTS[p].1));
    (0..TEMPLATES).map(|t| (0..PARTS.len()).map(|p| part(t, p)).collect()).collect()
}

/// `count` ordinary documents: of a hundred, 85 by desktop Word, 8 changed by
/// `SharePoint`, 5 by a program that uses plain zlib and 2 by zip -9.
pub fn ordinary(count: usize) -> Vec<File> {
    let templates = templates();
    let one = |i: usize| {
        let kb = if i % 50 == 49 { LONG } else { SIZES[i % 10] };
        let mut made = document("docx").text(kb * 9 / 2, i as u64 + 1).styles(45_000);
        if i % 25 == 24 {
            made = made.images(1, 40_000, i as u64);
        }
        let mut parts: Vec<File> = made.parts().into_iter().map(|(name, data, _)| (name, data)).collect();
        parts.extend(templates[i % TEMPLATES].iter().cloned());
        // 37 and 100 have no common divisor, so the kinds are mixed
        let kind = i * 37 % 100;
        let entries: Vec<Entry> = parts
            .iter()
            .map(|(name, data)| {
                let how = match kind {
                    0..85 => WORD,
                    85..93 if name.starts_with("customXml/") => SHAREPOINT_ADDED,
                    85..93 => SHAREPOINT,
                    93..98 => DEFLATE,
                    _ => INFOZIP_9,
                };
                Entry::new(name, 0, DEFLATED, how.run(data), data)
            })
            .collect();
        (format!("documents/{:02}/{i:05}.docx", i % 20), raw_zip(&entries))
    };
    (0..count).map(one).collect()
}

/// Compressed with settings no profile has: clean has to search for them. The
/// last one is by a compressor the search does not know, so preflate describes it.
pub fn unknown() -> Vec<File> {
    let parts = document("docx").text(150, 7).parts();
    let hows = [
        Deflate { level: 2, memlevel: 3, wbits: -12, ..DEFLATE },
        Deflate { memlevel: 7, strategy: 2, ..DEFLATE },
        Deflate { level: 3, memlevel: 5, tail: "PS", ..DEFLATE },
        Deflate { level: 4, memlevel: 6, wbits: -14, flush_every: 700, ..DEFLATE },
        Deflate { level: 7, memlevel: 9, flush_every: 900, flush: libz_sys::Z_SYNC_FLUSH, ..DEFLATE },
        Deflate { level: 8, memlevel: 4, wbits: -13, ..DEFLATE },
        Deflate { tune: Some([5, 7, 90, 21]), ..DEFLATE },
    ];
    let document = |how: Deflate| {
        raw_zip(&parts.iter().map(|(n, d, _)| Entry::new(n, 0, DEFLATED, how.run(d), d)).collect::<Vec<_>>())
    };
    (0..).zip(hows).map(|(i, how)| (format!("unknown/{i}.docx"), document(how))).collect()
}

/// Documents that are edited one by one.
pub fn edited(count: usize) -> Vec<(String, Document)> {
    let one = |i| (format!("edited/{i}.docx"), document("docx").text(150, 900 + i as u64).styles(45_000));
    (0..count).map(one).collect()
}

/// At most `count` documents of the folder, spread evenly over it. Their names
/// are not kept: nothing that is printed or saved can show them.
pub fn from_folder(folder: &Path, count: usize) -> Vec<File> {
    fn find(folder: &Path, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(folder).unwrap().map(Result::unwrap) {
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                find(&path, found);
            } else if path
                .extension()
                .is_some_and(|e| ["docx", "odt", "epub"].iter().any(|k| e.eq_ignore_ascii_case(k)))
            {
                found.push(path);
            }
        }
    }
    let mut all = Vec::new();
    find(folder, &mut all);
    all.sort();
    let taken = count.min(all.len());
    let one = |i: usize| {
        let path = &all[i * all.len() / taken];
        let kind = path.extension().unwrap().to_str().unwrap().to_lowercase();
        (format!("documents/{:02}/{i:05}.{kind}", i % 20), std::fs::read(path).unwrap())
    };
    (0..taken).map(one).collect()
}
