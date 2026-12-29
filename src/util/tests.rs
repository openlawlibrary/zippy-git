use super::*;
use std::io;
use std::panic;
use std::str;

#[test]
fn a_suggested_command_is_safe_in_the_shell_it_is_pasted_into() {
    // POSIX shells
    assert_eq!(sh_quote_for("a b.docx", false), "'a b.docx'");
    assert_eq!(sh_quote_for("it's.docx", false), "'it'\\''s.docx'");
    // cmd.exe and PowerShell: single quotes mean nothing to cmd, and both act on these
    assert_eq!(sh_quote_for("My Report.docx", true), "\"My Report.docx\"");
    assert_eq!(sh_quote_for("dir\\My Report.docx", true), "\"dir\\My Report.docx\"");
    for name in [
        "a'&calc&'.docx",
        "a\" & calc & \".docx",
        "$(calc).docx",
        "%COMSPEC%.docx",
        "a`b.docx",
        "a;b.docx",
        "a|b.docx",
        "a^b.docx",
        "(a).docx",
        "a!b.docx",
        "",
    ] {
        assert_eq!(sh_quote_for(name, true), "<path>", "{name}");
    }
    assert_eq!(sh_quote_for("plain-name_1.docx", true), "plain-name_1.docx");
    assert_eq!(sh_quote_for("*.docx", true), "\"*.docx\"");
}

#[test]
fn fits_of_a_document_cost_a_multiple_of_its_size() {
    // 65,534 entries of 100 bytes, three fits each: under 7 GiB, not terabytes
    assert!(fit_budget(100) * 0xFFFE * 3 < 7 << 30);
    assert_eq!(fit_budget(0), 0);
    assert_eq!(fit_budget(1 << 20), (64 << 20) + (1 << 20));
}

#[test]
fn control_characters_are_made_visible() {
    assert_eq!(visible("a\x1b[2Jb\nc", true), "a\\x1b[2Jb\nc");
    assert_eq!(quote("a\nb\rc\u{9b}d"), "a\\nb\\rc\\x9bd");
    assert_eq!(quote("plain name.docx"), "plain name.docx");
}

#[test]
fn shell_words() {
    assert_eq!(sh_quote_for("a.docx", false), "a.docx");
    assert_eq!(sh_quote_for("My Report.docx", false), "'My Report.docx'");
    assert_eq!(sh_quote_for("x$(id);.docx", false), "'x$(id);.docx'");
    assert_eq!(sh_quote_for("it's.docx", false), "'it'\\''s.docx'");
    assert_eq!(sh_quote_for("-rf", false), "'-rf'");
}

#[test]
fn hexadecimal() {
    assert_eq!((hex(b"\x00\xaf"), from_hex("00af").unwrap()), ("00af".into(), b"\x00\xaf".to_vec()));
    for bad in ["0", "0g", "a\u{e9}0"] {
        assert_eq!(from_hex(bad), None, "{bad}");
    }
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
    assert_eq!(Error::from(bad).0, bad.to_string());
    assert_eq!(Error::from(io::Error::other("disk")).0, "disk");
    assert_eq!(Error::from(git2::Error::from_str("git")).0, "git");
}

#[test]
fn characters_that_reorder_text_are_made_visible() {
    assert_eq!(quote("a\u{202e}xcod.exe"), "a\\u{202e}xcod.exe");
}

#[test]
fn work_in_parallel_comes_back_in_order() {
    for threads in [1, 3, 50] {
        assert_eq!(parallel_n(20, threads, |i| i * i), (0..20).map(|i| i * i).collect::<Vec<_>>());
    }
}
