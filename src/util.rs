//! Small shared pieces: the error type, hashing, byte helpers, environment.

use sha2::{Digest, Sha256};
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};

/// One error type for the whole binary: a message for the user (and the log).
#[derive(Clone)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<git2::Error> for Error {
    fn from(e: git2::Error) -> Self {
        Error(e.message().to_string())
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error(e.to_string())
    }
}

impl From<std::string::FromUtf8Error> for Error {
    fn from(e: std::string::FromUtf8Error) -> Self {
        Error(e.to_string())
    }
}

impl From<std::str::Utf8Error> for Error {
    fn from(e: std::str::Utf8Error) -> Self {
        Error(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[macro_export]
macro_rules! bail {
    ($($t:tt)*) => { return Err($crate::util::Error(format!($($t)*))) };
}

#[macro_export]
macro_rules! err {
    ($($t:tt)*) => { $crate::util::Error(format!($($t)*)) };
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

pub fn hex(bytes: &[u8]) -> String {
    const D: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(D[(b >> 4) as usize] as char);
        s.push(D[(b & 15) as usize] as char);
    }
    s
}

pub fn from_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok()).collect()
}

/// Length of the common prefix of `a` and `b`.
pub fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    // 16 bytes at a time, then bytes.
    let mut i = 0;
    while i + 16 <= n {
        if a[i..i + 16] != b[i..i + 16] {
            break;
        }
        i += 16;
    }
    while i < n && a[i] == b[i] {
        i += 1;
    }
    i
}

pub fn read_u16(b: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(off..off + 2)?.try_into().ok()?))
}

pub fn read_u32(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(off..off + 4)?.try_into().ok()?))
}

pub fn read_u64(b: &[u8], off: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(off..off + 8)?.try_into().ok()?))
}

/// An integer from the environment, or `default` when unset or not a number.
pub fn env_int(name: &str, default: i64) -> i64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

pub const CP437_HIGH: [char; 128] = [
    'Ç', 'ü', 'é', 'â', 'ä', 'à', 'å', 'ç', 'ê', 'ë', 'è', 'ï', 'î', 'ì', 'Ä', 'Å', 'É', 'æ', 'Æ', 'ô', 'ö', 'ò', 'û',
    'ù', 'ÿ', 'Ö', 'Ü', '¢', '£', '¥', '₧', 'ƒ', 'á', 'í', 'ó', 'ú', 'ñ', 'Ñ', 'ª', 'º', '¿', '⌐', '¬', '½', '¼', '¡',
    '«', '»', '░', '▒', '▓', '│', '┤', '╡', '╢', '╖', '╕', '╣', '║', '╗', '╝', '╜', '╛', '┐', '└', '┴', '┬', '├', '─',
    '┼', '╞', '╟', '╚', '╔', '╩', '╦', '╠', '═', '╬', '╧', '╨', '╤', '╥', '╙', '╘', '╒', '╓', '╫', '╪', '┘', '┌', '█',
    '▄', '▌', '▐', '▀', 'α', 'ß', 'Γ', 'π', 'Σ', 'σ', 'µ', 'τ', 'Φ', 'Θ', 'Ω', 'δ', '∞', 'φ', 'ε', '∩', '≡', '±', '≥',
    '≤', '⌠', '⌡', '÷', '≈', '°', '∙', '·', '√', 'ⁿ', '²', '■', '\u{a0}',
];

/// A zip entry name as Python's zipfile-style decoding gives it: UTF-8 when
/// the entry's flags say so, CP437 otherwise; UTF-8 with replacement
/// characters when the bytes are not valid UTF-8.
pub fn decode_zip_name(raw: &[u8], flags: u16) -> String {
    if flags & 0x0800 != 0 {
        match std::str::from_utf8(raw) {
            Ok(s) => s.to_string(),
            Err(_) => String::from_utf8_lossy(raw).into_owned(),
        }
    } else {
        raw.iter().map(|&b| if b < 128 { b as char } else { CP437_HIGH[(b - 128) as usize] }).collect()
    }
}

/// Python's str.rstrip(chars) for ASCII `chars`.
pub fn rstrip<'a>(s: &'a str, chars: &str) -> &'a str {
    s.trim_end_matches(|c: char| chars.contains(c))
}

thread_local! {
    static SERIAL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// This thread is one of several working on documents in parallel (the
/// delayed-checkout pool): work inside one document stays on it.
pub fn set_serial() {
    SERIAL.with(|c| c.set(true));
}

/// Threads for work inside one document (deduce search, preflate): $ZIPPY_THREADS,
/// else every CPU. 1 = serial.
pub fn threads() -> usize {
    if SERIAL.with(|c| c.get()) {
        return 1;
    }
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        let cpus = std::thread::available_parallelism().map(|t| t.get()).unwrap_or(1);
        usize::try_from(env_int("ZIPPY_THREADS", cpus as i64)).unwrap_or(1).max(1)
    })
}

/// Runs job(0..n) on up to threads() threads, results in order.
pub fn parallel<T: Send, F>(n: usize, job: F) -> Vec<T>
where
    F: Fn(usize) -> T + Sync,
{
    parallel_n(n, threads(), job)
}

/// Runs job(0..n) on up to `max_threads` threads, results in order.
pub fn parallel_n<T: Send, F>(n: usize, max_threads: usize, job: F) -> Vec<T>
where
    F: Fn(usize) -> T + Sync,
{
    if n <= 1 || max_threads <= 1 {
        return (0..n).map(&job).collect();
    }
    let next = AtomicUsize::new(0);
    let threads = max_threads.min(n);
    let slots: Vec<std::sync::Mutex<Option<T>>> = (0..n).map(|_| std::sync::Mutex::new(None)).collect();
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= n {
                        break;
                    }
                    let r = job(i);
                    *slots[i].lock().unwrap() = Some(r);
                }
            });
        }
    });
    slots.into_iter().map(|m| m.into_inner().unwrap().unwrap()).collect()
}

/// A path as git printed it. Unix paths are bytes; elsewhere git prints UTF-8.
#[cfg(unix)]
pub fn os_from_bytes(b: &[u8]) -> std::ffi::OsString {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::OsStr::from_bytes(b).to_os_string()
}

#[cfg(not(unix))]
pub fn os_from_bytes(b: &[u8]) -> std::ffi::OsString {
    String::from_utf8_lossy(b).into_owned().into()
}

/// Run `f`; a panic inside it becomes an error. One document's bug must not
/// take the filter process, and every other document of the command, with it.
pub fn guard<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(p) => {
            let what = p
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| p.downcast_ref::<&str>().copied())
                .unwrap_or("no message");
            Err(Error(format!("internal error: {what}")))
        }
    }
}

/// Fault injection for the test suite: ZIPPY_DEBUG_FAIL names the step that
/// fails (`plan`, `rebuild`) or panics (`panic-clean`, `panic-smudge`, `panic-kept`).
/// Only in a build with the `fault-injection` feature; a release build
/// does not read the variable.
#[cfg(not(feature = "fault-injection"))]
pub fn debug_fail(_step: &str) -> Result<()> {
    Ok(())
}

#[cfg(feature = "fault-injection")]
pub fn debug_fail(step: &str) -> Result<()> {
    match std::env::var("ZIPPY_DEBUG_FAIL") {
        Ok(v) if v == step => {
            if step.starts_with("panic") {
                panic!("ZIPPY_DEBUG_FAIL={step}");
            }
            Err(Error(format!("ZIPPY_DEBUG_FAIL={step}")))
        }
        _ => Ok(()),
    }
}

/// The program's allocator: the system's, with a ceiling that only the
/// preflate helper process sets (`cap_allocations`). Past the ceiling the
/// process ends at once; its parent reports the document.
pub struct Capped;

static CAP_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static CAP_LEFT: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

pub fn cap_allocations(bytes: usize) {
    CAP_LEFT.store(bytes.min(isize::MAX as usize) as isize, Ordering::SeqCst);
    CAP_ON.store(true, Ordering::SeqCst);
}

#[inline]
fn charge(bytes: isize) {
    if CAP_ON.load(Ordering::Relaxed) && CAP_LEFT.fetch_sub(bytes, Ordering::Relaxed) < bytes {
        std::process::abort();
    }
}

unsafe impl std::alloc::GlobalAlloc for Capped {
    unsafe fn alloc(&self, l: std::alloc::Layout) -> *mut u8 {
        charge(l.size() as isize);
        unsafe { std::alloc::System.alloc(l) }
    }
    unsafe fn alloc_zeroed(&self, l: std::alloc::Layout) -> *mut u8 {
        charge(l.size() as isize);
        unsafe { std::alloc::System.alloc_zeroed(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: std::alloc::Layout) {
        charge(-(l.size() as isize));
        unsafe { std::alloc::System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: std::alloc::Layout, new: usize) -> *mut u8 {
        charge(new as isize - l.size() as isize);
        unsafe { std::alloc::System.realloc(p, l, new) }
    }
}

/// Text for a terminal or a log: control characters (C0, DEL, C1) are shown
/// as \xNN. `keep_newline` leaves "\n" alone, for text of several lines.
pub fn visible(s: &str, keep_newline: bool) -> std::borrow::Cow<'_, str> {
    // also the characters that reorder or hide text on a terminal (bidi
    // controls, the byte order mark); joiners inside words and emoji stay
    let format = |c: char| matches!(c as u32, 0x061C | 0x200E | 0x200F | 0x202A..=0x202E | 0x2066..=0x2069 | 0xFEFF);
    let bad = |c: char| (c.is_control() && !(keep_newline && c == '\n') && c != '\t') || format(c);
    if !s.chars().any(bad) {
        return std::borrow::Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        if bad(c) {
            match c {
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                _ if (c as u32) > 0xFF => out.push_str(&format!("\\u{{{:04x}}}", c as u32)),
                _ => out.push_str(&format!("\\x{:02x}", c as u32)),
            }
        } else {
            out.push(c);
        }
    }
    std::borrow::Cow::Owned(out)
}

/// A name from the repository (a path, an entry name, a line of a file) for
/// a message: one line, control characters visible.
pub fn q(s: &str) -> std::borrow::Cow<'_, str> {
    visible(s, false)
}

/// A path as one shell word, for a command the user is told to run.
pub fn sh_quote(s: &str) -> String {
    sh_quote_for(s, cfg!(windows))
}

/// `windows`: the command will be pasted into cmd.exe or PowerShell, which
/// do not read POSIX quoting. A name with a space goes in double quotes; a
/// name with anything either shell could act on (`"`, `$`, `%`, a backtick,
/// `&`, `|`, `;`, `^`, `!`, parentheses, a quote) is not put into a command
/// at all: the message names the file, and the command says `<path>`.
pub fn sh_quote_for(s: &str, windows: bool) -> String {
    let s = q(s);
    let plain = |c: char| c.is_ascii_alphanumeric() || "_-./+=:,@".contains(c);
    if !s.is_empty() && s.chars().all(|c| plain(c) || (c == '%' && !windows)) && !s.starts_with('-') {
        return s.into_owned();
    }
    if windows {
        // (wildcards are a pattern for git, and inert in double quotes)
        let quotable = |c: char| plain(c) || " \\*?[]".contains(c) || (!c.is_ascii() && !c.is_control());
        return if !s.is_empty() && s.chars().all(quotable) && !s.ends_with('\\') {
            format!("\"{s}\"")
        } else {
            "<path>".to_string()
        };
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// What println!/eprintln! do in this program (see main.rs).
pub fn emit(err: bool, text: String, newline: bool) {
    use std::io::Write;
    let t = visible(&text, true);
    let r = if err {
        let mut o = std::io::stderr().lock();
        o.write_all(t.as_bytes()).and_then(|_| if newline { o.write_all(b"\n") } else { Ok(()) })
    } else {
        let mut o = std::io::stdout().lock();
        o.write_all(t.as_bytes())
            .and_then(|_| if newline { o.write_all(b"\n") } else { Ok(()) })
            .and_then(|_| o.flush())
    };
    let _ = r;
}

// --- limits on what a document or a pointer may ask for ---------------------------

/// Folder levels of a part's path in the parts tree. Real documents use a
/// handful; a deeper name is stored under `.zippy/part/<n>` instead.
pub const MAX_NAME_DEPTH: usize = 32;
/// Entries of one document (what a zip without zip64 can hold).
pub const MAX_ENTRIES: usize = 0xFFFE;
/// Extra fields and comments one pointer may describe, decoded.
pub const MAX_POINTER_FIELD_BYTES: usize = 64 << 20;
/// A bzip2 or LZMA entry above this is not searched for its codec.
pub const MAX_CODEC_SEARCH_BYTES: u64 = 256 << 20;
/// Block ends or flush points one fit will follow.
/// Bytes a fit may hand to the compressor for a part of `n` bytes, over all
/// its rounds: enough for every fit of the documents seen so far by a wide
/// margin, and the point where the later tiers take over.
pub fn fit_budget(n: usize) -> u64 {
    // The fixed part is small, and smaller still for a small part: a
    // document can have 65,534 entries, each fitted several times. So the
    // fits of one document cost at most a multiple of what it unpacks to.
    64 * n as u64 + FIT_FLOOR.min(256 * n as u64)
}

/// Compressor models of one document that later entries are tried with first.
pub const MAX_HINTS: usize = 8;
/// Plain bytes of bzip2 and LZMA entries one document may have searched for
/// their settings (each is compressed up to 41 times); later entries get
/// the first candidate and a residual.
pub const MAX_CODEC_SEARCH_DOC: u64 = 32 << 20;

const FIT_FLOOR: u64 = 1 << 20;

/// Block ends one scan of a deflate stream records.
pub const MAX_SCAN_POINTS: usize = 1 << 20;

pub const MAX_FIT_POINTS: usize = 4096;
/// Files of one parts tree.
pub const MAX_PARTS: usize = 4 * 0xFFFF;

pub const MAX_UNPACKED_ENV: &str = "ZIPPY_MAX_UNPACKED_MB";

pub const MAX_SEARCH_ENV: &str = "ZIPPY_MAX_SEARCH_MB";

/// Plain bytes of one document's parts that the compressor search may be
/// run on (default 128 MiB; the largest of 20,187 real documents needs
/// 21 MB). The search costs many compressions of each part, so without a
/// total a document of crafted parts keeps `git add` busy for hours. Parts
/// are taken largest first; one that no longer fits is not searched and is
/// stored by the next tier. Part of what decides a pointer: change it only
/// for every machine that adds documents.
pub fn max_search() -> u64 {
    static V: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        std::env::var(MAX_SEARCH_ENV)
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&v| v > 0)
            .unwrap_or(128)
            .saturating_mul(1 << 20)
    })
}

/// Plain bytes clean unpacks from one document (default 1 GiB). Entries past
/// it are stored as their packed bytes, so the document still round-trips.
pub fn max_unpacked() -> u64 {
    static V: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        std::env::var(MAX_UNPACKED_ENV)
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&v| v > 0)
            .unwrap_or(1024)
            .saturating_mul(1 << 20)
    })
}

/// Bytes of parts a checkout reads for one document: what a zip without
/// zip64 can hold, or the clean limit when that was raised.
pub fn max_parts_bytes() -> u64 {
    max_unpacked().max(4u64 << 30)
}

#[cfg(test)]
mod text_tests {
    use super::*;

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
        assert!(fit_budget(100) * 65_534 * 3 < 7 << 30);
        assert_eq!(fit_budget(0), 0);
        assert_eq!(fit_budget(1 << 20), (64 << 20) + (1 << 20));
    }

    #[test]
    fn control_characters_are_made_visible() {
        assert_eq!(visible("a\x1b[2Jb\nc", true), "a\\x1b[2Jb\nc");
        assert_eq!(q("a\nb\rc\u{9b}d"), "a\\nb\\rc\\x9bd");
        assert_eq!(q("plain name.docx"), "plain name.docx");
    }

    #[test]
    fn shell_words() {
        assert_eq!(sh_quote_for("a.docx", false), "a.docx");
        assert_eq!(sh_quote_for("My Report.docx", false), "'My Report.docx'");
        assert_eq!(sh_quote_for("x$(id);.docx", false), "'x$(id);.docx'");
        assert_eq!(sh_quote_for("it's.docx", false), "'it'\\''s.docx'");
        assert_eq!(sh_quote_for("-rf", false), "'-rf'");
    }
}
