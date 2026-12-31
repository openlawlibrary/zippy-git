//! What the two C libraries offer: the constants, structs and functions of
//! zlib.h and zlib-ng.h that are used here, declared by hand.

use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void};

use crate::util::{Error, Result};

/// Take the input, write output only as blocks fill up.
pub const Z_NO_FLUSH: c_int = 0;
/// `FlushMode::Partial`.
pub const Z_PARTIAL_FLUSH: c_int = 1;
/// `FlushMode::Sync`.
pub const Z_SYNC_FLUSH: c_int = 2;
/// `FlushMode::Full`.
pub const Z_FULL_FLUSH: c_int = 3;
/// Write everything out and end the stream.
pub const Z_FINISH: c_int = 4;
/// For deflate `FlushMode::Block`; for inflate: stop at each block end.
pub const Z_BLOCK: c_int = 5;

/// Return code: the call did what was asked and the stream goes on.
pub const Z_OK: c_int = 0;
/// Return code: the end of the stream was written or read.
pub const Z_STREAM_END: c_int = 1;
/// Return code: nothing could be done without more input or more room.
pub const Z_BUF_ERROR: c_int = -5;
/// The only compression method there is.
pub const Z_DEFLATED: c_int = 8;

/// zlib's `z_stream`: what a program and the library tell each other. All
/// zero (`default()`) is the state the init functions expect; null `zalloc`
/// and `zfree` select malloc and free.
#[repr(C)]
#[derive(Default)]
pub struct ZStream {
    /// Where the next input byte is.
    pub next_in: *const u8,
    /// How many input bytes are there.
    pub avail_in: c_uint,
    /// Input bytes read since the start.
    pub total_in: c_ulong,
    /// Where the next output byte goes.
    pub next_out: *mut u8,
    /// How many output bytes fit there.
    pub avail_out: c_uint,
    /// Output bytes written since the start.
    pub total_out: c_ulong,
    /// A constant text about the last error, or null.
    pub msg: *const c_char,
    /// The library's own data; it points back at this struct.
    pub state: *mut c_void,
    /// The function that allocates `state`.
    pub zalloc: *mut c_void,
    /// The function that frees `state`.
    pub zfree: *mut c_void,
    /// Passed to `zalloc` and `zfree`.
    pub opaque: *mut c_void,
    /// After `inflate()`: bit 7 is set when it stopped right after a block.
    pub data_type: c_int,
    /// A checksum; raw streams have none.
    pub adler: c_ulong,
    /// Not used by zlib.
    pub reserved: c_ulong,
}

/// zlib-ng's `zng_stream`: as `ZStream`, with other number types.
#[repr(C)]
#[derive(Default)]
pub struct ZngStream {
    /// Where the next input byte is.
    pub next_in: *const u8,
    /// How many input bytes are there.
    pub avail_in: u32,
    /// Input bytes read since the start.
    pub total_in: usize,
    /// Where the next output byte goes.
    pub next_out: *mut u8,
    /// How many output bytes fit there.
    pub avail_out: u32,
    /// Output bytes written since the start.
    pub total_out: usize,
    /// A constant text about the last error, or null.
    pub msg: *const c_char,
    /// The library's own data; it points back at this struct.
    pub state: *mut c_void,
    /// The function that allocates `state`.
    pub zalloc: *mut c_void,
    /// The function that frees `state`.
    pub zfree: *mut c_void,
    /// Passed to `zalloc` and `zfree`.
    pub opaque: *mut c_void,
    /// A guess whether the data is text.
    pub data_type: c_int,
    /// A checksum; raw streams have none.
    pub adler: u32,
    /// Not used by zlib-ng.
    pub reserved: c_ulong,
}

// libz-sys's bundled zlib, static on every platform (Cargo.toml): the crate
// supplies the library, so no #[link] here (it would name the system libz).
extern crate libz_sys;
// The signatures are those of zlib.h 1.x. `zlibVersion` takes nothing
// and returns a constant, so any call of it is fine.
unsafe extern "C" {
    pub safe fn zlibVersion() -> *const c_char;
    pub fn deflateInit2_(
        s: *mut ZStream,
        level: c_int,
        method: c_int,
        wbits: c_int,
        mem: c_int,
        strategy: c_int,
        version: *const c_char,
        size: c_int,
    ) -> c_int;
    pub fn deflate(s: *mut ZStream, flush: c_int) -> c_int;
    pub fn deflateEnd(s: *mut ZStream) -> c_int;
    pub fn deflateCopy(dest: *mut ZStream, src: *mut ZStream) -> c_int;
    pub fn deflateTune(s: *mut ZStream, good: c_int, lazy: c_int, nice: c_int, chain: c_int) -> c_int;
    pub fn inflateInit2_(s: *mut ZStream, wbits: c_int, version: *const c_char, size: c_int) -> c_int;
    pub fn inflate(s: *mut ZStream, flush: c_int) -> c_int;
    pub fn inflateEnd(s: *mut ZStream) -> c_int;
    pub fn inflateCopy(dest: *mut ZStream, src: *mut ZStream) -> c_int;
    pub fn crc32(crc: c_ulong, buf: *const u8, len: c_uint) -> c_ulong;
}

// zlib-ng 2.2.5, static: libz-ng-sys pinned to the release that bundles it.
extern crate libz_ng_sys;
// The signatures are those of zlib-ng.h 2.2.5. `zlibng_version` takes
// nothing and returns a constant, so any call of it is fine.
unsafe extern "C" {
    pub safe fn zlibng_version() -> *const c_char;
    pub fn zng_deflateInit2(s: *mut ZngStream, level: i32, method: i32, wbits: i32, mem: i32, strategy: i32) -> i32;
    pub fn zng_deflate(s: *mut ZngStream, flush: i32) -> i32;
    pub fn zng_deflateEnd(s: *mut ZngStream) -> i32;
    pub fn zng_deflateCopy(dest: *mut ZngStream, src: *mut ZngStream) -> i32;
}

/// A zlib or zlib-ng return code: anything but `Z_OK` is an error.
pub fn check(rc: c_int, what: &str) -> Result<()> {
    if rc == Z_OK { Ok(()) } else { Err(Error::new(format!("{what} failed: {rc}"))) }
}
