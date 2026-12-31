//! Raw deflate and inflate with two C libraries: zlib (libz-sys, built in)
//! and zlib-ng 2.2.5 (libz-ng-sys, its own `zng_` names). Which of them wrote
//! a stream, and with what settings, is part of the pointer format.

mod deflate;
mod ffi;
mod inflate;

pub use deflate::Deflater;
pub use inflate::{BlockInflater, UNPACK_SLACK, inflate_raw, more_blocks_than, scan_boundaries};

use std::ffi::{CStr, c_ulong};

use crate::compression::zlib::ffi::{crc32, zlibVersion, zlibng_version};
use crate::num::to_u32;

/// The most input or room for output given to one `inflate()` call: its counters may have only 32 bits.
const MAX_PIECE: usize = 1 << 30;

/// The version of the zlib in this program.
pub fn zlib_version() -> String {
    // SAFETY: zlibVersion returns a string constant that ends in a zero byte.
    unsafe { CStr::from_ptr(zlibVersion()) }.to_string_lossy().into_owned()
}

/// The version of the zlib-ng in this program.
pub fn zlib_ng_version() -> String {
    // SAFETY: zlibng_version returns a string constant that ends in a zero byte.
    unsafe { CStr::from_ptr(zlibng_version()) }.to_string_lossy().into_owned()
}

/// The CRC-32 of `data`, as zip files store it.
pub fn crc32_of(data: &[u8]) -> u32 {
    let mut crc: c_ulong = 0;
    for chunk in data.chunks(MAX_PIECE) {
        // SAFETY: pointer and length are those of `chunk`, whose length fits 32 bits.
        crc = unsafe { crc32(crc, chunk.as_ptr(), to_u32(chunk.len())) };
    }
    to_u32(crc)
}

#[cfg(test)]
mod tests;
