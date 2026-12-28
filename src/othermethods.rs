//! Zip entries compressed with bzip2 (method 12) or LZMA
//! (method 14), rebuilt from a codec model. Model names are part of the
//! pointer format:
//!
//!   bzip2-<level>            libbzip2 at block size <level>
//!   lzma-<preset>[e]-<hdr>   liblzma raw LZMA1 at <preset>, with the
//!                            dictionary size and lc/lp/pb of <hdr>

use std::os::raw::c_int;

use bzip2_sys as bz;
use lzma_sys as lz;

use crate::util::{Error, Result, common_prefix, from_hex, hex};

pub const METHOD_BZIP2: u16 = 12;
pub const METHOD_LZMA: u16 = 14;

pub fn is_other(method: u16) -> bool {
    method == METHOD_BZIP2 || method == METHOD_LZMA
}

/// CODEC_RE: bzip2-[1-9] | lzma-[0-9]e?-[0-9a-f]{8,64}
pub fn valid_codec(c: &str) -> bool {
    if let Some(l) = c.strip_prefix("bzip2-") {
        return l.len() == 1 && (b'1'..=b'9').contains(&l.as_bytes()[0]);
    }
    let Some(rest) = c.strip_prefix("lzma-") else { return false };
    let b = rest.as_bytes();
    if b.is_empty() || !b[0].is_ascii_digit() {
        return false;
    }
    let mut i = 1;
    if b.get(i) == Some(&b'e') {
        i += 1;
    }
    if b.get(i) != Some(&b'-') {
        return false;
    }
    let h = &rest[i + 1..];
    (8..=64).contains(&h.len()) && h.bytes().all(|x| x.is_ascii_digit() || (b'a'..=b'f').contains(&x))
}

// --- bzip2 ---------------------------------------------------------------------

fn bz_compress(data: &[u8], level: c_int) -> Result<Vec<u8>> {
    let mut s: bz::bz_stream = unsafe { std::mem::zeroed() };
    let rc = unsafe { bz::BZ2_bzCompressInit(&mut s, level, 0, 0) };
    if rc != bz::BZ_OK {
        return Err(Error(format!("BZ2_bzCompressInit failed: {rc}")));
    }
    let mut out: Vec<u8> = Vec::with_capacity(data.len() / 4 + 1024);
    let mut res = Ok(());
    // Feed everything with BZ_RUN, then BZ_FINISH (bz2.compress).
    let mut pos = 0usize;
    for action in [bz::BZ_RUN, bz::BZ_FINISH] {
        loop {
            let chunk = (data.len() - pos).min(u32::MAX as usize >> 1);
            s.next_in = data[pos..].as_ptr() as *mut _;
            s.avail_in = chunk as u32;
            if out.capacity() - out.len() < 1 << 16 {
                out.reserve(1 << 16);
            }
            let spare = (out.capacity() - out.len()).min(u32::MAX as usize >> 1);
            s.next_out = unsafe { out.as_mut_ptr().add(out.len()) } as *mut _;
            s.avail_out = spare as u32;
            let rc = unsafe { bz::BZ2_bzCompress(&mut s, action) };
            let used = chunk - s.avail_in as usize;
            pos += used;
            unsafe { out.set_len(out.len() + spare - s.avail_out as usize) };
            if rc < 0 {
                res = Err(Error(format!("bzip2 compression failed: {rc}")));
                break;
            }
            if action == bz::BZ_RUN {
                if pos == data.len() && s.avail_out != 0 {
                    break;
                }
            } else if rc == bz::BZ_STREAM_END {
                break;
            }
        }
        if res.is_err() {
            break;
        }
    }
    unsafe { bz::BZ2_bzCompressEnd(&mut s) };
    res.map(|_| out)
}

/// bz2.decompress: every concatenated stream, an error when one is cut short.
fn bz_decompress(comp: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut out: Vec<u8> = Vec::with_capacity(comp.len().saturating_mul(4).min(1 << 28));
    let mut pos = 0usize;
    while pos < comp.len() {
        let mut s: bz::bz_stream = unsafe { std::mem::zeroed() };
        let rc = unsafe { bz::BZ2_bzDecompressInit(&mut s, 0, 0) };
        if rc != bz::BZ_OK {
            return Err(Error(format!("BZ2_bzDecompressInit failed: {rc}")));
        }
        let res = loop {
            let chunk = (comp.len() - pos).min(u32::MAX as usize >> 1);
            s.next_in = comp[pos..].as_ptr() as *mut _;
            s.avail_in = chunk as u32;
            if out.capacity() - out.len() < 1 << 16 {
                out.reserve(out.len().max(1 << 16));
            }
            let spare = (out.capacity() - out.len()).min(u32::MAX as usize >> 1);
            s.next_out = unsafe { out.as_mut_ptr().add(out.len()) } as *mut _;
            s.avail_out = spare as u32;
            let rc = unsafe { bz::BZ2_bzDecompress(&mut s) };
            pos += chunk - s.avail_in as usize;
            unsafe { out.set_len(out.len() + spare - s.avail_out as usize) };
            if out.len() > limit {
                break Err(Error("it unpacks to far more than its header declares".into()));
            }
            if rc == bz::BZ_STREAM_END {
                break Ok(());
            }
            if rc != bz::BZ_OK {
                break Err(Error("Invalid data stream".into()));
            }
            if pos >= comp.len() && s.avail_out != 0 {
                break Err(Error("Compressed data ended before the end-of-stream marker was reached".into()));
            }
        };
        unsafe { bz::BZ2_bzDecompressEnd(&mut s) };
        res?;
    }
    Ok(out)
}

// --- LZMA ----------------------------------------------------------------------

/// (header bytes, lc, lp, pb, dict_size) from an entry's LZMA header.
fn lzma_header(comp: &[u8]) -> Result<(&[u8], u32, u32, u32, u32)> {
    if comp.len() < 4 {
        return Err(Error("LZMA entry shorter than its header".into()));
    }
    let psize = u16::from_le_bytes([comp[2], comp[3]]) as usize;
    if psize != 5 || comp.len() < 4 + psize {
        return Err(Error(format!("LZMA properties of {psize} bytes")));
    }
    let props = &comp[4..9];
    // liblzma's lzma_lzma_lclppb_decode + the dictionary size.
    let mut d = props[0] as u32;
    if d > (4 * 5 + 4) * 9 + 8 {
        return Err(Error("Invalid or unsupported options".into()));
    }
    let pb = d / (9 * 5);
    d -= pb * 9 * 5;
    let lp = d / 9;
    let lc = d - lp * 9;
    if lc + lp > 4 {
        return Err(Error("Invalid or unsupported options".into()));
    }
    let dict = u32::from_le_bytes([props[1], props[2], props[3], props[4]]);
    // liblzma allocates by this number before it sees any data
    if dict > MAX_LZMA_DICT {
        return Err(Error(format!("LZMA dictionary of {} MiB (the limit is {} MiB)", dict >> 20, MAX_LZMA_DICT >> 20)));
    }
    Ok((&comp[..9], lc, lp, pb, dict))
}

/// The largest dictionary an entry is compressed with: xz -9's. liblzma
/// sizes an encoder at about ten times its dictionary before it sees data.
pub const MAX_LZMA_ENC_DICT: u32 = 64 << 20;

/// Coders with a large dictionary run one at a time, whatever the number
/// of rebuild threads.
static BIG_CODER: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Lzma {
    _big: Option<std::sync::MutexGuard<'static, ()>>,
    s: lz::lzma_stream,
    /// Output past this is an error (decoding only).
    limit: usize,
}

impl Lzma {
    fn raw(opts: &mut lz::lzma_options_lzma, encoder: bool) -> Result<Lzma> {
        if encoder && opts.dict_size > MAX_LZMA_ENC_DICT {
            return Err(Error(format!(
                "LZMA dictionary of {} MiB (the limit for compressing is {} MiB)",
                opts.dict_size >> 20,
                MAX_LZMA_ENC_DICT >> 20
            )));
        }
        let big =
            if opts.dict_size > (8 << 20) { Some(BIG_CODER.lock().unwrap_or_else(|e| e.into_inner())) } else { None };
        let filters = [
            lz::lzma_filter { id: lz::LZMA_FILTER_LZMA1, options: opts as *mut _ as *mut _ },
            lz::lzma_filter { id: lz::LZMA_VLI_UNKNOWN, options: std::ptr::null_mut() },
        ];
        let mut s: lz::lzma_stream = unsafe { std::mem::zeroed() };
        let rc = unsafe {
            if encoder {
                lz::lzma_raw_encoder(&mut s, filters.as_ptr())
            } else {
                lz::lzma_raw_decoder(&mut s, filters.as_ptr())
            }
        };
        if rc != lz::LZMA_OK {
            return Err(Error(format!("Invalid or unsupported options ({rc})")));
        }
        Ok(Lzma { _big: big, s, limit: usize::MAX })
    }

    /// lzma_code over `input` with `action`; stops at the end of the stream
    /// (decoding) or when the input is used up and output has room.
    fn code(&mut self, input: &[u8], action: lz::lzma_action, out: &mut Vec<u8>) -> Result<bool> {
        self.s.next_in = input.as_ptr();
        self.s.avail_in = input.len();
        loop {
            if out.capacity() - out.len() < 1 << 16 {
                out.reserve(out.len().max(1 << 16));
            }
            let spare = out.capacity() - out.len();
            self.s.next_out = unsafe { out.as_mut_ptr().add(out.len()) };
            self.s.avail_out = spare;
            let rc = unsafe { lz::lzma_code(&mut self.s, action) };
            unsafe { out.set_len(out.len() + spare - self.s.avail_out) };
            if out.len() > self.limit {
                return Err(Error("it unpacks to far more than its header declares".into()));
            }
            match rc {
                lz::LZMA_STREAM_END => return Ok(true),
                lz::LZMA_OK => {}
                lz::LZMA_BUF_ERROR if self.s.avail_out != 0 => return Ok(false),
                _ => return Err(Error(format!("LZMA error {rc}"))),
            }
            if action == lz::LZMA_RUN && self.s.avail_in == 0 && self.s.avail_out != 0 {
                return Ok(false);
            }
        }
    }
}

impl Drop for Lzma {
    fn drop(&mut self) {
        unsafe { lz::lzma_end(&mut self.s) };
    }
}

fn lzma_options(preset: u32, lc: u32, lp: u32, pb: u32, dict: u32) -> Result<lz::lzma_options_lzma> {
    let mut o: lz::lzma_options_lzma = unsafe { std::mem::zeroed() };
    if unsafe { lz::lzma_lzma_preset(&mut o, preset) } != 0 {
        return Err(Error(format!("Invalid compression preset: {preset}")));
    }
    o.dict_size = dict;
    o.lc = lc;
    o.lp = lp;
    o.pb = pb;
    Ok(o)
}

/// The largest LZMA dictionary read or written (xz -9 uses 64 MiB).
pub const MAX_LZMA_DICT: u32 = 256 << 20;

/// `limit`: the most plain bytes accepted.
pub fn decompress(method: u16, comp: &[u8], limit: usize) -> Result<Vec<u8>> {
    match method {
        METHOD_BZIP2 => bz_decompress(comp, limit),
        METHOD_LZMA => {
            let (hdr, lc, lp, pb, dict) = lzma_header(comp)?;
            let mut o = lzma_options(6, lc, lp, pb, dict)?;
            let mut d = Lzma::raw(&mut o, false)?;
            let mut out = Vec::with_capacity(comp.len().saturating_mul(4).min(1 << 28));
            d.limit = limit;
            d.code(&comp[hdr.len()..], lz::LZMA_RUN, &mut out)?;
            Ok(out)
        }
        _ => Err(Error(format!("compression method {method}"))),
    }
}

pub fn compress(codec: &str, data: &[u8]) -> Result<Vec<u8>> {
    if !valid_codec(codec) {
        return Err(Error(format!("unknown codec {}", crate::pointer::py_repr(codec))));
    }
    if let Some(l) = codec.strip_prefix("bzip2-") {
        return bz_compress(data, l.parse::<c_int>().unwrap());
    }
    let mut parts = codec.splitn(3, '-');
    let _ = parts.next();
    let preset = parts.next().unwrap();
    let hdr_hex = parts.next().unwrap();
    let hdr_b = from_hex(hdr_hex).ok_or_else(|| Error("non-hexadecimal number found in fromhex() arg".into()))?;
    let (_, lc, lp, pb, dict) = lzma_header(&hdr_b)?;
    let mut p = (preset.as_bytes()[0] - b'0') as u32;
    if preset.ends_with('e') {
        p |= lz::LZMA_PRESET_EXTREME;
    }
    let mut o = lzma_options(p, lc, lp, pb, dict)?;
    let mut e = Lzma::raw(&mut o, true)?;
    let mut out = hdr_b.clone();
    out.reserve(data.len() / 3 + 64);
    e.code(data, lz::LZMA_RUN, &mut out)?;
    e.code(&[], lz::LZMA_FINISH, &mut out)?;
    Ok(out)
}

/// Every model worth trying, most common first.
pub fn candidates(method: u16, comp: &[u8]) -> Result<Vec<String>> {
    Ok(match method {
        METHOD_BZIP2 => [9, 1, 2, 3, 4, 5, 6, 7, 8].iter().map(|l| format!("bzip2-{l}")).collect(),
        METHOD_LZMA => {
            let (hdr, ..) = lzma_header(comp)?;
            let h = hex(hdr);
            let mut out = Vec::new();
            for e in ["", "e"] {
                for p in [6, 0, 1, 2, 3, 4, 5, 7, 8, 9] {
                    out.push(format!("lzma-{p}{e}-{h}"));
                }
            }
            out
        }
        _ => Vec::new(),
    })
}

/// (exact codec or None, all candidates closest first by shared prefix).
pub fn deduce(method: u16, data: &[u8], comp: &[u8]) -> Result<(Option<String>, Vec<String>)> {
    let mut scored: Vec<(std::cmp::Reverse<usize>, usize, String)> = Vec::new();
    for (n, c) in candidates(method, comp)?.into_iter().enumerate() {
        let Ok(out) = compress(&c, data) else { continue };
        if out == comp {
            return Ok((Some(c.clone()), vec![c]));
        }
        scored.push((std::cmp::Reverse(common_prefix(&out, comp)), n, c));
    }
    scored.sort();
    Ok((None, scored.into_iter().map(|t| t.2).collect()))
}
