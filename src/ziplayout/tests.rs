use super::*;

/// Two entries of 4 bytes, "head" before each and "tail" after them.
const WRITTEN: &[u8] = b"headAAAAheadBBBBtail";
const REGIONS: [(usize, usize); 2] = [(4, 4), (12, 4)];

#[track_caller]
fn rebuilt(original: &[u8], regions: &[(usize, usize)]) -> Vec<u8> {
    let patch = make_layout(original, regions, WRITTEN, &REGIONS).unwrap();
    assert!(apply_layout(WRITTEN, &REGIONS, &patch).unwrap() == original);
    patch
}

#[test]
fn a_layout_patch_rebuilds_the_original() {
    rebuilt(WRITTEN, &REGIONS);
    rebuilt(b"HEADAAAA..BBBB", &[(4, 4), (10, 4)]);
    rebuilt(b"headBBBBheadAAAA", &[(12, 4), (4, 4)]); // another order
    let patch = rebuilt(b"headAAzzAAheadBBBBtail", &[(4, 6), (14, 4)]); // other data in an entry
    assert!(patch.windows(2).any(|w| w == b"zz"));
}

#[test]
fn entries_that_share_bytes_have_no_layout() {
    for regions in [[(4, 6), (8, 4)], [(4, 4), (18, 4)]] {
        assert!(make_layout(WRITTEN, &regions, WRITTEN, &REGIONS).is_err());
    }
}

#[test]
fn damaged_layout_patches_are_errors() {
    for bad in [
        &b"ZL2"[..],
        b"ZL1",                             // no tail
        b"ZL1\x03\x01\x00",                 // no tail after an entry
        b"ZL1\x01\x00\x03",                 // an entry without what stands before it
        b"ZL1\x03\x01\x02\x03",             // entry 2 of 2
        b"ZL1\x03\x01\x00\x03\x01\x00\x03", // entry 0 twice
        b"ZL1\x03\x09\x00\x03",             // no such kind
        b"ZL1\x00\x05ab",                   // a patch longer than the file
        b"ZL1\x03\x02\x00\x05ab",
        b"ZL1\x03\x01",
    ] {
        assert!(apply_layout(WRITTEN, &REGIONS, bad).is_err(), "{bad:02x?}");
    }
}

/// Without zip64 a size or an offset has 32 bits.
#[test]
fn an_archive_past_the_zip_limits_is_not_written() {
    let one = |size: u64| write_archive(&[Entry::default()], &mut |_, _| Ok((Cow::Borrowed(b""), 0, size)), b"", None);
    assert!(one(0xFFFF_FFFE).is_ok());
    assert!(one(0xFFFF_FFFF).unwrap_err().0.contains("zip64"));
    let many = vec![Entry::default(); 0xFFFF];
    let mut part = |_: usize, _: &Entry| Ok::<Part, Error>((Cow::Borrowed(&b""[..]), 0, 0));
    assert!(write_archive(&many[1..], &mut part, b"", None).is_ok());
    assert!(write_archive(&many, &mut part, b"", None).unwrap_err().0.contains("zip64"));
}

#[test]
fn names_git_checks_are_not_part_paths() {
    for n in [
        ".git",
        ".GIT/config",
        "a/.gitmodules",
        ".gitattributes",
        ".gitignore",
        "x/GITMOD~1",
        "gi7eba~1",
        "GITATT~2",
        "git~1",
        ".git .",
        ".g\u{200c}it",
        "gi7eb~12/a.xml",
        "gi7e~123",
        "g~123456",
        "~1234567",
    ] {
        assert!(!safe_name(n), "{n}");
    }
    for n in [
        "word/document.xml",
        "gif~1.png",
        "git.txt",
        "a/gi.xml",
        "images/logo~2.png",
        "g~12345",
        "ab~12345",
        "gi7e~12x",
    ] {
        assert!(safe_name(n), "{n}");
    }
}

#[test]
fn deep_names_are_not_part_paths() {
    let ok = vec!["a"; crate::util::MAX_NAME_DEPTH].join("/");
    let deep = vec!["a"; crate::util::MAX_NAME_DEPTH + 1].join("/");
    assert!(safe_name(&ok));
    assert!(!safe_name(&deep));
    assert!(!safe_name(&"a/".repeat(30_000)));
}
