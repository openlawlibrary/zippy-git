//! Test documents, generated: the repository is public, so no real ones
//! (those come in through ZIPPY_CORPUS). A Document is a value: the same
//! fields give the same bytes on every run and every system, and an edit
//! returns a new Document.

use std::sync::Arc;

use super::random::Random;
use super::zip::{self, DEFLATE, DEFLATED, Deflate, Entry, Odd, Part, STORED, Writer};

const WORDS: &str = "the of and to in district neighborhood housing plan policy land use section \
    shall may public council zoning permit board hearing notice";

pub const KINDS: [&str; 3] = ["docx", "odt", "epub"];

pub fn text(seed: u64, words: usize) -> String {
    let all: Vec<&str> = WORDS.split_whitespace().collect();
    let mut random = Random::new(seed);
    let s = (0..words).map(|_| *random.choice(&all)).collect::<Vec<_>>().join(" ");
    s[..1].to_uppercase() + &s[1..] + "."
}

/// A valid PNG of about `size` bytes of random (incompressible) pixels.
pub fn png(seed: u64, size: usize) -> Vec<u8> {
    let width = 256;
    let height = (size / (width * 3)).max(1);
    let mut random = Random::new(seed);
    let mut raw = Vec::new();
    for _ in 0..height {
        raw.push(0);
        raw.extend(random.bytes(width * 3));
    }
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |kind: &[u8], data: &[u8]| {
        let body = [kind, data].concat();
        out.extend((data.len() as u32).to_be_bytes());
        out.extend(&body);
        out.extend(zip::crc32(&body).to_be_bytes());
    };
    let size = [(width as u32).to_be_bytes(), (height as u32).to_be_bytes()].concat();
    chunk(b"IHDR", &[&size[..], &[8, 2, 0, 0, 0]].concat());
    chunk(b"IDAT", &Deflate { wbits: 15, ..DEFLATE }.run(&raw));
    chunk(b"IEND", b"");
    out
}

/// Who wrote the document: the compressor settings of its parts.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Producer {
    /// Python's zipfile, deflate level 6 (the python-docx profile).
    Zipfile,
    /// Deflate level 9: no exact profile, so the fallback is used.
    Zipfile9,
    Stored,
}

#[derive(Clone, PartialEq)]
pub struct Document {
    pub kind: String,
    pub paragraphs: Vec<String>,
    /// (name, png)
    pub images: Vec<(String, Arc<Vec<u8>>)>,
    pub producer: Producer,
    /// About the size of a large part that edits do not change.
    pub styles_size: usize,
}

type Parts = Vec<(String, Vec<u8>, bool)>;

/// A document of `kind` (docx, odt, epub) with 20 paragraphs.
pub fn document(kind: &str) -> Document {
    Document {
        kind: kind.into(),
        paragraphs: Vec::new(),
        images: Vec::new(),
        producer: Producer::Zipfile,
        styles_size: 4000,
    }
    .text(20, 0)
}

impl Document {
    /// Replace the text by `paragraphs` paragraphs drawn from `seed`.
    pub fn text(mut self, paragraphs: usize, seed: u64) -> Self {
        self.paragraphs = (0..paragraphs as u64).map(|i| text(seed * 1000 + i, 30)).collect();
        self
    }

    pub fn images(mut self, count: usize, size: usize, seed: u64) -> Self {
        for i in 0..count as u64 {
            self = self.add_image(seed * 1000 + 500 + i, size);
        }
        self
    }

    pub fn producer(mut self, producer: Producer) -> Self {
        self.producer = producer;
        self
    }

    pub fn styles(mut self, size: usize) -> Self {
        self.styles_size = size;
        self
    }

    /// A one-character edit: one letter changes case. Successive n give
    /// different documents.
    pub fn edit_text(&self, n: usize) -> Self {
        let mut new = self.clone();
        let count = new.paragraphs.len();
        let p = &mut new.paragraphs[n % count];
        let letters: Vec<usize> = p.char_indices().filter(|(_, c)| c.is_ascii_alphabetic()).map(|(i, _)| i).collect();
        let j = letters[(n / count) % letters.len()];
        let c = p.as_bytes()[j] as char;
        let swapped = if c.is_ascii_uppercase() { c.to_ascii_lowercase() } else { c.to_ascii_uppercase() };
        p.replace_range(j..j + 1, &swapped.to_string());
        new
    }

    pub fn add_paragraph(&self, seed: u64) -> Self {
        let mut new = self.clone();
        new.paragraphs.push(text(seed, 30));
        new
    }

    pub fn add_image(&self, seed: u64, size: usize) -> Self {
        let mut new = self.clone();
        new.images.push((format!("image{}.png", self.images.len() + 1), Arc::new(png(seed, size))));
        new
    }

    pub fn bytes(&self) -> Vec<u8> {
        let parts = self.parts();
        let (method, level) = match self.producer {
            Producer::Zipfile => (DEFLATED, 6),
            Producer::Zipfile9 => (DEFLATED, 9),
            Producer::Stored => (STORED, 0),
        };
        let parts: Vec<Part> = parts
            .iter()
            .map(|(name, data, stored)| Part {
                name,
                data,
                method: if *stored { STORED } else { method },
                level,
                attributes: 0o644 << 16,
            })
            .collect();
        Writer::default().write(&parts)
    }

    /// (name, content, always stored) of every part.
    pub fn parts(&self) -> Parts {
        match self.kind.as_str() {
            "odt" => self.odt(),
            "epub" => self.epub(),
            _ => self.docx(),
        }
    }

    fn styles_part(&self) -> Vec<u8> {
        let all: String = (0..self.styles_size / 60)
            .map(|i| format!("<style id=\"s{i}\">{}</style>", text(1000 + i as u64, 8)))
            .collect();
        format!("<styles>{all}</styles>").into_bytes()
    }

    fn body(&self, before: &str, after: &str) -> String {
        self.paragraphs.iter().map(|p| format!("{before}{p}{after}")).collect()
    }

    fn with_images(&self, parts: Vec<(&str, Vec<u8>, bool)>, folder: &str) -> Parts {
        parts
            .into_iter()
            .map(|(n, d, s)| (n.to_string(), d, s))
            .chain(self.images.iter().map(|(n, d)| (format!("{folder}/{n}"), d.to_vec(), false)))
            .collect()
    }

    fn docx(&self) -> Parts {
        const W: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
        const R: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
        const P: &str = "http://schemas.openxmlformats.org/package/2006";
        const XML: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>";
        let body = self.body("<w:p><w:r><w:t>", "</w:t></w:r></w:p>");
        let doc = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
             <w:document xmlns:w=\"{W}\" xmlns:r=\"{R}\"><w:body>{body}</w:body></w:document>"
        );
        let images: String = (1..)
            .zip(&self.images)
            .map(|(i, (n, _))| format!("<Relationship Id=\"rIdImg{i}\" Type=\"{R}/image\" Target=\"media/{n}\"/>"))
            .collect();
        let doc_rels = format!(
            "{XML}<Relationships xmlns=\"{P}/relationships\"><Relationship Id=\"rId1\" \
             Type=\"{R}/styles\" Target=\"styles.xml\"/>{images}</Relationships>"
        );
        let types = format!(
            "{XML}<Types xmlns=\"{P}/content-types\"><Default Extension=\"rels\" \
             ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
             <Default Extension=\"xml\" ContentType=\"application/xml\"/>\
             <Default Extension=\"png\" ContentType=\"image/png\"/>\
             <Override PartName=\"/word/document.xml\" ContentType=\"application/\
             vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/></Types>"
        );
        let rels = format!(
            "{XML}<Relationships xmlns=\"{P}/relationships\"><Relationship Id=\"rId1\" \
             Type=\"{R}/officeDocument\" Target=\"word/document.xml\"/></Relationships>"
        );
        let core = format!(
            "{XML}<cp:coreProperties xmlns:cp=\"{P}/metadata/core-properties\"><dc:title \
             xmlns:dc=\"http://purl.org/dc/elements/1.1/\">Test</dc:title></cp:coreProperties>"
        );
        self.with_images(
            vec![
                ("[Content_Types].xml", types.into(), false),
                ("_rels/.rels", rels.into(), false),
                ("word/document.xml", doc.into(), false),
                ("word/_rels/document.xml.rels", doc_rels.into(), false),
                ("word/styles.xml", self.styles_part(), false),
                ("docProps/core.xml", core.into(), false),
            ],
            "word/media",
        )
    }

    fn odt(&self) -> Parts {
        const NS: &str = "urn:oasis:names:tc:opendocument:xmlns";
        const XML: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>";
        let body = self.body("<text:p>", "</text:p>");
        let content = format!(
            "{XML}<office:document-content xmlns:office=\"{NS}:office:1.0\" xmlns:text=\"{NS}:text:1.0\">\
             <office:body><office:text>{body}</office:text></office:body></office:document-content>"
        );
        let entry = |path: &str, kind: &str| {
            format!("<manifest:file-entry manifest:full-path=\"{path}\" manifest:media-type=\"{kind}\"/>")
        };
        let images: String = self.images.iter().map(|(n, _)| entry(&format!("Pictures/{n}"), "image/png")).collect();
        let manifest = format!(
            "{XML}<manifest:manifest xmlns:manifest=\"{NS}:manifest:1.0\">{}{}{images}</manifest:manifest>",
            entry("/", "application/vnd.oasis.opendocument.text"),
            entry("content.xml", "text/xml"),
        );
        self.with_images(
            vec![
                ("mimetype", b"application/vnd.oasis.opendocument.text".to_vec(), true),
                ("content.xml", content.into(), false),
                ("styles.xml", self.styles_part(), false),
                ("meta.xml", b"<office:document-meta/>".to_vec(), false),
                ("META-INF/manifest.xml", manifest.into(), false),
            ],
            "Pictures",
        )
    }

    fn epub(&self) -> Parts {
        let body = self.body("<p>", "</p>");
        let chapter = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><html xmlns=\"http://www.w3.org/1999/xhtml\">\
             <head><title>Test</title></head><body>{body}</body></html>"
        );
        let container = "<?xml version=\"1.0\"?><container version=\"1.0\" \
             xmlns=\"urn:oasis:names:tc:opendocument:xmlns:container\"><rootfiles><rootfile \
             full-path=\"OEBPS/content.opf\" media-type=\"application/oebps-package+xml\"/></rootfiles></container>";
        let images: String = (1..)
            .zip(&self.images)
            .map(|(i, (n, _))| format!("<item id=\"img{i}\" href=\"images/{n}\" media-type=\"image/png\"/>"))
            .collect();
        let opf = format!(
            "<?xml version=\"1.0\"?><package xmlns=\"http://www.idpf.org/2007/opf\" version=\"3.0\"><manifest>\
             <item id=\"c1\" href=\"chapter1.xhtml\" media-type=\"application/xhtml+xml\"/>{images}</manifest>\
             <spine><itemref idref=\"c1\"/></spine></package>"
        );
        self.with_images(
            vec![
                ("mimetype", b"application/epub+zip".to_vec(), true),
                ("META-INF/container.xml", container.into(), false),
                ("OEBPS/content.opf", opf.into(), false),
                ("OEBPS/chapter1.xhtml", chapter.into(), false),
                ("OEBPS/style.css", self.styles_part(), false),
            ],
            "OEBPS/images",
        )
    }
}

/// Bytes that are not a zip, under a document name: stored whole.
pub fn not_a_zip(seed: u64, size: usize) -> Vec<u8> {
    [b"not a zip ".to_vec(), Random::new(seed).bytes(size)].concat()
}

/// What a test puts at a path: a generated document, or bytes as they are.
#[derive(Clone, PartialEq)]
pub enum Doc {
    Made(Document),
    Raw(Arc<Vec<u8>>),
}

impl Doc {
    pub fn bytes(&self) -> Vec<u8> {
        match self {
            Doc::Made(d) => d.bytes(),
            Doc::Raw(b) => b.to_vec(),
        }
    }

    #[track_caller]
    pub fn made(self) -> Document {
        match self {
            Doc::Made(d) => d,
            Doc::Raw(_) => panic!("not a document this test wrote"),
        }
    }
}

/// How a test names a document: a preset (`"with_image"`), a Document, bytes.
#[derive(Clone)]
pub enum Spec {
    Preset(&'static str),
    Doc(Doc),
}

impl From<&'static str> for Spec {
    fn from(preset: &'static str) -> Self {
        Spec::Preset(preset)
    }
}

impl From<Document> for Spec {
    fn from(d: Document) -> Self {
        Spec::Doc(Doc::Made(d))
    }
}

impl From<Vec<u8>> for Spec {
    fn from(b: Vec<u8>) -> Self {
        Spec::Doc(Doc::Raw(Arc::new(b)))
    }
}

impl From<Doc> for Spec {
    fn from(d: Doc) -> Self {
        Spec::Doc(d)
    }
}

impl Spec {
    /// The kind of a preset comes from the path's extension.
    pub fn at(self, path: &str, seed: u64) -> Doc {
        let name = match self {
            Spec::Doc(d) => return d,
            Spec::Preset(name) => name,
        };
        let kind = path.rsplit('.').next().unwrap().to_lowercase();
        let base = document(if KINDS.contains(&kind.as_str()) { &kind } else { "docx" });
        Doc::Made(match name {
            "small" => base.text(5, seed),
            "text" => base.text(40, seed),
            "with_image" => base.text(20, seed).images(1, 50_000, seed),
            // Most of it is parts an edit leaves alone (images not in LFS):
            // what a one-character edit must not send again.
            "large" => base.text(60, seed).images(4, 300_000, seed).styles(300_000),
            "zipfile-9" => base.text(20, seed).producer(Producer::Zipfile9),
            "stored" => base.text(20, seed).images(1, 50_000, seed).producer(Producer::Stored),
            other => panic!("no such preset: {other}"),
        })
    }
}

// --- zip structures: what the pointer must describe exactly, or store whole ---

/// The parts of a small document.
pub fn base_parts() -> Vec<(String, Vec<u8>)> {
    document("docx").text(10, 0).parts().into_iter().map(|(n, d, _)| (n, d)).collect()
}

/// The same as entries, deflated with `how`.
pub fn base_entries(how: Deflate) -> Vec<Entry> {
    base_parts().iter().map(|(n, d)| Entry::new(n, 0, DEFLATED, how.run(d), d)).collect()
}

pub fn base_and(extra: Vec<Entry>) -> Vec<Entry> {
    let mut all = base_entries(DEFLATE);
    all.extend(extra);
    all
}

fn base_zip(extra: &[(&str, &[u8])], method: u16, comment: &[u8]) -> Vec<u8> {
    let parts = base_parts();
    let mut all: Vec<(&str, &[u8])> = parts.iter().map(|(n, d)| (n.as_str(), d.as_slice())).collect();
    all.extend(extra);
    zip::zip_as(&all, method, comment)
}

fn written(writer: Writer, folders: &[&str]) -> Vec<u8> {
    let parts = base_parts();
    // writestr() gives entries its default attributes, open() too
    let folder = |name| Part { name, data: b"", method: STORED, level: 6, attributes: (0o40755 << 16) | 0x10 };
    let all: Vec<Part> = folders
        .iter()
        .map(|n| folder(*n))
        .chain(parts.iter().map(|(name, data)| Part {
            name,
            data,
            method: if writer.descriptors { STORED } else { DEFLATED },
            level: 6,
            attributes: 0o600 << 16,
        }))
        .collect();
    writer.write(&all)
}

/// A valid deflate stream (one stored block) with non-zero padding bits: the
/// closest model gets one byte wrong.
fn odd_padding() -> Entry {
    let d = b"hello world, stored with non-zero padding bits";
    let n = d.len() as u16;
    let comp = [&[0xF9][..], &n.to_le_bytes(), &(!n).to_le_bytes(), d].concat();
    Entry::new("word/odd.xml", 0, DEFLATED, comp, d)
}

pub fn odd_names() -> Vec<Entry> {
    ["../evil.xml", "a:b.xml", "back\\slash.xml", ".git/config", ".zippy/layout", "word/../x.xml"]
        .map(|n| Entry::deflated(n, b"<x/>"))
        .to_vec()
}

/// (the document, what its pointer must show). What is a list of:
///   pointer   unpacked, every part rebuilt by a profile or preflate
///   deduced   parts rebuilt from a deduced model (deflate=), no preflate
///   residual  a part rebuilt from its closest model plus a patch
///   layout    bytes the ENTRY lines cannot describe (ARCHIVE layout=1)
///   part      a part kept under .zippy/part/<n>: its name is no path
///   codec     a bzip2 or LZMA part rebuilt from a deduced model
///   opaque    a part that cannot be unpacked, kept as stored
///   original  the whole document at .zippy/original: not a readable zip
pub fn structure(name: &str) -> (Vec<u8>, &'static str) {
    let unknown = |how: Deflate| (zip::raw_zip(&base_entries(how)), "deduced");
    let odd = |odd: Odd| zip::odd_zip(&base_entries(DEFLATE), odd);
    let raw = |extra: Vec<Entry>| zip::raw_zip(&base_and(extra));
    match name {
        "archive_comment" => (base_zip(&[], DEFLATED, b"made by some tool"), "pointer"),
        "data_descriptors" => (written(Writer { descriptors: true, ..Default::default() }, &[]), "pointer"),
        "directory_entries" => (written(Writer::default(), &["word/", "word/media/"]), "pointer"),
        "non_ascii_part_names" => (base_zip(&[("word/media/слика ü 图.png", &png(3, 2000))], DEFLATED, b""), "pointer"),
        "level_9" => {
            let mut all = base_entries(Deflate { level: 9, ..DEFLATE });
            all.iter_mut().for_each(|e| e.flags = 2);
            (zip::raw_zip(&all), "pointer")
        }
        "unmodellable_part" => (raw(vec![odd_padding()]), "residual"),
        "empty_deflate_data" => (raw(vec![Entry::new("word/empty.xml", 0, DEFLATED, Vec::new(), b"")]), "residual"),
        "unknown_zlib_settings" => unknown(Deflate { level: 2, memlevel: 3, wbits: -12, ..DEFLATE }),
        "unknown_huffman_only" => unknown(Deflate { level: 6, memlevel: 7, strategy: 2, ..DEFLATE }),
        "unknown_partial_sync_tail" => unknown(Deflate { level: 3, memlevel: 5, tail: "PS", ..DEFLATE }),
        "unknown_full_flushes" => unknown(Deflate { level: 4, memlevel: 6, wbits: -14, flush_every: 700, ..DEFLATE }),
        "unknown_sync_flushes" => {
            unknown(Deflate { level: 7, memlevel: 9, flush_every: 900, flush: libz_sys::Z_SYNC_FLUSH, ..DEFLATE })
        }
        "zip64" => (written(Writer { zip64: true, ..Default::default() }, &[]), "layout"),
        "zip64_data_descriptors" => {
            (written(Writer { zip64: true, descriptors: true, ..Default::default() }, &[]), "layout")
        }
        "lzma" => (base_zip(&[], zip::LZMA, b""), "codec"),
        "bzip2" => (base_zip(&[], zip::BZIP2, b""), "codec"),
        "encrypted_entry" => {
            let mut all = base_entries(DEFLATE);
            all[2].flags = 1;
            all[2].comp = [(0..12).collect(), all[2].comp.clone()].concat();
            (zip::raw_zip(&all), "opaque layout")
        }
        "unknown_method" => (raw(vec![Entry::new("word/x.bin", 0, 99, b"abc".to_vec(), b"abc")]), "opaque layout"),
        "truncated_deflate" => {
            let plain = [vec![b'x'; 5000], (0..=255).collect::<Vec<u8>>().repeat(20)].concat();
            let mut comp = zip::deflate(&plain);
            comp.truncate(comp.len() - 40);
            (raw(vec![Entry::new("word/cut.xml", 0, DEFLATED, comp, b"")]), "opaque")
        }
        "duplicate_names" => (base_zip(&[("word/document.xml", b"<w:document/>")], DEFLATED, b""), "part"),
        "unsafe_names" => (raw(odd_names()), "part"),
        "part_and_folder" => (raw(vec![Entry::deflated("word", b"file")]), "part"),
        "trailing_bytes" => {
            ([document("docx").text(10, 0).bytes(), b"JUNK AFTER THE ARCHIVE".to_vec()].concat(), "layout")
        }
        "stub_prepended" => ([b"MZ stub ".repeat(50), base_zip(&[], DEFLATED, b"")].concat(), "layout"),
        "bytes_before" => (odd(Odd { prefix: &b"MZ self-extractor stub".repeat(20), ..Default::default() }), "layout"),
        "bytes_between" => (odd(Odd { between: &[0; 7], ..Default::default() }), "layout"),
        "header_times_differ" => (odd(Odd { local_time: 0x5A5A, ..Default::default() }), "pointer"),
        "header_flags_differ" => (odd(Odd { central_flags_xor: 0x0800, ..Default::default() }), "layout"),
        "wrong_crc" => (odd(Odd { crc_xor: 0xDEAD_BEEF, ..Default::default() }), "layout"),
        "not_a_zip" => (not_a_zip(0, 3000), "original"),
        other => panic!("no such structure: {other}"),
    }
}

/// Every name `structure` knows.
pub const STRUCTURES: [&str; 30] = [
    "archive_comment",
    "data_descriptors",
    "directory_entries",
    "non_ascii_part_names",
    "level_9",
    "unmodellable_part",
    "empty_deflate_data",
    "unknown_zlib_settings",
    "unknown_huffman_only",
    "unknown_partial_sync_tail",
    "unknown_full_flushes",
    "unknown_sync_flushes",
    "zip64",
    "zip64_data_descriptors",
    "lzma",
    "bzip2",
    "encrypted_entry",
    "unknown_method",
    "truncated_deflate",
    "duplicate_names",
    "unsafe_names",
    "part_and_folder",
    "trailing_bytes",
    "stub_prepended",
    "bytes_before",
    "bytes_between",
    "header_times_differ",
    "header_flags_differ",
    "wrong_crc",
    "not_a_zip",
];
