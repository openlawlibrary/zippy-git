use super::*;

/// Without zip64 a size or an offset has 32 bits.
#[test]
fn an_archive_past_the_zip_limits_is_not_written() {
    let content = |unpacked| Content { unpacked, ..Content::unchecked(b"") };
    let one = |size: u64| write_archive(&[Entry::default()], &mut |_, _| Ok(content(size)), b"").map(|_| ());
    one(0xFFFF_FFFE).unwrap();
    assert!(one(0xFFFF_FFFF).unwrap_err().message.contains("zip64"));
    let entries = vec![Entry::default(); 0xFFFF];
    let many = |list: &[Entry]| write_archive(list, &mut |_, _| Ok(content(0)), b"").map(|_| ());
    many(&entries[1..]).unwrap();
    assert!(many(&entries).unwrap_err().message.contains("zip64"));
}
