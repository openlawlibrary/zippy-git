use super::Sizes;

#[test]
fn sizes_come_from_the_listing_and_doubt_gives_none() {
    let d = std::env::temp_dir().join(format!("zippy-sizes-{}", std::process::id()));
    std::fs::create_dir_all(d.join("folder.docx")).unwrap();
    std::fs::write(d.join("a b.docx"), b"12345").unwrap();
    std::fs::write(d.join("empty.docx"), b"").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("a b.docx", d.join("link.docx")).unwrap();
    let mut s = Sizes::default();
    assert_eq!(s.of(&d.join("a b.docx")), Some(5));
    assert_eq!(s.of(&d.join("empty.docx")), Some(0));
    for unknown in ["link.docx", "missing.docx", "folder.docx", "no/such.docx"] {
        assert_eq!(s.of(&d.join(unknown)), None, "{unknown}");
    }
    std::fs::remove_dir_all(&d).unwrap();
}
