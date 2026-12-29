use super::*;

#[test]
fn a_suggested_command_is_safe_in_the_shell_it_is_pasted_into() {
    // POSIX shells
    assert_eq!(command_word_for("a b.docx", false), "'a b.docx'");
    assert_eq!(command_word_for("it's.docx", false), "'it'\\''s.docx'");
    // cmd.exe and PowerShell: single quotes mean nothing to cmd, and both act on these
    assert_eq!(command_word_for("My Report.docx", true), "\"My Report.docx\"");
    assert_eq!(command_word_for("dir\\My Report.docx", true), "\"dir\\My Report.docx\"");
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
        assert_eq!(command_word_for(name, true), "<path>", "{name}");
    }
    assert_eq!(command_word_for("plain-name_1.docx", true), "plain-name_1.docx");
    assert_eq!(command_word_for("*.docx", true), "\"*.docx\"");
}

#[test]
fn control_characters_are_made_visible() {
    assert_eq!(visible("a\x1b[2Jb\nc", true), "a\\x1b[2Jb\nc");
    assert_eq!(one_line("a\nb\rc\u{9b}d"), "a\\nb\\rc\\x9bd");
    assert_eq!(one_line("plain name.docx"), "plain name.docx");
}

#[test]
fn shell_words() {
    assert_eq!(command_word_for("a.docx", false), "a.docx");
    assert_eq!(command_word_for("My Report.docx", false), "'My Report.docx'");
    assert_eq!(command_word_for("x$(id);.docx", false), "'x$(id);.docx'");
    assert_eq!(command_word_for("it's.docx", false), "'it'\\''s.docx'");
    assert_eq!(command_word_for("-rf", false), "'-rf'");
}

#[test]
fn characters_that_reorder_text_are_made_visible() {
    assert_eq!(one_line("a\u{202e}xcod.exe"), "a\\u{202e}xcod.exe");
}

#[test]
fn text_in_quotes() {
    assert_eq!(
        (quoted("it's"), quoted("a\\b"), quoted("'\"")),
        ("\"it's\"".into(), "'a\\\\b'".into(), "'\\'\"'".into())
    );
}
