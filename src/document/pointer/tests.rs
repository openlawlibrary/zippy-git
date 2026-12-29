use super::parse::decode_name;
use super::write::encode_name;
use super::*;
use crate::util::{MAX_ENTRIES, MAX_POINTER_FIELD_BYTES};

const DEFAULTS: &str = "DEFAULTS ver=20 flags=0 method=8 time=0 date=33 made=20 cdver=20 cdtime=0 cddate=33 iattr=0 eattr=0 dd=0 lextra= cextra= comment=";
const PROFILE: &str = "zlib-6-8-15-0";

/// A pointer with `more` as its lines after the PROFILE line.
fn pointer(profile: &str, more: &[&str]) -> String {
    let (tree, hash) = ("a".repeat(40), "b".repeat(64));
    let head = format!("{POINTER_MAGIC} {POINTER_NOTICE}\nVERSION 1.0\nTREE {tree}\nHASH {hash}\nPROFILE {profile}\n");
    more.iter().fold(head, |text, line| format!("{text}{line}\n"))
}

fn entry(items: &str) -> String {
    pointer(PROFILE, &[DEFAULTS, &format!("ENTRY a.xml{items}")])
}

#[track_caller]
fn refused(text: &str, why: &str) {
    let message = parse(text).map(|_| ()).unwrap_err().0;
    assert!(message.contains(why), "{message:?} does not say {why:?}");
}

/// What `parse` reads, `write` writes again, byte for byte.
#[test]
fn a_pointer_has_one_text() {
    let texts = [
        pointer(ORIGINAL_PROFILE, &[]),
        entry(""),
        pointer(
            PROFILE,
            &["FALLBACK preflate-rs/0.7.6", "ARCHIVE comment=6869 layout=1", DEFAULTS, "ENTRY a preflate=AAEC"],
        ),
        pointer(
            FALLBACK_PROFILE,
            &["ARCHIVE layout=1", DEFAULTS, "ENTRY a%20b flush=1,5", "ENTRY c breaks=7", "ENTRY d/"],
        ),
        pointer(
            PROFILE,
            &[
                DEFAULTS,
                "ENTRY a profile=ng-6-8-15-0+sync",
                "ENTRY b dd=1 deflate=zlib-6-8-15-0 events=5S,7FP residual=1 part=1",
                "ENTRY c method=12 dd=2 opaque=1",
                "ENTRY d eattr=4294967295 lextra=01(5)02 cextra=000000 comment=ff opaque=1",
            ],
        ),
    ];
    for text in texts {
        let pointer = parse(&text).unwrap();
        let fallback = pointer.fallback.as_deref();
        let again = write(
            &pointer.tree,
            &pointer.hash,
            &pointer.profile,
            &pointer.entries,
            fallback,
            &pointer.archive_comment,
            pointer.layout,
        );
        assert_eq!(again.unwrap(), text);
        assert_eq!(parse(&text.replace('\n', "\r\n")).unwrap().entries, pointer.entries, "with CRLF line ends");
        assert_eq!(tree_of_pointer(text.as_bytes()), Some(pointer.tree));
    }
}

#[test]
fn damaged_entries_are_refused() {
    for (items, why) in [
        (" flush", "bad ENTRY item"),
        (" dd=1 dd=1", "bad ENTRY item"),
        (" flush=1 breaks=2", "both flush and breaks"),
        (" flush=", "bad break list"),
        (" flush=0", "bad break list"),
        (" flush=1,x", "bad break list"),
        (" breaks=99999999999999999999", "bad break list"),
        (" breaks=18446744073709551615,1", "bad break list"),
        (" preflate=?", "bad base64"),
        (" profile=fallback", "bad profile"),
        (" profile=original", "bad profile"),
        (" profile=word", "is not a description"),
        (" profile=zlib-6-8-15-0", "repeats the PROFILE line's"),
        (" deflate=zlib", "bad deflate model"),
        (" deflate=zlib-6-8-15-0 events=5", "bad events"),
        (" residual=2", "bad residual value"),
        (" codec=bzip2-9", "unknown ENTRY key"),
        (" part=1", "is not this entry's position"),
        (" opaque=0", "bad opaque value"),
        (" raw=1", "unknown ENTRY key 'raw'"),
        (" deflate=zlib-6-8-15-0 opaque=1", "more than one of"),
        (" profile=ng-6-8-15-0 opaque=1", "profile with preflate"),
        (" events=5S", "without a model"),
        (" residual=1", "without a model"),
        (" opaque=1 part=0", "opaque with part"),
        (" dd=3", "bad dd value"),
        (" flags=65536", "bad 16-bit value"),
        (" eattr=4294967296", "bad 32-bit value"),
        (" ver=020", "bad 16-bit value"),
        (" comment=f", "bad byte string"),
        (" comment=FF", "bad byte string"),
        (" comment=(5", "bad byte string"),
        (" comment=(05)", "bad byte string"),
        (" comment=(\u{e9})", "bad byte string"),
        (" comment=(99999999999999999999)", "bad byte string"),
        (" comment=(65536)", "longer than 65535"),
        (" comment=(65535)00", "longer than 65535"),
        (" preflate=AAEC", "without a FALLBACK line"),
        ("%2", "bad escape"),
        ("%2g", "bad escape"),
        ("%\u{e9}", "bad escape"),
        ("\u{e9}", "unescaped character"),
    ] {
        refused(&entry(items), why);
    }
    refused(&pointer(PROFILE, &[DEFAULTS, "ENTRY "]), "empty entry name");
    refused(&pointer(PROFILE, &[DEFAULTS, &format!("ENTRY {}", "a".repeat(0x1_0000))]), "longer than 65535");
}

#[test]
fn damaged_lines_are_refused() {
    for (more, why) in [
        (&["HASH x"][..], "duplicate or empty HASH"),
        (&["FALLBACK"], "duplicate or empty FALLBACK"),
        (&["ENTRY a"], "ENTRY before DEFAULTS"),
        (&[DEFAULTS, DEFAULTS], "DEFAULTS must come once"),
        (&["DEFAULTS ver"], "bad DEFAULTS item"),
        (&["DEFAULTS ver=1 ver=1"], "bad DEFAULTS item"),
        (&["DEFAULTS size=1"], "unknown DEFAULTS key"),
        (&["DEFAULTS ver=1"], "DEFAULTS lacks flags, method"),
        (&["ARCHIVE layout"], "bad ARCHIVE item"),
        (&["ARCHIVE layout=1 layout=1"], "bad ARCHIVE item"),
        (&["ARCHIVE layout=2"], "bad flag value"),
        (&["ARCHIVE size=2"], "unknown ARCHIVE key"),
        (&["ARCHIVE layout=1", "ARCHIVE layout=1"], "ARCHIVE must come once"),
        (&[DEFAULTS, "ARCHIVE layout=1"], "ARCHIVE must come once"),
        (&["SIZE 5"], "unknown line 'SIZE'"),
        (&[], "no entries"),
        (&["FALLBACK preflate", DEFAULTS, "ENTRY a"], "bad FALLBACK"),
        (&["FALLBACK Preflate/1", DEFAULTS, "ENTRY a"], "bad FALLBACK"),
    ] {
        refused(&pointer(PROFILE, more), why);
    }
    for more in [&[DEFAULTS][..], &["ARCHIVE layout=1"], &["FALLBACK preflate-rs/1"]] {
        refused(&pointer(ORIGINAL_PROFILE, more), "PROFILE original takes no");
    }
    let good = entry("");
    for (from, to, why) in [
        ("ZIPPY-POINTER", "POINTER", "not a zippy pointer"),
        ("VERSION 1.0", "VERSION", "no VERSION line"),
        ("VERSION 1.0", "VERSION 1", "malformed pointer version"),
        ("VERSION 1.0", "VERSION 01.0", "malformed pointer version"),
        ("VERSION 1.0", "VERSION 1.x", "malformed pointer version"),
        ("VERSION 1.0", "VERSION 2.0", "newer than this extension"),
        ("VERSION 1.0", "VERSION 99999999999999999999.0", "newer than this extension"),
        ("VERSION 1.0", "VERSION 0.9", "never released"),
        ("TREE a", "TREE g", "bad TREE"),
        ("HASH b", "HASH bb", "bad HASH"),
        ("PROFILE zlib-6-8-15-0", "PROFILE word", "is not a description"),
        ("PROFILE zlib-6-8-15-0\n", "", "no PROFILE line"),
    ] {
        refused(&good.replacen(from, to, 1), why);
    }
    refused("", "not a zippy pointer");
}

#[test]
fn a_pointer_has_limits() {
    refused(&" ".repeat(crate::MAX_POINTER_BYTES + 1), "larger than");
    let entries = "ENTRY a\n".repeat(MAX_ENTRIES);
    let most = pointer(PROFILE, &[DEFAULTS, entries.trim_end()]);
    assert_eq!(parse(&most).unwrap().entries.len(), MAX_ENTRIES);
    refused(&format!("{most}ENTRY a\n"), "more than 65534 entries");
    // a few characters each that stand for 64 KiB
    let long = "ENTRY a comment=(65535)\n".repeat((MAX_POINTER_FIELD_BYTES >> 16) + 2);
    refused(&pointer(PROFILE, &[DEFAULTS, long.trim_end()]), "add up to more than 64 MiB");
}

/// A later minor version may add lines and keys; this build passes over them.
#[test]
fn a_newer_minor_version_is_read() {
    let more = ["NEW line", "ARCHIVE layout=1 new=1", &format!("{DEFAULTS} new=2"), "ENTRY a new=3"];
    let text = pointer(PROFILE, &more).replace("VERSION 1.0", "VERSION 1.7");
    let pointer = parse(&text).unwrap();
    assert_eq!((pointer.version, pointer.layout, pointer.entries.len()), ((1, 7), true, 1));
}

#[test]
fn names_and_messages() {
    assert_eq!(encode_name(b"a b%\xff").unwrap(), "a%20b%25%FF");
    assert_eq!(decode_name("a%20b%25%FF").unwrap(), b"a b%\xff");
    assert!(encode_name(b"").unwrap_err().0.contains("empty name"));
    assert_eq!(
        (py_repr("it's"), py_repr("a\\b"), py_repr("'\"")),
        ("\"it's\"".into(), "'a\\\\b'".into(), "'\\'\"'".into())
    );
}

#[test]
fn the_tree_of_what_is_no_pointer() {
    let no_tree = format!("{POINTER_MAGIC}\nVERSION 1.0\n");
    for data in [&b"PK\x03\x04"[..], no_tree.as_bytes()] {
        assert_eq!(tree_of_pointer(data), None);
    }
}
