//! Text for people: names from a zip, and what may be printed on a terminal.

use std::borrow::Cow;
use std::io;

use crate::util::best_effort;

/// The characters 128 to 255 of code page 437, which zip names use unless
/// their entry says UTF-8.
#[expect(clippy::non_ascii_literal, reason = "The code page as it looks")]
pub const CP437_HIGH: [char; 128] = [
    'Ç', 'ü', 'é', 'â', 'ä', 'à', 'å', 'ç', 'ê', 'ë', 'è', 'ï', 'î', 'ì', 'Ä', 'Å', 'É', 'æ', 'Æ', 'ô', 'ö', 'ò', 'û',
    'ù', 'ÿ', 'Ö', 'Ü', '¢', '£', '¥', '₧', 'ƒ', 'á', 'í', 'ó', 'ú', 'ñ', 'Ñ', 'ª', 'º', '¿', '⌐', '¬', '½', '¼', '¡',
    '«', '»', '░', '▒', '▓', '│', '┤', '╡', '╢', '╖', '╕', '╣', '║', '╗', '╝', '╜', '╛', '┐', '└', '┴', '┬', '├', '─',
    '┼', '╞', '╟', '╚', '╔', '╩', '╦', '╠', '═', '╬', '╧', '╨', '╤', '╥', '╙', '╘', '╒', '╓', '╫', '╪', '┘', '┌', '█',
    '▄', '▌', '▐', '▀', 'α', 'ß', 'Γ', 'π', 'Σ', 'σ', 'µ', 'τ', 'Φ', 'Θ', 'Ω', 'δ', '∞', 'φ', 'ε', '∩', '≡', '±', '≥',
    '≤', '⌠', '⌡', '÷', '≈', '°', '∙', '·', '√', 'ⁿ', '²', '■', '\u{a0}',
];

/// A zip entry name as text: UTF-8 when the entry's flags say so (with
/// replacement characters where it is not valid), CP437 otherwise.
#[expect(clippy::indexing_slicing, reason = "A byte less 128 is below 128, the length of the table")]
pub fn decode_zip_name(raw: &[u8], flags: u16) -> String {
    if flags & 0x0800 != 0 {
        String::from_utf8_lossy(raw).into_owned()
    } else {
        raw.iter()
            .map(|&byte| if byte < 128 { char::from(byte) } else { CP437_HIGH[usize::from(byte - 128)] })
            .collect()
    }
}

/// `text` without the characters at its end that are in `chars`.
pub fn rstrip<'text>(text: &'text str, chars: &str) -> &'text str {
    text.trim_end_matches(|ch: char| chars.contains(ch))
}

/// Text for a terminal or a log: control characters (C0, DEL, C1) are shown
/// as \xNN. `keep_newline` leaves "\n" alone, for text of several lines.
pub fn visible(text: &str, keep_newline: bool) -> Cow<'_, str> {
    use std::fmt::Write as _;
    // also the characters that reorder or hide text on a terminal (bidi
    // controls, the byte order mark); joiners inside words and emoji stay
    let format =
        |ch: char| matches!(u32::from(ch), 0x061C | 0x200E | 0x200F | 0x202A..=0x202E | 0x2066..=0x2069 | 0xFEFF);
    let bad = |ch: char| (ch.is_control() && !(keep_newline && ch == '\n') && ch != '\t') || format(ch);
    if !text.chars().any(bad) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        if bad(ch) {
            match ch {
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                _ if u32::from(ch) > 0xFF => best_effort(write!(out, "\\u{{{:04x}}}", u32::from(ch))),
                _ => best_effort(write!(out, "\\x{:02x}", u32::from(ch))),
            }
        } else {
            out.push(ch);
        }
    }
    Cow::Owned(out)
}

/// A name from the repository (a path, an entry name, a line of a file) for
/// a message: one line, control characters visible.
pub fn one_line(text: &str) -> Cow<'_, str> {
    visible(text, false)
}

/// Text from a pointer or a request in quotes, for a message: always one line.
pub fn quoted(text: &str) -> String {
    let shown = one_line(text);
    if shown.contains('\'') && !shown.contains('"') {
        format!("\"{shown}\"")
    } else {
        format!("'{}'", shown.replace('\\', "\\\\").replace('\'', "\\'"))
    }
}

/// A path as one shell word, for a command the user is told to run.
pub fn command_word(text: &str) -> String {
    command_word_for(text, cfg!(windows))
}

/// `windows`: the command will be pasted into cmd.exe or PowerShell, which
/// do not read POSIX quoting. A name with a space goes in double quotes; a
/// name with anything either shell could act on (`"`, `$`, `%`, a backtick,
/// `&`, `|`, `;`, `^`, `!`, parentheses, a quote) is not put into a command
/// at all: the message names the file, and the command says `<path>`.
pub fn command_word_for(text: &str, windows: bool) -> String {
    let shown = one_line(text);
    let plain = |ch: char| ch.is_ascii_alphanumeric() || "_-./+=:,@".contains(ch);
    if !shown.is_empty() && shown.chars().all(|ch| plain(ch) || (ch == '%' && !windows)) && !shown.starts_with('-') {
        return shown.into_owned();
    }
    if windows {
        // (wildcards are a pattern for git, and inert in double quotes)
        let quotable = |ch: char| plain(ch) || " \\*?[]".contains(ch) || (!ch.is_ascii() && !ch.is_control());
        return if !shown.is_empty() && shown.chars().all(quotable) && !shown.ends_with('\\') {
            format!("\"{shown}\"")
        } else {
            "<path>".to_owned()
        };
    }
    format!("'{}'", shown.replace('\'', "'\\''"))
}

/// What println!/eprintln! do in this program (see main.rs).
#[expect(clippy::needless_pass_by_value, reason = "The print macros make the text for this one call")]
pub fn emit(err: bool, text: String, newline: bool) {
    use std::io::Write as _;
    let shown = visible(&text, true);
    let result = if err {
        let mut stderr = io::stderr().lock();
        stderr.write_all(shown.as_bytes()).and_then(|()| if newline { stderr.write_all(b"\n") } else { Ok(()) })
    } else {
        let mut stdout = io::stdout().lock();
        stdout
            .write_all(shown.as_bytes())
            .and_then(|()| if newline { stdout.write_all(b"\n") } else { Ok(()) })
            .and_then(|()| stdout.flush())
    };
    best_effort(result);
}

#[cfg(test)]
mod tests;
