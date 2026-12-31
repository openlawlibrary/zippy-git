//! Raw deflate and inflate with two C libraries: zlib (libz-sys, built in)
//! and zlib-ng 2.2.5 (libz-ng-sys, its own `zng_` names). Which of them wrote
//! a stream, and with what settings, is part of the pointer format.
//!
//! The bytes a `Deflater` writes do not depend on how its input is cut into
//! pieces. Only at level 0 do they depend on the size of the output buffers;
//! `BufferSizes` fixes those sizes.

use std::ffi::{CStr, c_char, c_int, c_uint, c_ulong, c_void};
use std::mem::{self, MaybeUninit};
use std::ptr;
use std::rc::Rc;

use crate::compression::settings::{Engine, FlushMode, Settings};
use crate::limits;
use crate::num::{to_i32, to_u32, to_u64, to_usize};
use crate::util::{Error, Result};

/// Take the input, write output only as blocks fill up.
const Z_NO_FLUSH: c_int = 0;
/// `FlushMode::Partial`.
const Z_PARTIAL_FLUSH: c_int = 1;
/// `FlushMode::Sync`.
const Z_SYNC_FLUSH: c_int = 2;
/// `FlushMode::Full`.
const Z_FULL_FLUSH: c_int = 3;
/// Write everything out and end the stream.
const Z_FINISH: c_int = 4;
/// For deflate `FlushMode::Block`; for inflate: stop at each block end.
const Z_BLOCK: c_int = 5;

/// Return code: the call did what was asked and the stream goes on.
const Z_OK: c_int = 0;
/// Return code: the end of the stream was written or read.
const Z_STREAM_END: c_int = 1;
/// Return code: nothing could be done without more input or more room.
const Z_BUF_ERROR: c_int = -5;
/// The only compression method there is.
const Z_DEFLATED: c_int = 8;

/// The least room `inflate_raw` offers per call.
const OUT_CHUNK: usize = 1 << 16;

/// The most input or room for output given to one `inflate()` call: its counters may have only 32 bits.
const MAX_PIECE: usize = 1 << 30;

/// zlib's `z_stream`: what a program and the library tell each other. All
/// zero (`default()`) is the state the init functions expect; null `zalloc`
/// and `zfree` select malloc and free.
#[repr(C)]
#[derive(Default)]
struct ZStream {
    /// Where the next input byte is.
    next_in: *const u8,
    /// How many input bytes are there.
    avail_in: c_uint,
    /// Input bytes read since the start.
    total_in: c_ulong,
    /// Where the next output byte goes.
    next_out: *mut u8,
    /// How many output bytes fit there.
    avail_out: c_uint,
    /// Output bytes written since the start.
    total_out: c_ulong,
    /// A constant text about the last error, or null.
    msg: *const c_char,
    /// The library's own data; it points back at this struct.
    state: *mut c_void,
    /// The function that allocates `state`.
    zalloc: *mut c_void,
    /// The function that frees `state`.
    zfree: *mut c_void,
    /// Passed to `zalloc` and `zfree`.
    opaque: *mut c_void,
    /// After `inflate()`: bit 7 is set when it stopped right after a block.
    data_type: c_int,
    /// A checksum; raw streams have none.
    adler: c_ulong,
    /// Not used by zlib.
    reserved: c_ulong,
}

/// zlib-ng's `zng_stream`: as `ZStream`, with other number types.
#[repr(C)]
#[derive(Default)]
struct ZngStream {
    /// Where the next input byte is.
    next_in: *const u8,
    /// How many input bytes are there.
    avail_in: u32,
    /// Input bytes read since the start.
    total_in: usize,
    /// Where the next output byte goes.
    next_out: *mut u8,
    /// How many output bytes fit there.
    avail_out: u32,
    /// Output bytes written since the start.
    total_out: usize,
    /// A constant text about the last error, or null.
    msg: *const c_char,
    /// The library's own data; it points back at this struct.
    state: *mut c_void,
    /// The function that allocates `state`.
    zalloc: *mut c_void,
    /// The function that frees `state`.
    zfree: *mut c_void,
    /// Passed to `zalloc` and `zfree`.
    opaque: *mut c_void,
    /// A guess whether the data is text.
    data_type: c_int,
    /// A checksum; raw streams have none.
    adler: u32,
    /// Not used by zlib-ng.
    reserved: c_ulong,
}

// libz-sys's bundled zlib, static on every platform (Cargo.toml): the crate
// supplies the library, so no #[link] here (it would name the system libz).
extern crate libz_sys;
// The signatures are those of zlib.h 1.x. `zlibVersion` takes nothing
// and returns a constant, so any call of it is fine.
unsafe extern "C" {
    safe fn zlibVersion() -> *const c_char;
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
// The signatures are those of zlib-ng.h 2.2.5. `zlibng_version` takes
// nothing and returns a constant, so any call of it is fine.
unsafe extern "C" {
    safe fn zlibng_version() -> *const c_char;
    fn zng_deflateInit2(s: *mut ZngStream, level: i32, method: i32, wbits: i32, mem: i32, strategy: i32) -> i32;
    fn zng_deflate(s: *mut ZngStream, flush: i32) -> i32;
    fn zng_deflateEnd(s: *mut ZngStream) -> i32;
    fn zng_deflateCopy(dest: *mut ZngStream, src: *mut ZngStream) -> i32;
}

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

/// A zlib or zlib-ng return code: anything but `Z_OK` is an error.
fn check(rc: c_int, what: &str) -> Result<()> {
    if rc == Z_OK { Ok(()) } else { Err(Error::new(format!("{what} failed: {rc}"))) }
}

/// The state of a compressor of either library, set up without error. In a
/// box, because the library keeps the struct's address and refuses a struct
/// that was moved.
enum Stream {
    /// A compressor of zlib.
    Zlib(Box<ZStream>),
    /// A compressor of zlib-ng.
    Ng(Box<ZngStream>),
}

/// A compressor that writes raw deflate: no zlib or gzip header around it.
pub struct Deflater {
    /// The C library's side of it.
    stream: Stream,
    /// The end of the stream was written; nothing may follow.
    finished: bool,
    /// The sizes of the output buffers.
    sizes: BufferSizes,
}

/// How big an output buffer each `deflate()` call gets within one
/// `compress()/flush()`. Level 0 (`deflate_stored`) sizes its blocks by the
/// output space, so these sizes are part of what a pointer means.
#[derive(Clone, Copy)]
enum BufferSizes {
    /// `CPython` 3.12's zlib module: blocks of 32K, 64K, 256K, 1M, ...
    CPython,
    /// Python's `zlib_ng` module: starts at 16K and doubles its buffer.
    Doubling,
    /// The Word profile: a fixed 64K buffer per call.
    Fixed64K,
}

/// `CPython`'s output block sizes, in the order it asks for them.
const CPYTHON_BLOCKS: [usize; 16] = [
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
];

/// The size of every block after `CPYTHON_BLOCKS`.
const CPYTHON_LAST_BLOCK: usize = 256 << 20;

impl BufferSizes {
    /// `avail_out` for the `i`-th `deflate()` call of one `compress()/flush()`.
    fn size(self, i: usize) -> usize {
        match self {
            BufferSizes::CPython => CPYTHON_BLOCKS.get(i).copied().unwrap_or(CPYTHON_LAST_BLOCK),
            // 16K, then the buffer doubles: 16K more, 32K, 64K, ...
            BufferSizes::Doubling => (16_usize << 10) << i.saturating_sub(1).min(14),
            BufferSizes::Fixed64K => 64 << 10,
        }
    }
}

// SAFETY: the pointers in the stream lead to memory that only this Deflater
// uses (the library's state, from malloc, which any thread may free), and
// neither library keeps data per thread. next_in and next_out may point at a
// caller's buffer after a failed call, but are set anew before the next use.
unsafe impl Send for Deflater {}

impl Deflater {
    /// A compressor with these settings; an error when the library has no such settings.
    pub fn new(settings: &Settings) -> Result<Deflater> {
        let Settings { engine, level, memlevel, wbits, strategy } = *settings;
        let (stream, sizes) = match engine {
            Engine::Zlib => {
                let mut fresh = Box::<ZStream>::default();
                let size = to_i32(mem::size_of::<ZStream>());
                // SAFETY: `fresh` is the all-zero struct zlib asks for, of the size given, and
                // in a box it never leaves. zlib checks the settings itself, and frees what
                // it allocated when it returns an error.
                let rc = unsafe {
                    deflateInit2_(&raw mut *fresh, level, Z_DEFLATED, -wbits, memlevel, strategy, zlibVersion(), size)
                };
                check(rc, "deflateInit2")?;
                (Stream::Zlib(fresh), BufferSizes::CPython)
            }
            Engine::Ng => {
                let mut fresh = Box::<ZngStream>::default();
                // SAFETY: as for zlib: an all-zero struct in a box it never leaves,
                // settings checked by the library, nothing left behind on an error.
                let rc = unsafe { zng_deflateInit2(&raw mut *fresh, level, Z_DEFLATED, -wbits, memlevel, strategy) };
                check(rc, "zng_deflateInit2")?;
                (Stream::Ng(fresh), BufferSizes::Doubling)
            }
        };
        Ok(Deflater { stream, finished: false, sizes })
    }

    /// deflateTune (zlib only): the msword profile.
    pub fn tune(&mut self, [good, lazy, nice, chain]: [i32; 4]) -> Result<()> {
        match &mut self.stream {
            Stream::Zlib(zlib) => {
                self.sizes = BufferSizes::Fixed64K;
                // SAFETY: a `Stream` was set up without error. deflateTune only stores the
                // four numbers; they limit how long deflate searches, not where.
                let rc = unsafe { deflateTune(&raw mut **zlib, good, lazy, nice, chain) };
                check(rc, "deflateTune")
            }
            Stream::Ng(_) => Err(Error::new("deflateTune is not used with zlib-ng".into())),
        }
    }

    /// One `deflate()` call.
    ///
    /// # Safety
    /// The slices last given to `set_in` and `set_out` must still be there,
    /// and nothing else may use the second one meanwhile.
    unsafe fn call(&mut self, flush: i32) -> c_int {
        match &mut self.stream {
            // SAFETY: a `Stream` was set up without error and has not moved; its input
            // and output are valid by this function's own condition.
            Stream::Zlib(zlib) => unsafe { deflate(&raw mut **zlib, flush) },
            // SAFETY: the same.
            Stream::Ng(ng) => unsafe { zng_deflate(&raw mut **ng, flush) },
        }
    }

    /// Point the stream at its next input.
    #[expect(clippy::expect_used, reason = "Going on would drop input; every caller feeds pieces of at most 64 KiB")]
    fn set_in(&mut self, input: &[u8]) {
        let count = u32::try_from(input.len()).expect("compressors are fed in small pieces");
        match &mut self.stream {
            Stream::Zlib(zlib) => {
                zlib.next_in = input.as_ptr();
                zlib.avail_in = count;
            }
            Stream::Ng(ng) => {
                ng.next_in = input.as_ptr();
                ng.avail_in = count;
            }
        }
    }

    /// The input bytes not read yet and the output room not used yet.
    fn avail(&self) -> (usize, usize) {
        match &self.stream {
            Stream::Zlib(zlib) => (to_usize(zlib.avail_in), to_usize(zlib.avail_out)),
            Stream::Ng(ng) => (to_usize(ng.avail_in), to_usize(ng.avail_out)),
        }
    }

    /// Point the stream at the room for its next output.
    fn set_out(&mut self, room: &mut [MaybeUninit<u8>]) {
        let start = room.as_mut_ptr().cast::<u8>();
        match &mut self.stream {
            Stream::Zlib(zlib) => {
                zlib.next_out = start;
                zlib.avail_out = to_u32(room.len());
            }
            Stream::Ng(ng) => {
                ng.next_out = start;
                ng.avail_out = to_u32(room.len());
            }
        }
    }

    /// Forget the caller's buffers.
    fn clear_ptrs(&mut self) {
        self.set_in(&[]);
        self.set_out(&mut []);
    }

    /// One `deflate()` call loop: until the input is consumed and the output
    /// buffer was not filled (`Z_FINISH`: until the stream ends).
    fn run(&mut self, input: &[u8], flush: i32, out: &mut Vec<u8>) -> Result<()> {
        if self.finished {
            return Err(Error::new("compressor already finished".into()));
        }
        self.set_in(input);
        let mut call = 0_usize;
        loop {
            let want = self.sizes.size(call);
            call += 1;
            out.reserve(want);
            let len = out.len();
            let (room, _) = out.spare_capacity_mut().split_at_mut(want);
            self.set_out(room);
            // SAFETY: `input` is borrowed for this whole function, and `room` is
            // spare capacity of `out`, which nothing touches until the call is over.
            let rc = unsafe { self.call(flush) };
            let (avail_in, avail_out) = self.avail();
            // SAFETY: the capacity is at least len + want, and deflate has written
            // the first want - avail_out bytes after the old length.
            unsafe {
                out.set_len(len + (want - avail_out));
            }
            self.finished = rc == Z_STREAM_END;
            // Z_BUF_ERROR: no more to do for now, which is an error only at the end
            let waits = rc == Z_BUF_ERROR && (flush != Z_FINISH || avail_out == 0);
            if !self.finished && !waits {
                check(rc, "deflate")?;
            }
            if self.finished || (flush != Z_FINISH && avail_out != 0 && avail_in == 0) {
                break;
            }
        }
        self.clear_ptrs();
        Ok(())
    }

    /// Feed `input` (`Z_NO_FLUSH`); whatever deflate writes is appended to `out`.
    pub fn compress(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<()> {
        self.run(input, Z_NO_FLUSH, out)
    }

    /// One flush; what it writes is appended to `out`.
    pub fn flush(&mut self, mode: FlushMode, out: &mut Vec<u8>) -> Result<()> {
        let flush = match mode {
            FlushMode::Block => Z_BLOCK,
            FlushMode::Partial => Z_PARTIAL_FLUSH,
            FlushMode::Sync => Z_SYNC_FLUSH,
            FlushMode::Full => Z_FULL_FLUSH,
        };
        self.run(&[], flush, out)
    }

    /// End the stream; the rest of it is appended to `out`.
    pub fn finish(&mut self, out: &mut Vec<u8>) -> Result<()> {
        self.run(&[], Z_FINISH, out)
    }

    /// deflateCopy: an independent compressor in the same state.
    pub fn try_clone(&self) -> Result<Deflater> {
        if self.finished {
            return Err(Error::new("cannot copy a finished compressor".into()));
        }
        let stream = match &self.stream {
            Stream::Zlib(zlib) => {
                let mut twin = Box::<ZStream>::default();
                let source = (&raw const **zlib).cast_mut();
                // SAFETY: the source was set up without error, and deflateCopy only reads it.
                // `twin` is a struct of the right type in a box it never leaves. After an
                // error it owns nothing, and it is dropped without deflateEnd.
                let rc = unsafe { deflateCopy(&raw mut *twin, source) };
                check(rc, "deflateCopy")?;
                Stream::Zlib(twin)
            }
            Stream::Ng(ng) => {
                let mut twin = Box::<ZngStream>::default();
                let source = (&raw const **ng).cast_mut();
                // SAFETY: as for zlib. After an error `twin` may hold the source's state
                // pointer; no zng_deflateEnd sees it, so the state is not freed twice.
                let rc = unsafe { zng_deflateCopy(&raw mut *twin, source) };
                check(rc, "zng_deflateCopy")?;
                Stream::Ng(twin)
            }
        };
        Ok(Deflater { stream, finished: false, sizes: self.sizes })
    }
}

impl Drop for Deflater {
    fn drop(&mut self) {
        match &mut self.stream {
            // SAFETY: a `Stream` was set up without error, and this is the only place
            // that ends it. deflateEnd frees the state and does not look at the buffers.
            Stream::Zlib(zlib) => unsafe {
                deflateEnd(&raw mut **zlib);
            },
            // SAFETY: the same.
            Stream::Ng(ng) => unsafe {
                zng_deflateEnd(&raw mut **ng);
            },
        }
    }
}

// --- inflate ------------------------------------------------------------------

/// zlib's decompressor for raw deflate, set up without error and ended when
/// dropped. In a box, because zlib keeps the struct's address and refuses a
/// struct that was moved.
struct Inflater(Box<ZStream>);

impl Inflater {
    /// A decompressor at the start of a stream.
    fn new() -> Result<Inflater> {
        let mut fresh = Box::<ZStream>::default();
        let size = to_i32(mem::size_of::<ZStream>());
        // SAFETY: `fresh` is the all-zero struct zlib asks for, of the size given, and in a
        // box it never leaves. After an error zlib has freed what it allocated.
        let rc = unsafe { inflateInit2_(&raw mut *fresh, -15, zlibVersion(), size) };
        check(rc, "inflateInit2")?;
        Ok(Inflater(fresh))
    }

    /// inflateCopy: an independent decompressor in the same state, with the
    /// same `next_in` and `next_out`.
    fn copy(&self) -> Result<Inflater> {
        let mut twin = Box::<ZStream>::default();
        let source = (&raw const *self.0).cast_mut();
        // SAFETY: the source was set up without error, and inflateCopy only reads it.
        // `twin` is a struct of the right type in a box it never leaves. After an
        // error it owns nothing, and it is dropped without inflateEnd.
        let rc = unsafe { inflateCopy(&raw mut *twin, source) };
        check(rc, "inflateCopy")?;
        Ok(Inflater(twin))
    }

    /// One `inflate()` call.
    ///
    /// # Safety
    /// `next_in` must point at `avail_in` readable bytes and `next_out` at
    /// `avail_out` writable ones that nothing else uses meanwhile.
    unsafe fn call(&mut self, flush: i32) -> c_int {
        // SAFETY: an `Inflater` was set up without error and its struct has not moved;
        // the buffers are valid by this function's own condition.
        unsafe { inflate(&raw mut *self.0, flush) }
    }

    /// Whether the last call stopped right after the end of a block.
    fn at_block_end(&self) -> bool {
        self.0.data_type & 128 != 0
    }
}

impl Drop for Inflater {
    fn drop(&mut self) {
        // SAFETY: it was set up without error, and this is the only place that ends it.
        // inflateEnd frees the state and does not look at the buffers.
        unsafe {
            inflateEnd(&raw mut *self.0);
        }
    }
}

/// Unpacked data may exceed what the entry's header declares by this much
/// before the entry is given up as damaged (a lying header must not be able
/// to fill memory: deflate expands up to 1032 times).
pub const UNPACK_SLACK: usize = 16 << 20;

/// The plain bytes of a raw deflate stream, and whether it ended. Bytes
/// after the end of the stream are ignored.
///
/// `size_hint` is what the zip header declares; `limit` is the most output
/// accepted. Neither is trusted for an allocation: deflate cannot expand
/// more than about 1032 times.
pub fn inflate_raw(comp: &[u8], size_hint: usize, limit: usize) -> Result<(Vec<u8>, bool)> {
    let mut inflater = Inflater::new()?;
    let mut out: Vec<u8> = Vec::with_capacity(size_hint.min(max_inflated(comp.len())).min(limit).clamp(1024, 1 << 28));
    let mut left = comp;
    loop {
        let take = left.len().min(MAX_PIECE);
        inflater.0.next_in = left.as_ptr();
        inflater.0.avail_in = to_u32(take);
        if out.capacity() - out.len() < OUT_CHUNK {
            out.reserve(OUT_CHUNK.max(out.len()));
        }
        let len = out.len();
        let room = out.spare_capacity_mut();
        let spare = room.len().min(MAX_PIECE);
        inflater.0.next_out = room.as_mut_ptr().cast::<u8>();
        inflater.0.avail_out = to_u32(spare);
        // SAFETY: `left` holds at least `take` bytes, and `room`, the spare capacity of
        // `out`, at least `spare`; nothing touches `out` until the call is over.
        let rc = unsafe { inflater.call(Z_NO_FLUSH) };
        let unused = to_usize(inflater.0.avail_out);
        // SAFETY: the capacity is at least len + spare, and inflate has written the
        // first spare - unused bytes after the old length.
        unsafe {
            out.set_len(len + (spare - unused));
        }
        (_, left) = left.split_at(take - to_usize(inflater.0.avail_in));
        if out.len() > limit {
            return Err(Error::new("it unpacks to far more than its header declares".into()));
        }
        match rc {
            Z_STREAM_END => return Ok((out, true)),
            Z_BUF_ERROR => return Ok((out, false)), // input ran out before the end
            Z_OK => {}
            _ => return Err(Error::new(format!("Error {rc} while decompressing data: {}", message(inflater.0.msg)))),
        }
        if left.is_empty() && unused != 0 {
            return Ok((out, false));
        }
    }
}

/// What zlib says about an error, if anything. `msg` is a stream's `msg` or null.
fn message(msg: *const c_char) -> String {
    if msg.is_null() {
        return String::new();
    }
    // SAFETY: not null, so it is the `msg` of a stream; zlib only ever sets that
    // to string constants, which end in a zero byte and live forever.
    unsafe { CStr::from_ptr(msg) }.to_string_lossy().into_owned()
}

/// The most `comp_len` bytes of deflate data can unpack to.
pub fn max_inflated(comp_len: usize) -> usize {
    comp_len.saturating_mul(1032).saturating_add(1024)
}

/// An output buffer shared by an inflater and its copies (inflateCopy keeps
/// the source's `next_out`), from `Box::into_raw`. They may write over each
/// other's output: inflate reads back only what the same call wrote, and
/// older data from its own window. Nobody else reads the buffer.
struct OutBuf(*mut [u8]);

impl Drop for OutBuf {
    fn drop(&mut self) {
        // SAFETY: the pointer came from Box::into_raw and is turned back only here. The
        // last `Rc` is gone, so no inflater that writes to the buffer is left.
        drop(unsafe { Box::from_raw(self.0) });
    }
}

/// `inflate()` with `Z_BLOCK` over a stream that arrives in pieces, reporting
/// every block end.
pub struct BlockInflater {
    /// The decompressor; its `next_out` and `avail_out` describe the unused end of `buf`.
    inflater: Inflater,
    /// Where the unpacked bytes go, kept for as long as an inflater writes there.
    buf: Rc<OutBuf>,
    /// The end of the stream was read; later input is ignored.
    ended: bool,
}

impl BlockInflater {
    /// For a stream that unpacks to `size` bytes; it stops there if there are more.
    pub fn new(size: usize) -> Result<BlockInflater> {
        let mut inflater = Inflater::new()?;
        let buf = OutBuf(Box::into_raw(vec![0_u8; size.max(1)].into_boxed_slice()));
        inflater.0.next_out = buf.0.cast::<u8>();
        inflater.0.avail_out = to_u32(size);
        Ok(BlockInflater { inflater, buf: Rc::new(buf), ended: false })
    }

    /// An independent inflater in the same state.
    pub fn copy(&self) -> Result<BlockInflater> {
        Ok(BlockInflater { inflater: self.inflater.copy()?, buf: Rc::clone(&self.buf), ended: self.ended })
    }

    /// Consume `data`; the uncompressed offset of each block end seen.
    pub fn feed(&mut self, data: &[u8]) -> Result<Vec<u64>> {
        let mut ends = Vec::new();
        if self.ended || data.is_empty() {
            return Ok(ends);
        }
        self.inflater.0.next_in = data.as_ptr();
        self.inflater.0.avail_in = to_u32(data.len());
        let res = loop {
            // SAFETY: next_in and avail_in describe the rest of `data`. next_out and avail_out
            // describe the rest of `buf`: zlib moves both together, and `buf` lives as long as
            // `self`. Copies write there too, but not during this call: an `Rc` stays on one thread.
            let rc = unsafe { self.inflater.call(Z_BLOCK) };
            if rc == Z_STREAM_END {
                self.ended = true;
                break Ok(());
            }
            if rc == Z_BUF_ERROR {
                break Ok(());
            }
            if rc != Z_OK {
                break Err(Error::new(format!("inflate failed: {rc}")));
            }
            if self.inflater.at_block_end() {
                ends.push(to_u64(self.inflater.0.total_out));
            }
            if self.inflater.0.avail_in == 0 {
                break Ok(());
            }
        };
        self.inflater.0.next_in = ptr::null();
        self.inflater.0.avail_in = 0;
        res.map(|()| ends)
    }
}

/// Uncompressed offset of EVERY deflate block end in the stream, in order,
/// duplicates included.
pub fn scan_boundaries(comp: &[u8], unpacked: u64) -> Result<Vec<u64>> {
    if unpacked == 0 || comp.is_empty() {
        return Ok(Vec::new());
    }
    // zlib's counters here are 32 bits
    if unpacked > to_u64(max_inflated(comp.len())).min(u64::from(u32::MAX)) || comp.len() > to_usize(u32::MAX) {
        return Err(Error::new("the declared size is more than the stream can unpack to".into()));
    }
    let mut dst = vec![0_u8; to_usize(unpacked)];
    let mut inflater = Inflater::new()?;
    inflater.0.next_in = comp.as_ptr();
    inflater.0.avail_in = to_u32(comp.len());
    inflater.0.next_out = dst.as_mut_ptr();
    inflater.0.avail_out = to_u32(dst.len());
    let mut offs = Vec::new();
    loop {
        // SAFETY: the stream was pointed at all of `comp` and all of `dst` (both lengths
        // fit, checked above); zlib moves pointers and counters together, and both
        // buffers outlive the loop without another use.
        let rc = unsafe { inflater.call(Z_BLOCK) };
        if rc == Z_STREAM_END {
            return Ok(offs);
        }
        if rc != Z_OK {
            return Err(Error::new(format!("inflate failed: {rc}")));
        }
        if offs.len() >= limits::MAX_SCAN_POINTS {
            return Err(Error::new("the stream has more blocks than a fit follows".into()));
        }
        offs.push(to_u64(inflater.0.total_out));
    }
}

/// Whether a raw deflate stream has more than `max` blocks (empty ones
/// included). A stream that does not inflate has not.
pub fn more_blocks_than(comp: &[u8], max: usize) -> Result<bool> {
    let mut inflater = Inflater::new()?;
    let mut buf = vec![0_u8; 1 << 16];
    let mut left = comp;
    let mut blocks = 0_usize;
    loop {
        let take = left.len().min(MAX_PIECE);
        inflater.0.next_in = left.as_ptr();
        inflater.0.avail_in = to_u32(take);
        inflater.0.next_out = buf.as_mut_ptr();
        inflater.0.avail_out = to_u32(buf.len());
        // SAFETY: `left` holds at least `take` bytes, and all of `buf` may be written over.
        let rc = unsafe { inflater.call(Z_BLOCK) };
        (_, left) = left.split_at(take - to_usize(inflater.0.avail_in));
        // also when nothing is left to read or write: Z_BUF_ERROR
        if rc != Z_OK {
            return Ok(false);
        }
        if inflater.at_block_end() {
            blocks += 1;
            if blocks > max {
                return Ok(true);
            }
        }
    }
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
