//! zlib (libz-sys, built in) and
//! zlib-ng 2.2.5 (from libz-ng-sys, native `zng_` API), with the semantics of
//! Python's `compressobj`: `compress` feeds input with Z_NO_FLUSH, `flush`
//! runs one flush mode, `try_clone` is deflateCopy. Output does not depend on
//! how input or output are sliced, so the buffers here are free to differ from
//! Python's.

use crate::util::{Error, Result};
use std::ffi::{CStr, c_char, c_int, c_uint, c_ulong, c_void};

pub const Z_NO_FLUSH: i32 = 0;
pub const Z_PARTIAL_FLUSH: i32 = 1;
pub const Z_SYNC_FLUSH: i32 = 2;
pub const Z_FULL_FLUSH: i32 = 3;
pub const Z_FINISH: i32 = 4;
pub const Z_BLOCK: i32 = 5;

const Z_OK: c_int = 0;
const Z_STREAM_END: c_int = 1;
const Z_STREAM_ERROR: c_int = -2;
const Z_BUF_ERROR: c_int = -5;
const Z_DEFLATED: c_int = 8;

/// Output is produced in pieces of at least this many bytes.
const OUT_CHUNK: usize = 1 << 16;

#[repr(C)]
struct ZStream {
    next_in: *const u8,
    avail_in: c_uint,
    total_in: c_ulong,
    next_out: *mut u8,
    avail_out: c_uint,
    total_out: c_ulong,
    msg: *const c_char,
    state: *mut c_void,
    zalloc: *mut c_void,
    zfree: *mut c_void,
    opaque: *mut c_void,
    data_type: c_int,
    adler: c_ulong,
    reserved: c_ulong,
}

#[repr(C)]
struct ZngStream {
    next_in: *const u8,
    avail_in: u32,
    total_in: usize,
    next_out: *mut u8,
    avail_out: u32,
    total_out: usize,
    msg: *const c_char,
    state: *mut c_void,
    zalloc: *mut c_void,
    zfree: *mut c_void,
    opaque: *mut c_void,
    data_type: c_int,
    adler: u32,
    reserved: c_ulong,
}

// libz-sys's bundled zlib, static on every platform (Cargo.toml): the crate
// supplies the library, so no #[link] here (it would name the system libz).
extern crate libz_sys;
unsafe extern "C" {
    fn zlibVersion() -> *const c_char;
    fn deflateInit2_(
        s: *mut ZStream,
        level: c_int,
        method: c_int,
        wbits: c_int,
        mem: c_int,
        strategy: c_int,
        version: *const c_char,
        size: c_int,
    ) -> c_int;
    fn deflate(s: *mut ZStream, flush: c_int) -> c_int;
    fn deflateEnd(s: *mut ZStream) -> c_int;
    fn deflateCopy(dest: *mut ZStream, src: *mut ZStream) -> c_int;
    fn deflateTune(s: *mut ZStream, good: c_int, lazy: c_int, nice: c_int, chain: c_int) -> c_int;
    fn inflateInit2_(s: *mut ZStream, wbits: c_int, version: *const c_char, size: c_int) -> c_int;
    fn inflate(s: *mut ZStream, flush: c_int) -> c_int;
    fn inflateEnd(s: *mut ZStream) -> c_int;
    fn inflateCopy(dest: *mut ZStream, src: *mut ZStream) -> c_int;
    fn crc32(crc: c_ulong, buf: *const u8, len: c_uint) -> c_ulong;
}

// zlib-ng 2.2.5, static: libz-ng-sys pinned to the release that bundles it.
extern crate libz_ng_sys;
unsafe extern "C" {
    fn zlibng_version() -> *const c_char;
    fn zng_deflateInit2(s: *mut ZngStream, level: i32, method: i32, wbits: i32, mem: i32, strategy: i32) -> i32;
    fn zng_deflate(s: *mut ZngStream, flush: i32) -> i32;
    fn zng_deflateEnd(s: *mut ZngStream) -> i32;
    fn zng_deflateCopy(dest: *mut ZngStream, src: *mut ZngStream) -> i32;
}

pub fn zlib_version() -> String {
    unsafe { CStr::from_ptr(zlibVersion()) }.to_string_lossy().into_owned()
}

pub fn zlib_ng_version() -> String {
    unsafe { CStr::from_ptr(zlibng_version()) }.to_string_lossy().into_owned()
}

fn zeroed<T>() -> Box<T> {
    // SAFETY: both stream structs are plain C structs of pointers and integers,
    // for which all-zero is the documented "use defaults" state (zalloc = NULL).
    unsafe { Box::new(std::mem::zeroed()) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Engine {
    /// zlib (libz-sys).
    Zlib,
    /// zlib-ng 2.2 (Python's `zlib_ng`).
    Ng,
}

enum Stream {
    Zlib(Box<ZStream>),
    Ng(Box<ZngStream>),
}

/// A raw-deflate compressor (windowBits negative), like Python's compressobj.
pub struct Deflater {
    s: Stream,
    finished: bool,
    sched: Sched,
}

/// How big an output buffer each deflate() call gets within one
/// compress()/flush(). Level 0 (deflate_stored) sizes its blocks by the
/// output space, so these sizes are part of what a pointer means:
/// CPython 3.12's zlib grows in blocks of 32K, 64K, 256K, 1M, ...; the
/// zlib_ng module starts at 16K and doubles its buffer; the Word profile
/// hands deflate a fixed 64K buffer per call.
#[derive(Clone, Copy)]
enum Sched {
    CPython,
    Doubling,
    Fixed64K,
}

const CPYTHON_BLOCKS: [usize; 17] = [
    32 << 10,
    64 << 10,
    256 << 10,
    1 << 20,
    4 << 20,
    8 << 20,
    16 << 20,
    16 << 20,
    32 << 20,
    32 << 20,
    32 << 20,
    32 << 20,
    64 << 20,
    64 << 20,
    128 << 20,
    128 << 20,
    256 << 20,
];

impl Sched {
    /// avail_out for the `i`-th deflate() call of one compress()/flush().
    fn size(self, i: usize) -> usize {
        match self {
            Sched::CPython => CPYTHON_BLOCKS[i.min(CPYTHON_BLOCKS.len() - 1)],
            // 16K, then the buffer doubles: 16K more, 32K, 64K, ...
            Sched::Doubling => (16usize << 10) << i.saturating_sub(1).min(14),
            Sched::Fixed64K => 64 << 10,
        }
    }
}

// SAFETY: a z_stream is owned by one Deflater and only used through &mut self.
unsafe impl Send for Deflater {}

impl Deflater {
    pub fn new(engine: Engine, level: i32, wbits: i32, memlevel: i32, strategy: i32) -> Result<Deflater> {
        let s = match engine {
            Engine::Zlib => {
                let mut z: Box<ZStream> = zeroed();
                let rc = unsafe {
                    deflateInit2_(
                        &mut *z,
                        level,
                        Z_DEFLATED,
                        -wbits,
                        memlevel,
                        strategy,
                        zlibVersion(),
                        std::mem::size_of::<ZStream>() as c_int,
                    )
                };
                if rc != Z_OK {
                    return Err(Error(format!(
                        "deflateInit2 failed: {rc} (level {level}, windowBits -{wbits}, memLevel {memlevel}, strategy {strategy})"
                    )));
                }
                Stream::Zlib(z)
            }
            Engine::Ng => {
                let mut z: Box<ZngStream> = zeroed();
                let rc = unsafe { zng_deflateInit2(&mut *z, level, Z_DEFLATED, -wbits, memlevel, strategy) };
                if rc != Z_OK {
                    return Err(Error(format!("zng_deflateInit2 failed: {rc}")));
                }
                Stream::Ng(z)
            }
        };
        let sched = if engine == Engine::Zlib { Sched::CPython } else { Sched::Doubling };
        Ok(Deflater { s, finished: false, sched })
    }

    /// deflateTune (zlib only): the msword profile.
    pub fn tune(&mut self, good: i32, lazy: i32, nice: i32, chain: i32) -> Result<()> {
        match &mut self.s {
            Stream::Zlib(z) => {
                let rc = unsafe { deflateTune(&mut **z, good, lazy, nice, chain) };
                if rc != Z_OK {
                    return Err(Error(format!("deflateTune failed: {rc}")));
                }
                self.sched = Sched::Fixed64K;
                Ok(())
            }
            Stream::Ng(_) => Err(Error("deflateTune is not used with zlib-ng".into())),
        }
    }

    fn call(&mut self, flush: i32) -> c_int {
        match &mut self.s {
            Stream::Zlib(z) => unsafe { deflate(&mut **z, flush) },
            Stream::Ng(z) => unsafe { zng_deflate(&mut **z, flush) },
        }
    }

    fn set_in(&mut self, input: &[u8]) {
        match &mut self.s {
            Stream::Zlib(z) => {
                z.next_in = input.as_ptr();
                z.avail_in = input.len() as c_uint;
            }
            Stream::Ng(z) => {
                z.next_in = input.as_ptr();
                z.avail_in = input.len() as u32;
            }
        }
    }

    fn avail(&self) -> (usize, usize) {
        match &self.s {
            Stream::Zlib(z) => (z.avail_in as usize, z.avail_out as usize),
            Stream::Ng(z) => (z.avail_in as usize, z.avail_out as usize),
        }
    }

    fn set_out(&mut self, ptr: *mut u8, len: usize) {
        match &mut self.s {
            Stream::Zlib(z) => {
                z.next_out = ptr;
                z.avail_out = len as c_uint;
            }
            Stream::Ng(z) => {
                z.next_out = ptr;
                z.avail_out = len as u32;
            }
        }
    }

    fn clear_ptrs(&mut self) {
        self.set_in(&[]);
        match &mut self.s {
            Stream::Zlib(z) => z.next_out = std::ptr::null_mut(),
            Stream::Ng(z) => z.next_out = std::ptr::null_mut(),
        }
    }

    /// One deflate() call loop: until the input is consumed and the output
    /// buffer was not filled (Z_FINISH: until the stream ends).
    fn run(&mut self, input: &[u8], flush: i32, out: &mut Vec<u8>) -> Result<()> {
        if self.finished {
            return Err(Error("compressor already finished".into()));
        }
        // zlib's avail_in is 32-bit: feed larger inputs in slices.
        if input.len() > (u32::MAX / 2) as usize {
            let (a, b) = input.split_at((u32::MAX / 2) as usize);
            self.run(a, Z_NO_FLUSH, out)?;
            return self.run(b, flush, out);
        }
        self.set_in(input);
        let mut call = 0usize;
        loop {
            let want = self.sched.size(call);
            call += 1;
            if out.capacity() - out.len() < want {
                out.reserve(want);
            }
            let len = out.len();
            let spare = want;
            // SAFETY: the spare capacity is valid for writes of `spare` bytes;
            // deflate writes at most that many and we set the length after.
            self.set_out(unsafe { out.as_mut_ptr().add(len) }, spare);
            let rc = self.call(flush);
            let (avail_in, avail_out) = self.avail();
            unsafe { out.set_len(len + (spare - avail_out)) };
            if rc == Z_STREAM_ERROR || (rc < 0 && rc != Z_BUF_ERROR) {
                self.clear_ptrs();
                return Err(Error(format!("deflate failed: {rc}")));
            }
            if flush == Z_FINISH {
                if rc == Z_STREAM_END {
                    self.finished = true;
                    break;
                }
                if avail_out != 0 && rc == Z_BUF_ERROR {
                    self.clear_ptrs();
                    return Err(Error("deflate could not finish".into()));
                }
            } else if avail_out != 0 && avail_in == 0 {
                break;
            }
        }
        self.clear_ptrs();
        Ok(())
    }

    /// Feed `input` (Z_NO_FLUSH); whatever deflate writes is appended to `out`.
    pub fn compress(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<()> {
        if input.is_empty() {
            return Ok(());
        }
        self.run(input, Z_NO_FLUSH, out)
    }

    /// One flush (Z_PARTIAL/SYNC/FULL_FLUSH, Z_BLOCK or Z_FINISH), appended to `out`.
    pub fn flush(&mut self, mode: i32, out: &mut Vec<u8>) -> Result<()> {
        if mode == Z_NO_FLUSH {
            return Ok(());
        }
        self.run(&[], mode, out)
    }

    /// deflateCopy: an independent compressor in the same state.
    pub fn try_clone(&self) -> Result<Deflater> {
        if self.finished {
            return Err(Error("cannot copy a finished compressor".into()));
        }
        let s = match &self.s {
            Stream::Zlib(z) => {
                let mut d: Box<ZStream> = zeroed();
                let src = &**z as *const ZStream as *mut ZStream;
                let rc = unsafe { deflateCopy(&mut *d, src) };
                if rc != Z_OK {
                    return Err(Error(format!("deflateCopy failed: {rc}")));
                }
                Stream::Zlib(d)
            }
            Stream::Ng(z) => {
                let mut d: Box<ZngStream> = zeroed();
                let src = &**z as *const ZngStream as *mut ZngStream;
                let rc = unsafe { zng_deflateCopy(&mut *d, src) };
                if rc != Z_OK {
                    return Err(Error(format!("zng_deflateCopy failed: {rc}")));
                }
                Stream::Ng(d)
            }
        };
        Ok(Deflater { s, finished: false, sched: self.sched })
    }
}

impl Drop for Deflater {
    fn drop(&mut self) {
        match &mut self.s {
            Stream::Zlib(z) => unsafe {
                deflateEnd(&mut **z);
            },
            Stream::Ng(z) => unsafe {
                zng_deflateEnd(&mut **z);
            },
        }
    }
}

// --- inflate ------------------------------------------------------------------

/// The plain bytes of a raw deflate stream, and whether it ended
/// (Python: zlib.decompressobj(-15).decompress(comp) + flush(), d.eof).
/// Bytes after the end of the stream are ignored, as Python keeps them in
/// unused_data.
/// Unpacked data may exceed what the entry's header declares by this much
/// before the entry is given up as damaged (a lying header must not be able
/// to fill memory: deflate expands up to 1032 times).
pub const UNPACK_SLACK: usize = 16 << 20;

/// `size_hint` is what the zip header declares; `limit` is the most output
/// accepted. Neither is trusted for an allocation: deflate cannot expand
/// more than about 1032 times.
pub fn inflate_raw(comp: &[u8], size_hint: usize, limit: usize) -> Result<(Vec<u8>, bool)> {
    let mut z: Box<ZStream> = zeroed();
    let rc = unsafe { inflateInit2_(&mut *z, -15, zlibVersion(), std::mem::size_of::<ZStream>() as c_int) };
    if rc != Z_OK {
        return Err(Error(format!("inflateInit2 failed: {rc}")));
    }
    let mut out: Vec<u8> = Vec::with_capacity(size_hint.min(max_inflated(comp.len())).min(limit).clamp(1024, 1 << 28));
    let mut pos = 0usize;
    let mut ended = false;
    let result = loop {
        let take = (comp.len() - pos).min(1 << 30);
        z.next_in = comp[pos..].as_ptr();
        z.avail_in = take as c_uint;
        if out.capacity() - out.len() < OUT_CHUNK {
            out.reserve(OUT_CHUNK.max(out.len()));
        }
        let len = out.len();
        let spare = (out.capacity() - len).min(1 << 30);
        z.next_out = unsafe { out.as_mut_ptr().add(len) };
        z.avail_out = spare as c_uint;
        let rc = unsafe { inflate(&mut *z, Z_NO_FLUSH) };
        let consumed = take - z.avail_in as usize;
        pos += consumed;
        unsafe { out.set_len(len + spare - z.avail_out as usize) };
        if out.len() > limit {
            break Err(Error("it unpacks to far more than its header declares".into()));
        }
        if rc == Z_STREAM_END {
            ended = true;
            break Ok(());
        }
        if rc == Z_BUF_ERROR {
            if pos >= comp.len() || (consumed == 0 && z.avail_out as usize == spare) {
                break Ok(()); // input ran out before the end
            }
            continue;
        }
        if rc != Z_OK {
            let msg = if z.msg.is_null() {
                String::new()
            } else {
                unsafe { CStr::from_ptr(z.msg) }.to_string_lossy().into_owned()
            };
            break Err(Error(format!("Error {rc} while decompressing data: {msg}")));
        }
        if pos >= comp.len() && z.avail_out != 0 {
            break Ok(());
        }
    };
    unsafe { inflateEnd(&mut *z) };
    result.map(|_| (out, ended))
}

/// The most `comp_len` bytes of deflate data can unpack to.
pub fn max_inflated(comp_len: usize) -> usize {
    comp_len.saturating_mul(1032).saturating_add(1024)
}

/// An output buffer shared by an inflater and its copies (inflateCopy keeps
/// the source's next_out). inflate back-references its own window, not this
/// buffer, so copies writing over each other's later output is harmless.
struct OutBuf {
    ptr: *mut u8,
    len: usize,
}

impl Drop for OutBuf {
    fn drop(&mut self) {
        unsafe { drop(Vec::from_raw_parts(self.ptr, self.len, self.len)) };
    }
}

/// inflate() with Z_BLOCK over a stream that arrives in pieces, reporting
/// every block end (block_breaks._Inflater).
pub struct BlockInflater {
    s: Box<ZStream>,
    _buf: std::rc::Rc<OutBuf>,
    pub ended: bool,
}

impl BlockInflater {
    pub fn new(usize_: usize) -> Result<BlockInflater> {
        let mut v = vec![0u8; usize_.max(1)];
        let ptr = v.as_mut_ptr();
        let len = v.len();
        std::mem::forget(v);
        let buf = std::rc::Rc::new(OutBuf { ptr, len });
        let mut s: Box<ZStream> = zeroed();
        let rc = unsafe { inflateInit2_(&mut *s, -15, zlibVersion(), std::mem::size_of::<ZStream>() as c_int) };
        if rc != Z_OK {
            return Err(Error(format!("inflateInit2 failed: {rc}")));
        }
        s.next_out = ptr;
        s.avail_out = usize_.min(u32::MAX as usize) as c_uint;
        Ok(BlockInflater { s, _buf: buf, ended: false })
    }

    pub fn copy(&self) -> Result<BlockInflater> {
        let mut d: Box<ZStream> = zeroed();
        let src = &*self.s as *const ZStream as *mut ZStream;
        let rc = unsafe { inflateCopy(&mut *d, src) };
        if rc != Z_OK {
            return Err(Error(format!("inflateCopy failed: {rc}")));
        }
        Ok(BlockInflater { s: d, _buf: self._buf.clone(), ended: self.ended })
    }

    /// Consume `data`; the uncompressed offset of each block end seen.
    pub fn feed(&mut self, data: &[u8]) -> Result<Vec<u64>> {
        let mut ends = Vec::new();
        if self.ended || data.is_empty() {
            return Ok(ends);
        }
        self.s.next_in = data.as_ptr();
        self.s.avail_in = data.len() as c_uint;
        let res = loop {
            let rc = unsafe { inflate(&mut *self.s, Z_BLOCK) };
            if rc == Z_STREAM_END {
                self.ended = true;
                break Ok(());
            }
            if rc == Z_BUF_ERROR {
                break Ok(());
            }
            if rc != Z_OK {
                break Err(Error(format!("inflate failed: {rc}")));
            }
            if self.s.data_type & 128 != 0 {
                // 32 bits on Windows
                #[allow(clippy::unnecessary_cast)]
                ends.push(self.s.total_out as u64);
            }
            if self.s.avail_in == 0 {
                break Ok(());
            }
        };
        self.s.next_in = std::ptr::null();
        self.s.avail_in = 0;
        res.map(|_| ends)
    }
}

impl Drop for BlockInflater {
    fn drop(&mut self) {
        unsafe { inflateEnd(&mut *self.s) };
    }
}

/// Uncompressed offset of EVERY deflate block end in the stream, in order,
/// duplicates included (block_breaks.scan_boundaries).
pub fn scan_boundaries(comp: &[u8], usize_: u64) -> Result<Vec<u64>> {
    if usize_ == 0 || comp.is_empty() {
        return Ok(Vec::new());
    }
    if usize_ > u32::MAX as u64 || comp.len() > u32::MAX as usize {
        return Err(Error("part too large to scan".into()));
    }
    if usize_ > max_inflated(comp.len()) as u64 {
        return Err(Error("the declared size is more than the stream can unpack to".into()));
    }
    let mut dst = vec![0u8; usize_ as usize];
    let mut s: Box<ZStream> = zeroed();
    let rc = unsafe { inflateInit2_(&mut *s, -15, zlibVersion(), std::mem::size_of::<ZStream>() as c_int) };
    if rc != Z_OK {
        return Err(Error(format!("inflateInit2 failed: {rc}")));
    }
    s.next_in = comp.as_ptr();
    s.avail_in = comp.len() as c_uint;
    s.next_out = dst.as_mut_ptr();
    s.avail_out = usize_ as c_uint;
    let mut offs = Vec::new();
    let mut last = (u64::MAX, u64::MAX);
    let res = loop {
        let rc = unsafe { inflate(&mut *s, Z_BLOCK) };
        if rc == Z_STREAM_END {
            break Ok(());
        }
        if rc != Z_OK {
            break Err(Error(format!("inflate failed: {rc}")));
        }
        // 32 bits on Windows
        #[allow(clippy::unnecessary_cast)]
        let here = (s.total_in as u64, s.total_out as u64);
        if here == last {
            break Err(Error("inflate made no progress".into()));
        }
        last = here;
        if offs.len() >= crate::util::MAX_SCAN_POINTS {
            break Err(Error("the stream has more blocks than a fit follows".into()));
        }
        offs.push(here.1);
    };
    unsafe { inflateEnd(&mut *s) };
    res.map(|_| offs)
}

/// Whether a raw deflate stream has more than `max` blocks (empty ones
/// included). A stream that does not inflate has not.
pub fn more_blocks_than(comp: &[u8], max: usize) -> bool {
    let mut s: Box<ZStream> = zeroed();
    let rc = unsafe { inflateInit2_(&mut *s, -15, zlibVersion(), std::mem::size_of::<ZStream>() as c_int) };
    if rc != Z_OK {
        return false;
    }
    let mut buf = vec![0u8; 1 << 16];
    let mut pos = 0usize;
    let mut blocks = 0usize;
    let over = loop {
        let take = (comp.len() - pos).min(1 << 30);
        s.next_in = comp[pos..].as_ptr();
        s.avail_in = take as c_uint;
        s.next_out = buf.as_mut_ptr();
        s.avail_out = buf.len() as c_uint;
        let rc = unsafe { inflate(&mut *s, Z_BLOCK) };
        let used = take - s.avail_in as usize;
        let wrote = buf.len() - s.avail_out as usize;
        pos += used;
        if rc != Z_OK {
            break false;
        }
        // bit 7 of data_type: inflate stopped right after the end of a block
        if s.data_type & 128 != 0 {
            blocks += 1;
            if blocks > max {
                break true;
            }
        } else if used == 0 && wrote == 0 {
            break false;
        }
    };
    unsafe { inflateEnd(&mut *s) };
    over
}

pub fn crc32_of(data: &[u8]) -> u32 {
    let mut c: c_ulong = 0;
    for chunk in data.chunks(1 << 30) {
        c = unsafe { crc32(c, chunk.as_ptr(), chunk.len() as c_uint) };
    }
    c as u32
}

#[cfg(test)]
mod version_tests {
    /// Pointers mean zlib-ng 2.2.5; another release writes other bytes.
    #[test]
    fn zlib_ng_is_the_version_pointers_mean() {
        let v = unsafe { std::ffi::CStr::from_ptr(super::zlibng_version()) };
        assert_eq!(v.to_str().unwrap(), "2.2.5");
    }
}
