//! Compressing. The bytes a `Deflater` writes do not depend on how its input is
//! cut into pieces. Only at level 0 do they depend on the size of the output
//! buffers; `BufferSizes` fixes those sizes.

use std::ffi::c_int;
use std::mem::{self, MaybeUninit};

use crate::compression::settings::{Engine, FlushMode, Settings};
use crate::compression::zlib::ffi::{
    Z_BLOCK, Z_BUF_ERROR, Z_DEFLATED, Z_FINISH, Z_FULL_FLUSH, Z_NO_FLUSH, Z_PARTIAL_FLUSH, Z_STREAM_END, Z_SYNC_FLUSH,
    ZStream, ZngStream, check, deflate, deflateCopy, deflateEnd, deflateInit2_, deflateTune, zlibVersion, zng_deflate,
    zng_deflateCopy, zng_deflateEnd, zng_deflateInit2,
};
use crate::num::{to_i32, to_u32, to_usize};
use crate::util::{Error, Result};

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
