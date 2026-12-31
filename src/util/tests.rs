use std::{io, panic, str};

use super::*;

#[test]
fn hexadecimal() {
    assert_eq!(hex(b"\x00\xaf"), "00af");
}

#[test]
fn numbers_past_the_end_are_none() {
    let bytes = [1, 0, 0, 0, 0, 0, 0, 0];
    assert_eq!((read_u16(&bytes, 0), read_u32(&bytes, 0), read_u64(&bytes, 0)), (Some(1), Some(1), Some(1)));
    assert_eq!((read_u16(&bytes, 7), read_u32(&bytes, 5), read_u64(&bytes, 1)), (None, None, None));
}

#[test]
fn a_panic_becomes_an_error() {
    let say = |result: Result<()>| result.unwrap_err().to_string();
    assert_eq!(say(guard(|| panic!("text"))), "internal error: text");
    assert_eq!(say(guard(|| panic!("number {}", 5))), "internal error: number 5");
    assert_eq!(say(guard(|| panic::panic_any(5))), "internal error: no message");
}

#[test]
fn errors_of_other_libraries_keep_their_message() {
    let bad = str::from_utf8(b"abc\xff".as_slice()).unwrap_err();
    assert_eq!(Error::from(bad).message, bad.to_string());
    assert_eq!(Error::from(io::Error::other("disk")).message, "disk");
    assert_eq!(Error::from(git2::Error::from_str("git")).message, "git");
}
