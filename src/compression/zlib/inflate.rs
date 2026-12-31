//! Unpacking, and finding the block ends of a stream on the way.

use std::ffi::{CStr, c_char, c_int};
use std::mem;
use std::ptr;
use std::rc::Rc;

use crate::compression::zlib::MAX_PIECE;
use crate::compression::zlib::ffi::{
    Z_BLOCK, Z_BUF_ERROR, Z_NO_FLUSH, Z_OK, Z_STREAM_END, ZStream, check, inflate, inflateCopy, inflateEnd,
    inflateInit2_, zlibVersion,
};
use crate::limits;
use crate::num::{to_i32, to_u32, to_u64, to_usize};
use crate::util::{Error, Result};

/// The least room `inflate_raw` offers per call.
const OUT_CHUNK: usize = 1 << 16;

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
pub fn message(msg: *const c_char) -> String {
    if msg.is_null() {
        return String::new();
    }
    // SAFETY: not null, so it is the `msg` of a stream; zlib only ever sets that
    // to string constants, which end in a zero byte and live forever.
    unsafe { CStr::from_ptr(msg) }.to_string_lossy().into_owned()
}

/// The most `comp_len` bytes of deflate data can unpack to.
fn max_inflated(comp_len: usize) -> usize {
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
