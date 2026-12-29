use super::Sizes;
use std::env;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::process;

#[test]
fn sizes_come_from_the_listing_and_doubt_gives_none() {
    let dir = env::temp_dir().join(format!("zippy-sizes-{}", process::id()));
    fs::create_dir_all(dir.join("folder.docx")).unwrap();
    fs::write(dir.join("a b.docx"), b"12345").unwrap();
    fs::write(dir.join("empty.docx"), b"").unwrap();
    #[cfg(unix)]
    symlink("a b.docx", dir.join("link.docx")).unwrap();
    let mut sizes = Sizes::default();
    assert_eq!(sizes.of(&dir.join("a b.docx")), Some(5));
    assert_eq!(sizes.of(&dir.join("empty.docx")), Some(0));
    for unknown in ["link.docx", "missing.docx", "folder.docx", "no/such.docx"] {
        assert_eq!(sizes.of(&dir.join(unknown)), None, "{unknown}");
    }
    fs::remove_dir_all(&dir).unwrap();
}
