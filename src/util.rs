//! Small shared pieces: the error type, hashing, byte helpers, environment.

use crate::num::{to_i64, to_u64};
use sha2::{Digest as _, Sha256};
use std::alloc::GlobalAlloc;
use std::alloc::Layout;
use std::alloc::System;
use std::borrow::Cow;
use std::cell::Cell;
use std::ffi::OsString;
use std::num::NonZero;
use std::panic::AssertUnwindSafe;
use std::str::Utf8Error;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::{env, error, fmt, io, iter, panic, process, result, thread};

/// One error type for the whole binary: a message for the user (and the log).
#[expect(clippy::error_impl_error, reason = "It is the program's only error type, so the short name is clear")]
#[derive(Clone, Debug)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[expect(clippy::missing_trait_methods, reason = "The defaults say what is true: there is no other error behind it")]
impl error::Error for Error {}

impl From<git2::Error> for Error {
    fn from(err: git2::Error) -> Self {
        Error(err.message().to_owned())
    }
}

impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        Error(err.to_string())
    }
}

impl From<Utf8Error> for Error {
    fn from(err: Utf8Error) -> Self {
        Error(err.to_string())
    }
}

/// What can fail in this program returns this.
pub type Result<T> = result::Result<T, Error>;

/// Do something that may fail without harm: a cache, a log, tidying up. Every
/// result that is dropped on purpose goes through here.
pub fn best_effort<T, E>(_result: result::Result<T, E>) {}

/// What the mutex holds, also after a panic in another thread: a panic ends
/// one document (`guard`), and what is shared stays usable for the others.
pub fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The SHA-256 of `data`.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// The SHA-256 of `data` in lowercase hex.
pub fn sha256_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

/// Two lowercase hex digits per byte.
#[expect(clippy::indexing_slicing, reason = "Half a byte is below 16")]
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        text.push(char::from(DIGITS[usize::from(byte >> 4)]));
        text.push(char::from(DIGITS[usize::from(byte & 15)]));
    }
    text
}

/// The bytes that `text` spells in hex; `None` when it is not hex.
pub fn from_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok()).collect()
}

/// How many bytes at the start of `left` and `right` are the same.
pub fn common_prefix(left: &[u8], right: &[u8]) -> usize {
    // 16 bytes at a time, then bytes.
    let (left_blocks, _) = left.as_chunks::<16>();
    let (right_blocks, _) = right.as_chunks::<16>();
    let blocks = left_blocks.iter().zip(right_blocks).take_while(|(one, other)| one == other).count();
    let start = blocks * 16;
    start + left.iter().skip(start).zip(right.iter().skip(start)).take_while(|(one, other)| one == other).count()
}

/// The little-endian number at `off`; `None` past the end.
pub fn read_u16(bytes: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(off..off + 2)?.try_into().ok()?))
}

/// The little-endian number at `off`; `None` past the end.
pub fn read_u32(bytes: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(off..off + 4)?.try_into().ok()?))
}

/// The little-endian number at `off`; `None` past the end.
pub fn read_u64(bytes: &[u8], off: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(off..off + 8)?.try_into().ok()?))
}

/// An integer from the environment, or `default` when unset or not a number.
pub fn env_int(name: &str, default: i64) -> i64 {
    env::var(name).ok().and_then(|value| value.trim().parse().ok()).unwrap_or(default)
}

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

thread_local! {
    /// Set on threads that must not start threads of their own.
    static SERIAL: Cell<bool> = const { Cell::new(false) };
}

/// This thread is one of several working on documents in parallel (the
/// delayed-checkout pool): work inside one document stays on it.
pub fn set_serial() {
    SERIAL.with(|flag| flag.set(true));
}

/// Threads for work inside one document (deduce search, preflate): $`ZIPPY_THREADS`,
/// else every CPU. 1 = serial.
pub fn threads() -> usize {
    static THREADS: OnceLock<usize> = OnceLock::new();
    if SERIAL.with(Cell::get) {
        return 1;
    }
    *THREADS.get_or_init(|| {
        let cpus = thread::available_parallelism().map_or(1, NonZero::get);
        usize::try_from(env_int("ZIPPY_THREADS", to_i64(cpus))).unwrap_or(1).max(1)
    })
}

/// Runs job(0..n) on up to `threads()` threads, results in order.
pub fn parallel<T: Send, F>(n: usize, job: F) -> Vec<T>
where
    F: Fn(usize) -> T + Sync,
{
    parallel_n(n, threads(), job)
}

/// Runs job(0..n) on up to `max_threads` threads, results in order.
#[expect(clippy::expect_used, reason = "The scope ends when every job has run; if one panicked, it panics itself")]
pub fn parallel_n<T: Send, F>(n: usize, max_threads: usize, job: F) -> Vec<T>
where
    F: Fn(usize) -> T + Sync,
{
    if n <= 1 || max_threads <= 1 {
        return (0..n).map(&job).collect();
    }
    let next = AtomicUsize::new(0);
    let threads = max_threads.min(n);
    let slots: Vec<Mutex<Option<T>>> = iter::repeat_with(|| Mutex::new(None)).take(n).collect();
    thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(slot) = slots.get(i) else { break };
                    let result = job(i);
                    *lock(slot) = Some(result);
                }
            });
        }
    });
    slots.into_iter().map(|slot| slot.into_inner().ok().flatten().expect("every job has run")).collect()
}

/// A path as git printed it. Unix paths are bytes; elsewhere git prints UTF-8.
#[cfg(unix)]
pub fn os_from_bytes(bytes: &[u8]) -> OsString {
    use std::os::unix::ffi::OsStringExt as _;
    OsString::from_vec(bytes.to_vec())
}

/// A path as git printed it. Unix paths are bytes; elsewhere git prints UTF-8.
#[cfg(not(unix))]
pub fn os_from_bytes(bytes: &[u8]) -> OsString {
    String::from_utf8_lossy(bytes).into_owned().into()
}

/// Run `action`; a panic inside it becomes an error. One document's bug must not
/// take the filter process, and every other document of the command, with it.
pub fn guard<T, F: FnOnce() -> Result<T>>(action: F) -> Result<T> {
    match panic::catch_unwind(AssertUnwindSafe(action)) {
        Ok(result) => result,
        Err(payload) => {
            let what = payload
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| payload.downcast_ref::<&str>().copied())
                .unwrap_or("no message");
            Err(Error(format!("internal error: {what}")))
        }
    }
}

/// Fault injection is only in a build with the `fault-injection` feature: a
/// release build does not read `ZIPPY_DEBUG_FAIL`.
#[cfg(not(feature = "fault-injection"))]
#[expect(clippy::unnecessary_wraps, reason = "Callers are the same in both builds")]
pub fn debug_fail(_step: &str) -> Result<()> {
    Ok(())
}

/// Fault injection for the test suite: `ZIPPY_DEBUG_FAIL` names the step that
/// fails (`plan`, `rebuild`) or panics (`panic-clean`, `panic-smudge`, `panic-kept`).
#[cfg(feature = "fault-injection")]
#[expect(clippy::panic_in_result_fn, reason = "The panic is what the test asks for")]
pub fn debug_fail(step: &str) -> Result<()> {
    match env::var("ZIPPY_DEBUG_FAIL") {
        Ok(value) if value == step => {
            assert!(!step.starts_with("panic"), "ZIPPY_DEBUG_FAIL={step}");
            Err(Error(format!("ZIPPY_DEBUG_FAIL={step}")))
        }
        _ => Ok(()),
    }
}

/// The program's allocator: the system's, with a ceiling that only the
/// preflate helper process sets (`cap_allocations`). Past the ceiling the
/// process ends at once; its parent reports the document.
pub struct Capped;

/// Whether there is a ceiling.
static CAP_ON: AtomicBool = AtomicBool::new(false);
/// Bytes that may still be allocated under the ceiling.
static CAP_LEFT: AtomicIsize = AtomicIsize::new(0);

/// From now on this process may allocate `bytes` more than it frees.
pub fn cap_allocations(bytes: usize) {
    CAP_LEFT.store(isize::try_from(bytes).unwrap_or(isize::MAX), Ordering::SeqCst);
    CAP_ON.store(true, Ordering::SeqCst);
}

/// Count an allocation (or, below zero, a release) against the ceiling. It
/// neither allocates nor panics, which an allocator must not do.
#[inline]
fn charge(bytes: isize) {
    if CAP_ON.load(Ordering::Relaxed) && CAP_LEFT.fetch_sub(bytes, Ordering::Relaxed) < bytes {
        process::abort();
    }
}

// SAFETY: every method hands its arguments unchanged to the system's
// allocator, which keeps the promises of `GlobalAlloc`, and returns its answer
// unchanged. `charge` before it only counts, or ends the process. The sizes
// are at most isize::MAX (a rule of `Layout` and of `realloc`), so as signed
// numbers they and their differences do not overflow.
unsafe impl GlobalAlloc for Capped {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        charge(layout.size().cast_signed());
        // SAFETY: the caller promises a size above zero, which is all `System` asks.
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        charge(layout.size().cast_signed());
        // SAFETY: the caller promises a size above zero, which is all `System` asks.
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        charge(-layout.size().cast_signed());
        // SAFETY: the caller promises that `ptr` came from this allocator with this
        // layout, and all memory of this allocator comes from `System`.
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        charge(new_size.cast_signed() - layout.size().cast_signed());
        // SAFETY: as for dealloc; the caller also promises that `new_size` is above
        // zero and, rounded up to the alignment, at most isize::MAX.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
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
pub fn quote(text: &str) -> Cow<'_, str> {
    visible(text, false)
}

/// A path as one shell word, for a command the user is told to run.
pub fn sh_quote(text: &str) -> String {
    sh_quote_for(text, cfg!(windows))
}

/// `windows`: the command will be pasted into cmd.exe or PowerShell, which
/// do not read POSIX quoting. A name with a space goes in double quotes; a
/// name with anything either shell could act on (`"`, `$`, `%`, a backtick,
/// `&`, `|`, `;`, `^`, `!`, parentheses, a quote) is not put into a command
/// at all: the message names the file, and the command says `<path>`.
pub fn sh_quote_for(text: &str, windows: bool) -> String {
    let shown = quote(text);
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
/// Bytes a fit may hand to the compressor for a part of `n` bytes, over all
/// its rounds: enough for every fit of the documents seen so far by a wide
/// margin, and the point where the later tiers take over.
pub fn fit_budget(n: usize) -> u64 {
    // The fixed part is small, and smaller still for a small part: a
    // document can have 65,534 entries, each fitted several times. So the
    // fits of one document cost at most a multiple of what it unpacks to.
    64 * to_u64(n) + FIT_FLOOR.min(256 * to_u64(n))
}

/// Compressor models of one document that later entries are tried with first.
pub const MAX_HINTS: usize = 8;
/// Plain bytes of bzip2 and LZMA entries one document may have searched for
/// their settings (each is compressed up to 41 times); later entries get
/// the first candidate and a residual.
pub const MAX_CODEC_SEARCH_DOC: u64 = 32 << 20;

/// The part of `fit_budget` that does not depend on the size, except for small parts.
const FIT_FLOOR: u64 = 1 << 20;

/// Block ends one scan of a deflate stream records.
pub const MAX_SCAN_POINTS: usize = 1 << 20;

/// Block ends or flush points one fit will follow.
pub const MAX_FIT_POINTS: usize = 4096;
/// Files of one parts tree.
pub const MAX_PARTS: usize = 4 * 0xFFFF;

/// Environment variable: `max_unpacked` in MiB.
pub const MAX_UNPACKED_ENV: &str = "ZIPPY_MAX_UNPACKED_MB";

/// Environment variable: `max_search` in MiB.
pub const MAX_SEARCH_ENV: &str = "ZIPPY_MAX_SEARCH_MB";

/// Plain bytes of one document's parts that the compressor search may be
/// run on (default 128 MiB; the largest of 20,187 real documents needs
/// 21 MB). The search costs many compressions of each part, so without a
/// total a document of crafted parts keeps `git add` busy for hours. Parts
/// are taken largest first; one that no longer fits is not searched and is
/// stored by the next tier. Part of what decides a pointer: change it only
/// for every machine that adds documents.
pub fn max_search() -> u64 {
    static LIMIT: OnceLock<u64> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        env::var(MAX_SEARCH_ENV)
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|&value| value > 0)
            .unwrap_or(128)
            .saturating_mul(1 << 20)
    })
}

/// Plain bytes clean unpacks from one document (default 1 GiB). Entries past
/// it are stored as their packed bytes, so the document still round-trips.
pub fn max_unpacked() -> u64 {
    static LIMIT: OnceLock<u64> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        env::var(MAX_UNPACKED_ENV)
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|&value| value > 0)
            .unwrap_or(1024)
            .saturating_mul(1 << 20)
    })
}

/// Bytes of parts a checkout reads for one document: what a zip without
/// zip64 can hold, or the clean limit when that was raised.
pub fn max_parts_bytes() -> u64 {
    max_unpacked().max(4_u64 << 30)
}

#[cfg(test)]
mod tests;
