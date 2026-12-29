//! Zip entries compressed with bzip2 (method 12) or LZMA
//! (method 14), rebuilt from a codec model. Model names are part of the
//! pointer format:
//!
//!   bzip2-<level>            libbzip2 at block size <level>
//!   lzma-<preset>[e]-<hdr>   liblzma raw LZMA1 at <preset>, with the
//!                            dictionary size and lc/lp/pb of <hdr>

use crate::num::{to_u32, to_usize};
use crate::pointer;
use std::cmp::Reverse;
use std::ffi::{c_char, c_int, c_void};
use std::mem::{self, MaybeUninit};
use std::ptr;
use std::sync::Mutex;
use std::sync::MutexGuard;

use bzip2_sys as bz;
use lzma_sys as lz;

use crate::util::{self, Error, Result, common_prefix, from_hex, hex};

/// The zip method number of bzip2.
pub const METHOD_BZIP2: u16 = 12;
/// The zip method number of LZMA.
pub const METHOD_LZMA: u16 = 14;

/// Whether this module handles entries of this zip method.
pub fn is_other(method: u16) -> bool {
    method == METHOD_BZIP2 || method == METHOD_LZMA
}

/// What a model name says.
enum Codec<'name> {
    /// bzip2 with this block size, 1 to 9.
    Bzip2(c_int),
    /// LZMA with this preset (the "extreme" flag included) and entry header in hex.
    Lzma(u32, &'name str),
}

/// Reads bzip2-[1-9] | lzma-[0-9]e?-[0-9a-f]{8,64}; `None` for anything else.
fn parse_codec(codec: &str) -> Option<Codec<'_>> {
    if let Some(level) = codec.strip_prefix("bzip2-") {
        return match level.as_bytes() {
            [digit @ b'1'..=b'9'] => Some(Codec::Bzip2(c_int::from(digit - b'0'))),
            _ => None,
        };
    }
    let mut rest = codec.strip_prefix("lzma-")?.chars();
    let mut preset = rest.next()?.to_digit(10)?;
    let mut tail = rest.as_str();
    if let Some(after) = tail.strip_prefix('e') {
        preset |= lz::LZMA_PRESET_EXTREME;
        tail = after;
    }
    let header = tail.strip_prefix('-')?;
    let is_hex = header.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    ((8..=64).contains(&header.len()) && is_hex).then_some(Codec::Lzma(preset, header))
}

/// Whether a pointer may name this model.
pub fn valid_codec(codec: &str) -> bool {
    parse_codec(codec).is_some()
}

/// A bzip2 or LZMA return code; both have 0 for success.
fn check(rc: i64, what: &str) -> Result<()> {
    if rc == 0 { Ok(()) } else { Err(Error(format!("{what} failed: {rc}"))) }
}

// --- bzip2 ---------------------------------------------------------------------

/// The most input or output room given to one call: bzip2 counts them in 32 bits.
const BZ_MAX_PIECE: usize = 1 << 30;

/// A `bz_stream` as bzip2's init functions expect it: null functions select malloc and free.
fn bz_stream() -> bz::bz_stream {
    // SAFETY: a C struct of integers, raw pointers and `Option`s of function
    // pointers; all of them may be zero.
    unsafe { mem::zeroed() }
}

/// Point the stream at its next input and output; how many bytes of each it was given.
fn bz_point(stream: &mut bz::bz_stream, input: &[u8], room: &mut [MaybeUninit<u8>]) -> (usize, usize) {
    let (given, spare) = (input.len().min(BZ_MAX_PIECE), room.len().min(BZ_MAX_PIECE));
    // bzip2 only reads the input, although its header does not say const
    stream.next_in = input.as_ptr().cast_mut().cast::<c_char>();
    stream.avail_in = to_u32(given);
    stream.next_out = room.as_mut_ptr().cast::<c_char>();
    stream.avail_out = to_u32(spare);
    (given, spare)
}

/// `data` as one bzip2 stream.
fn bz_compress(data: &[u8], level: c_int) -> Result<Vec<u8>> {
    let mut stream = bz_stream();
    // SAFETY: a zeroed stream, which stays in this variable: bzip2 keeps its address and
    // refuses a moved one. After an error bzip2 has freed what it allocated.
    check(unsafe { bz::BZ2_bzCompressInit(&raw mut stream, level, 0, 0) }.into(), "BZ2_bzCompressInit")?;
    let mut out: Vec<u8> = Vec::with_capacity(data.len() / 4 + 1024);
    let mut res = Ok(());
    // Feed everything with BZ_RUN, then BZ_FINISH.
    let mut left = data;
    for action in [bz::BZ_RUN, bz::BZ_FINISH] {
        loop {
            if out.capacity() - out.len() < 1 << 16 {
                out.reserve(1 << 16);
            }
            let len = out.len();
            let (given, spare) = bz_point(&mut stream, left, out.spare_capacity_mut());
            // SAFETY: the stream was set up above and not moved. It was just pointed at `left`
            // and at the spare capacity of `out`; nothing touches either until the call is over.
            let rc = unsafe { bz::BZ2_bzCompress(&raw mut stream, action) };
            (_, left) = left.split_at(given - to_usize(stream.avail_in));
            // SAFETY: the capacity is at least len + spare, and bzip2 has written the
            // first spare - avail_out bytes after the old length.
            unsafe {
                out.set_len(len + (spare - to_usize(stream.avail_out)));
            }
            if rc < 0 {
                res = Err(Error(format!("bzip2 compression failed: {rc}")));
                break;
            }
            let done =
                if action == bz::BZ_RUN { left.is_empty() && stream.avail_out != 0 } else { rc == bz::BZ_STREAM_END };
            if done {
                break;
            }
        }
        if res.is_err() {
            break;
        }
    }
    // SAFETY: the stream was set up above, not moved, and is ended only here.
    unsafe {
        bz::BZ2_bzCompressEnd(&raw mut stream);
    }
    res.map(|()| out)
}

/// The plain bytes of every bzip2 stream in `comp`, one after the other; an
/// error when one is cut short.
fn bz_decompress(comp: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut out: Vec<u8> = Vec::with_capacity(comp.len().saturating_mul(4).min(1 << 28));
    let mut left = comp;
    while !left.is_empty() {
        let mut stream = bz_stream();
        // SAFETY: a zeroed stream, which stays in this variable: bzip2 keeps its address and
        // refuses a moved one. After an error bzip2 has freed what it allocated.
        check(unsafe { bz::BZ2_bzDecompressInit(&raw mut stream, 0, 0) }.into(), "BZ2_bzDecompressInit")?;
        let res = loop {
            if out.capacity() - out.len() < 1 << 16 {
                out.reserve(out.len().max(1 << 16));
            }
            let len = out.len();
            let (given, spare) = bz_point(&mut stream, left, out.spare_capacity_mut());
            // SAFETY: the stream was set up above and not moved. It was just pointed at `left`
            // and at the spare capacity of `out`; nothing touches either until the call is over.
            let rc = unsafe { bz::BZ2_bzDecompress(&raw mut stream) };
            (_, left) = left.split_at(given - to_usize(stream.avail_in));
            // SAFETY: the capacity is at least len + spare, and bzip2 has written the
            // first spare - avail_out bytes after the old length.
            unsafe {
                out.set_len(len + (spare - to_usize(stream.avail_out)));
            }
            if out.len() > limit {
                break Err(Error("it unpacks to far more than its header declares".into()));
            }
            if rc == bz::BZ_STREAM_END {
                break Ok(());
            }
            if rc != bz::BZ_OK {
                break Err(Error("Invalid data stream".into()));
            }
            if left.is_empty() && stream.avail_out != 0 {
                break Err(Error("Compressed data ended before the end-of-stream marker was reached".into()));
            }
        };
        // SAFETY: the stream was set up above, not moved, and is ended only here.
        unsafe {
            bz::BZ2_bzDecompressEnd(&raw mut stream);
        }
        res?;
    }
    Ok(out)
}

// --- LZMA ----------------------------------------------------------------------

/// Bytes of an entry's LZMA header: version (2), length of the properties (2), properties (5).
const LZMA_HEADER: usize = 9;

/// An LZMA entry taken apart.
struct LzmaEntry<'comp> {
    /// The header as it stands in the entry.
    header: &'comp [u8],
    /// The raw LZMA1 stream after the header.
    stream: &'comp [u8],
    /// Bits of the previous byte that select a literal's probabilities.
    lc: u32,
    /// Bits of the position that select a literal's probabilities.
    lp: u32,
    /// Bits of the position that select the other probabilities.
    pb: u32,
    /// The dictionary size in bytes.
    dict_size: u32,
}

/// Read an entry's LZMA header.
fn lzma_entry(comp: &[u8]) -> Result<LzmaEntry<'_>> {
    let [_, _, size_low, size_high, rest @ ..] = comp else {
        return Err(Error("LZMA entry shorter than its header".into()));
    };
    let psize = u16::from_le_bytes([*size_low, *size_high]);
    let (5, Some(&[packed, dict @ ..])) = (psize, rest.first_chunk::<5>()) else {
        return Err(Error(format!("LZMA properties of {psize} bytes")));
    };
    // As liblzma's lzma_lzma_lclppb_decode reads them, then the dictionary size.
    let mut properties = u32::from(packed);
    if properties > (4 * 5 + 4) * 9 + 8 {
        return Err(Error("Invalid or unsupported options".into()));
    }
    let pb = properties / (9 * 5);
    properties -= pb * 9 * 5;
    let lp = properties / 9;
    let lc = properties - lp * 9;
    if lc + lp > 4 {
        return Err(Error("Invalid or unsupported options".into()));
    }
    let dict_size = u32::from_le_bytes(dict);
    // liblzma allocates by this number before it sees any data
    if dict_size > MAX_LZMA_DICT {
        return Err(Error(format!(
            "LZMA dictionary of {} MiB (the limit is {} MiB)",
            dict_size >> 20,
            MAX_LZMA_DICT >> 20
        )));
    }
    let (header, stream) = comp.split_at(LZMA_HEADER);
    Ok(LzmaEntry { header, stream, lc, lp, pb, dict_size })
}

/// The largest dictionary an entry is compressed with: xz -9's. liblzma
/// sizes an encoder at about ten times its dictionary before it sees data.
pub const MAX_LZMA_ENC_DICT: u32 = 64 << 20;

/// Coders with a large dictionary run one at a time, whatever the number
/// of rebuild threads.
static BIG_CODER: Mutex<()> = Mutex::new(());

/// A coder of liblzma for raw LZMA1, set up without error and ended when dropped.
struct Lzma {
    /// Held while a coder with a large dictionary exists.
    _big: Option<MutexGuard<'static, ()>>,
    /// liblzma's side of it. It may move: liblzma does not keep its address.
    stream: lz::lzma_stream,
    /// Output past this is an error (decoding only).
    limit: usize,
}

impl Lzma {
    /// A coder with these options: one that compresses, or one that unpacks.
    fn raw(opts: &mut lz::lzma_options_lzma, encoder: bool) -> Result<Lzma> {
        if encoder && opts.dict_size > MAX_LZMA_ENC_DICT {
            return Err(Error(format!(
                "LZMA dictionary of {} MiB (the limit for compressing is {} MiB)",
                opts.dict_size >> 20,
                MAX_LZMA_ENC_DICT >> 20
            )));
        }
        let big = (opts.dict_size > (8 << 20)).then(|| util::lock(&BIG_CODER));
        let filters = [
            lz::lzma_filter { id: lz::LZMA_FILTER_LZMA1, options: ptr::from_mut(opts).cast::<c_void>() },
            lz::lzma_filter { id: lz::LZMA_VLI_UNKNOWN, options: ptr::null_mut() },
        ];
        // SAFETY: a C struct of integers and raw pointers, which may be zero; all zero is
        // what liblzma's LZMA_STREAM_INIT says too.
        let mut stream: lz::lzma_stream = unsafe { mem::zeroed() };
        let set_up = if encoder { lz::lzma_raw_encoder } else { lz::lzma_raw_decoder };
        // SAFETY: a zeroed stream, and filters that end with LZMA_VLI_UNKNOWN. The options are of
        // the type LZMA1 asks for, and liblzma copies them during the call (they name no preset
        // dictionary, which it would keep a pointer to). After an error it has freed everything.
        let rc = unsafe { set_up(&raw mut stream, filters.as_ptr()) };
        check(rc.into(), "setting up LZMA")?;
        Ok(Lzma { _big: big, stream, limit: usize::MAX })
    }

    /// `lzma_code` over `input` with `action`; stops at the end of the stream
    /// (decoding) or when the input is used up and output has room.
    fn code(&mut self, input: &[u8], action: lz::lzma_action, out: &mut Vec<u8>) -> Result<bool> {
        self.stream.next_in = input.as_ptr();
        self.stream.avail_in = input.len();
        loop {
            if out.capacity() - out.len() < 1 << 16 {
                out.reserve(out.len().max(1 << 16));
            }
            let len = out.len();
            let room = out.spare_capacity_mut();
            let spare = room.len();
            self.stream.next_out = room.as_mut_ptr().cast::<u8>();
            self.stream.avail_out = spare;
            // SAFETY: an `Lzma` was set up without error. next_in and avail_in describe the rest
            // of `input`, which is borrowed for this whole function; next_out and avail_out the spare
            // capacity of `out`, which nothing touches until the call is over.
            let rc = unsafe { lz::lzma_code(&raw mut self.stream, action) };
            // SAFETY: the capacity is at least len + spare, and liblzma has written the
            // first spare - avail_out bytes after the old length.
            unsafe {
                out.set_len(len + (spare - self.stream.avail_out));
            }
            if out.len() > self.limit {
                return Err(Error("it unpacks to far more than its header declares".into()));
            }
            match rc {
                lz::LZMA_STREAM_END => return Ok(true),
                lz::LZMA_OK => {}
                _ => return Err(Error(format!("LZMA error {rc}"))),
            }
            if action == lz::LZMA_RUN && self.stream.avail_in == 0 && self.stream.avail_out != 0 {
                return Ok(false);
            }
        }
    }
}

impl Drop for Lzma {
    fn drop(&mut self) {
        // SAFETY: it was set up without error and is ended only here. lzma_end frees
        // the coder and does not look at the buffers.
        unsafe {
            lz::lzma_end(&raw mut self.stream);
        }
    }
}

/// The options of `preset`, with the numbers that `entry`'s header fixes.
fn lzma_options(preset: u32, entry: &LzmaEntry) -> Result<lz::lzma_options_lzma> {
    // SAFETY: a C struct of integers and raw pointers; all of them may be zero.
    let mut options: lz::lzma_options_lzma = unsafe { mem::zeroed() };
    // SAFETY: it only writes to `options`, and refuses a preset it does not have.
    check(unsafe { lz::lzma_lzma_preset(&raw mut options, preset) }.into(), "lzma_lzma_preset")?;
    options.dict_size = entry.dict_size;
    options.lc = entry.lc;
    options.lp = entry.lp;
    options.pb = entry.pb;
    Ok(options)
}

/// The largest LZMA dictionary read or written (xz -9 uses 64 MiB).
pub const MAX_LZMA_DICT: u32 = 256 << 20;

/// The plain bytes of an entry. `limit`: the most accepted.
pub fn decompress(method: u16, comp: &[u8], limit: usize) -> Result<Vec<u8>> {
    match method {
        METHOD_BZIP2 => bz_decompress(comp, limit),
        METHOD_LZMA => {
            let entry = lzma_entry(comp)?;
            let mut options = lzma_options(6, &entry)?;
            let mut lzma = Lzma::raw(&mut options, false)?;
            let mut out = Vec::with_capacity(comp.len().saturating_mul(4).min(1 << 28));
            lzma.limit = limit;
            lzma.code(entry.stream, lz::LZMA_RUN, &mut out)?;
            Ok(out)
        }
        _ => Err(Error(format!("compression method {method}"))),
    }
}

/// `data` as an entry's compressed bytes under the model `codec`.
pub fn compress(codec: &str, data: &[u8]) -> Result<Vec<u8>> {
    let (preset, header) = match parse_codec(codec) {
        None => return Err(Error(format!("unknown codec {}", pointer::py_repr(codec)))),
        Some(Codec::Bzip2(level)) => return bz_compress(data, level),
        Some(Codec::Lzma(preset, header)) => (preset, header),
    };
    let mut out = from_hex(header).ok_or_else(|| Error("non-hexadecimal number found in fromhex() arg".into()))?;
    let mut options = lzma_options(preset, &lzma_entry(&out)?)?;
    let mut lzma = Lzma::raw(&mut options, true)?;
    out.reserve(data.len() / 3 + 64);
    lzma.code(data, lz::LZMA_RUN, &mut out)?;
    lzma.code(&[], lz::LZMA_FINISH, &mut out)?;
    Ok(out)
}

/// Every model worth trying, most common first.
pub fn candidates(method: u16, comp: &[u8]) -> Result<Vec<String>> {
    Ok(match method {
        METHOD_BZIP2 => [9, 1, 2, 3, 4, 5, 6, 7, 8].iter().map(|level| format!("bzip2-{level}")).collect(),
        METHOD_LZMA => {
            let header = hex(lzma_entry(comp)?.header);
            let mut out = Vec::new();
            for extreme in ["", "e"] {
                for level in [6, 0, 1, 2, 3, 4, 5, 7, 8, 9] {
                    out.push(format!("lzma-{level}{extreme}-{header}"));
                }
            }
            out
        }
        _ => Vec::new(),
    })
}

/// (exact codec or None, all candidates closest first by shared prefix).
pub fn deduce(method: u16, data: &[u8], comp: &[u8]) -> Result<(Option<String>, Vec<String>)> {
    let mut scored: Vec<(Reverse<usize>, usize, String)> = Vec::new();
    for (n, codec) in candidates(method, comp)?.into_iter().enumerate() {
        let Ok(out) = compress(&codec, data) else { continue };
        if out == comp {
            return Ok((Some(codec.clone()), vec![codec]));
        }
        scored.push((Reverse(common_prefix(&out, comp)), n, codec));
    }
    scored.sort();
    Ok((None, scored.into_iter().map(|candidate| candidate.2).collect()))
}

#[cfg(test)]
mod tests;
