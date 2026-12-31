//! Small shared pieces: the error type, hashing, byte helpers, environment.

#[cfg(feature = "fault-injection")]
use std::env;
use std::panic::{self, AssertUnwindSafe};
use std::str::Utf8Error;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::{error, fmt, io, result};

use sha2::{Digest as _, Sha256};

/// What an error is to the code that handles it; people read the message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// git-lfs has no login for the LFS server.
    NoLogin,
    /// A pointer that this build cannot read as it is written.
    OtherFormat,
    /// Not tried, because something it belongs to had failed.
    Skipped,
    /// Anything that is only reported.
    Other,
}

/// One error type for the whole binary: a message for the user (and the log),
/// and its kind for the few places that treat one error differently.
#[expect(clippy::error_impl_error, reason = "It is the program's only error type, so the short name is clear")]
#[derive(Clone, Debug)]
pub struct Error {
    /// What went wrong, for the user.
    pub message: String,
    /// What the code goes by.
    pub kind: ErrorKind,
}

impl Error {
    /// An error that is only reported.
    pub fn new(message: String) -> Self {
        Error { message, kind: ErrorKind::Other }
    }

    /// The same error with another message, which should repeat the first one.
    pub fn told_as(self, message: String) -> Self {
        Error { message, kind: self.kind }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

#[expect(clippy::missing_trait_methods, reason = "The defaults say what is true: there is no other error behind it")]
impl error::Error for Error {}

impl From<git2::Error> for Error {
    fn from(err: git2::Error) -> Self {
        Error::new(err.message().to_owned())
    }
}

impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        Error::new(err.to_string())
    }
}

impl From<Utf8Error> for Error {
    fn from(err: Utf8Error) -> Self {
        Error::new(err.to_string())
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

/// `limit`; the test suite sets a lower one, so that a small document reaches it.
#[cfg(not(feature = "fault-injection"))]
pub const fn test_limit(_name: &str, limit: u64) -> u64 {
    limit
}

/// `limit`, or what the environment variable `name` says. Only in the build for
/// the test suite, where a small document has to reach the limit.
#[cfg(feature = "fault-injection")]
pub fn test_limit(name: &str, limit: u64) -> u64 {
    env::var(name).ok().and_then(|value| value.parse().ok()).unwrap_or(limit)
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
            Err(Error::new(format!("internal error: {what}")))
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
            Err(Error::new(format!("ZIPPY_DEBUG_FAIL={step}")))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests;
