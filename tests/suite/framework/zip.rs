//! Zip files written by hand, so that a test decides every byte: compressor
//! settings, header fields, what stands between the entries.

use std::ffi::c_int;

pub const STORED: u16 = 0;
pub const DEFLATED: u16 = 8;
pub const BZIP2: u16 = 12;
pub const LZMA: u16 = 14;

pub fn crc32(data: &[u8]) -> u32 {
    data.chunks(1 << 30).fold(0, |c, d| unsafe { libz_sys::crc32(c as _, d.as_ptr(), d.len() as _) as u32 })
}

/// Settings of one deflate stream. `wbits` is negative for a raw stream, as
/// zlib has it.
#[derive(Clone, Copy)]
pub struct Deflate {
    pub level: i32,
    pub memlevel: i32,
    pub wbits: i32,
    pub strategy: i32,
    /// good, lazy, nice, chain: what `deflateTune` takes, where the level is not enough.
    pub tune: Option<[i32; 4]>,
    /// Flush (with `flush`) after every so many bytes; 0 never.
    pub flush_every: usize,
    pub flush: i32,
    /// Flushes before the end: P(artial), S(ync), F(ull).
    pub tail: &'static str,
}

pub const DEFLATE: Deflate = Deflate {
    level: 6,
    memlevel: 8,
    wbits: -15,
    strategy: 0,
    tune: None,
    flush_every: 0,
    flush: libz_sys::Z_FULL_FLUSH,
    tail: "",
};

impl Deflate {
    pub fn run(&self, data: &[u8]) -> Vec<u8> {
        unsafe {
            let mut s: Box<libz_sys::z_stream> = Box::new(zeroed_stream());
            let rc = libz_sys::deflateInit2_(
                &raw mut *s,
                self.level,
                libz_sys::Z_DEFLATED,
                self.wbits,
                self.memlevel,
                self.strategy,
                libz_sys::zlibVersion(),
                size_of::<libz_sys::z_stream>() as c_int,
            );
            assert_eq!(rc, libz_sys::Z_OK, "deflateInit2");
            if let Some([good, lazy, nice, chain]) = self.tune {
                let rc = libz_sys::deflateTune(&raw mut *s, good, lazy, nice, chain);
                assert_eq!(rc, libz_sys::Z_OK, "deflateTune");
            }
            let mut out = Vec::new();
            let step = if self.flush_every > 0 { self.flush_every } else { data.len().max(1) };
            for (k, piece) in data.chunks(step).enumerate() {
                feed(&mut s, piece, libz_sys::Z_NO_FLUSH, &mut out);
                if self.flush_every > 0 && (k + 1) * step < data.len() {
                    feed(&mut s, &[], self.flush, &mut out);
                }
            }
            for t in self.tail.chars() {
                let mode = match t {
                    'P' => libz_sys::Z_PARTIAL_FLUSH,
                    'S' => libz_sys::Z_SYNC_FLUSH,
                    _ => libz_sys::Z_FULL_FLUSH,
                };
                feed(&mut s, &[], mode, &mut out);
            }
            feed(&mut s, &[], libz_sys::Z_FINISH, &mut out);
            libz_sys::deflateEnd(&raw mut *s);
            out
        }
    }
}

unsafe extern "C" fn alloc(_: *mut std::ffi::c_void, n: u32, size: u32) -> *mut std::ffi::c_void {
    unsafe { libc::calloc(n as usize, size as usize) }
}

unsafe extern "C" fn free(_: *mut std::ffi::c_void, p: *mut std::ffi::c_void) {
    unsafe { libc::free(p) }
}

fn zeroed_stream() -> libz_sys::z_stream {
    libz_sys::z_stream {
        next_in: std::ptr::null_mut(),
        avail_in: 0,
        total_in: 0,
        next_out: std::ptr::null_mut(),
        avail_out: 0,
        total_out: 0,
        msg: std::ptr::null_mut(),
        state: std::ptr::null_mut(),
        zalloc: alloc,
        zfree: free,
        opaque: std::ptr::null_mut(),
        data_type: 0,
        adler: 0,
        reserved: 0,
    }
}

unsafe fn feed(s: &mut libz_sys::z_stream, data: &[u8], flush: i32, out: &mut Vec<u8>) {
    s.next_in = data.as_ptr().cast_mut();
    s.avail_in = data.len() as u32;
    loop {
        let mut buf = [0u8; 16384];
        s.next_out = buf.as_mut_ptr();
        s.avail_out = buf.len() as u32;
        let rc = unsafe { libz_sys::deflate(s, flush) };
        assert!(rc >= 0 || rc == libz_sys::Z_BUF_ERROR, "deflate: {rc}");
        let n = buf.len() - s.avail_out as usize;
        out.extend(&buf[..n]);
        if s.avail_out > 0 {
            return;
        }
    }
}

/// A raw deflate stream with the usual settings.
pub fn deflate(data: &[u8]) -> Vec<u8> {
    DEFLATE.run(data)
}

pub fn deflate_level(data: &[u8], level: i32) -> Vec<u8> {
    Deflate { level, ..DEFLATE }.run(data)
}

pub fn bzip2(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; data.len() + data.len() / 100 + 1000];
    unsafe {
        let mut s: bzip2_sys::bz_stream = std::mem::zeroed();
        assert_eq!(bzip2_sys::BZ2_bzCompressInit(&raw mut s, 9, 0, 0), bzip2_sys::BZ_OK);
        s.next_in = data.as_ptr() as *mut _;
        s.avail_in = data.len() as u32;
        s.next_out = out.as_mut_ptr().cast();
        s.avail_out = out.len() as u32;
        assert_eq!(bzip2_sys::BZ2_bzCompress(&raw mut s, bzip2_sys::BZ_FINISH), bzip2_sys::BZ_STREAM_END);
        let left = s.avail_out as usize;
        bzip2_sys::BZ2_bzCompressEnd(&raw mut s);
        out.truncate(out.len() - left);
    }
    out
}

/// An LZMA entry's data: the zip header (version, properties), then the raw
/// stream with its end marker.
pub fn lzma(data: &[u8]) -> Vec<u8> {
    lzma_with(data, None)
}

/// The same with another dictionary size in the properties.
pub fn lzma_with(data: &[u8], dictionary: Option<u32>) -> Vec<u8> {
    unsafe {
        let mut options: lzma_sys::lzma_options_lzma = std::mem::zeroed();
        assert_eq!(lzma_sys::lzma_lzma_preset(&raw mut options, 6), 0);
        let filters = [
            lzma_sys::lzma_filter { id: lzma_sys::LZMA_FILTER_LZMA1, options: (&raw mut options).cast() },
            lzma_sys::lzma_filter { id: lzma_sys::LZMA_VLI_UNKNOWN, options: std::ptr::null_mut() },
        ];
        let mut props = [0u8; 5];
        assert_eq!(lzma_sys::lzma_properties_encode(filters.as_ptr(), props.as_mut_ptr()), lzma_sys::LZMA_OK);
        if let Some(d) = dictionary {
            props[1..].copy_from_slice(&d.to_le_bytes());
        }
        let mut body = vec![0u8; data.len() * 2 + 4096];
        let mut n = 0;
        let rc = lzma_sys::lzma_raw_buffer_encode(
            filters.as_ptr(),
            std::ptr::null(),
            data.as_ptr(),
            data.len(),
            body.as_mut_ptr(),
            &raw mut n,
            body.len(),
        );
        assert_eq!(rc, lzma_sys::LZMA_OK, "lzma");
        let mut out = vec![9, 4, 5, 0];
        out.extend(props);
        out.extend(&body[..n]);
        out
    }
}

/// One entry as it stands in the file; nothing is recompressed.
#[derive(Clone)]
pub struct Entry {
    pub name: Vec<u8>,
    pub flags: u16,
    pub method: u16,
    pub comp: Vec<u8>,
    pub plain: Vec<u8>,
}

impl Entry {
    pub fn new(name: impl AsRef<[u8]>, flags: u16, method: u16, comp: Vec<u8>, plain: &[u8]) -> Self {
        Entry { name: name.as_ref().to_vec(), flags, method, comp, plain: plain.to_vec() }
    }

    pub fn deflated(name: impl AsRef<[u8]>, plain: &[u8]) -> Self {
        Entry::new(name, 0, DEFLATED, deflate(plain), plain)
    }

    pub fn stored(name: impl AsRef<[u8]>, plain: &[u8]) -> Self {
        Entry::new(name, 0, STORED, plain.to_vec(), plain)
    }
}

fn u16s(out: &mut Vec<u8>, v: &[u16]) {
    v.iter().for_each(|x| out.extend(x.to_le_bytes()));
}

fn u32s(out: &mut Vec<u8>, v: &[u32]) {
    v.iter().for_each(|x| out.extend(x.to_le_bytes()));
}

fn end_record(out: &mut Vec<u8>, entries: usize, start: usize, comment: &[u8]) {
    let size = (out.len() - start) as u32;
    u32s(out, &[0x0605_4B50]);
    u16s(out, &[0, 0, entries as u16, entries as u16]);
    u32s(out, &[size, start as u32]);
    u16s(out, &[comment.len() as u16]);
    out.extend(comment);
}

/// What odd writers do: bytes before the archive and between entries (offsets
/// still right), a local time or central flags that differ from the other
/// header, a wrong CRC.
#[derive(Clone, Copy, Default)]
pub struct Odd<'a> {
    pub comment: &'a [u8],
    pub prefix: &'a [u8],
    pub between: &'a [u8],
    pub local_time: u16,
    pub crc_xor: u32,
    pub central_flags_xor: u16,
}

pub fn raw_zip(entries: &[Entry]) -> Vec<u8> {
    odd_zip(entries, Odd::default())
}

pub fn odd_zip(entries: &[Entry], odd: Odd) -> Vec<u8> {
    let mut out = odd.prefix.to_vec();
    let mut central = Vec::new();
    for (k, e) in entries.iter().enumerate() {
        if k > 0 {
            out.extend(odd.between);
        }
        let offset = out.len() as u32;
        let sizes = [crc32(&e.plain) ^ odd.crc_xor, e.comp.len() as u32, e.plain.len() as u32];
        u32s(&mut out, &[0x0403_4B50]);
        u16s(&mut out, &[20, e.flags, e.method, odd.local_time, 33]);
        u32s(&mut out, &sizes);
        u16s(&mut out, &[e.name.len() as u16, 0]);
        out.extend(&e.name);
        out.extend(&e.comp);
        u32s(&mut central, &[0x0201_4B50]);
        u16s(&mut central, &[20, 20, e.flags ^ odd.central_flags_xor, e.method, 0, 33]);
        u32s(&mut central, &sizes);
        u16s(&mut central, &[e.name.len() as u16, 0, 0, 0, 0]);
        u32s(&mut central, &[0, offset]);
        central.extend(&e.name);
    }
    let start = out.len();
    out.extend(central);
    end_record(&mut out, entries.len(), start, odd.comment);
    out
}

/// A part for `Writer`.
pub struct Part<'a> {
    pub name: &'a str,
    pub data: &'a [u8],
    pub method: u16,
    pub level: i32,
    pub attributes: u32,
}

/// Writes a zip the way Python's zipfile does (python-docx and many other
/// tools use it), on every system as on Linux.
#[derive(Clone, Copy, Default)]
pub struct Writer<'a> {
    pub comment: &'a [u8],
    /// Sizes and CRC after the data, as when writing to a pipe.
    pub descriptors: bool,
    /// Zip64 sizes in every local header, though the parts are small.
    pub zip64: bool,
}

/// 2024-01-02 03:04:06
const TIME: u16 = (3 << 11) | (4 << 5) | 3;
const DATE: u16 = ((2024 - 1980) << 9) | (1 << 5) | 2;

impl Writer<'_> {
    pub fn write(&self, parts: &[Part]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for p in parts {
            let comp = match p.method {
                DEFLATED => deflate_level(p.data, p.level),
                BZIP2 => bzip2(p.data),
                LZMA => lzma(p.data),
                _ => p.data.to_vec(),
            };
            let mut flags = if p.name.is_ascii() { 0 } else { 0x800 };
            if p.method == LZMA {
                flags |= 2;
            }
            if self.descriptors {
                flags |= 8;
            }
            let mut version = match p.method {
                BZIP2 => 46,
                LZMA => 63,
                _ => 20,
            };
            if self.zip64 {
                version = version.max(45);
            }
            let sizes = [crc32(p.data), comp.len() as u32, p.data.len() as u32];
            let local = if self.descriptors { [0; 3] } else { sizes };
            let offset = out.len() as u32;
            u32s(&mut out, &[0x0403_4B50]);
            u16s(&mut out, &[version, flags, p.method, TIME, DATE]);
            u32s(&mut out, &if self.zip64 { [local[0], u32::MAX, u32::MAX] } else { local });
            u16s(&mut out, &[p.name.len() as u16, if self.zip64 { 20 } else { 0 }]);
            out.extend(p.name.as_bytes());
            if self.zip64 {
                u16s(&mut out, &[1, 16]);
                u32s(&mut out, &[local[2], 0, local[1], 0]);
            }
            out.extend(&comp);
            if self.descriptors {
                u32s(&mut out, &[0x0807_4B50, sizes[0], sizes[1]]);
                u32s(&mut out, if self.zip64 { &[0][..] } else { &[] });
                u32s(&mut out, &[sizes[2]]);
                u32s(&mut out, if self.zip64 { &[0][..] } else { &[] });
            }
            u32s(&mut central, &[0x0201_4B50]);
            u16s(&mut central, &[version | (3 << 8), version, flags, p.method, TIME, DATE]);
            u32s(&mut central, &sizes);
            u16s(&mut central, &[p.name.len() as u16, 0, 0, 0, 0]);
            u32s(&mut central, &[p.attributes, offset]);
            central.extend(p.name.as_bytes());
        }
        let start = out.len();
        out.extend(central);
        end_record(&mut out, parts.len(), start, self.comment);
        out
    }
}

/// Every deflated part with the usual settings.
pub fn zip(parts: &[(&str, &[u8])]) -> Vec<u8> {
    zip_as(parts, DEFLATED, b"")
}

pub fn zip_as(parts: &[(&str, &[u8])], method: u16, comment: &[u8]) -> Vec<u8> {
    let parts: Vec<Part> =
        parts.iter().map(|(name, data)| Part { name, data, method, level: 6, attributes: 0o600 << 16 }).collect();
    Writer { comment, ..Default::default() }.write(&parts)
}

/// (name, compressed bytes, method) of every entry, from the central directory.
pub fn entries(zip: &[u8]) -> Vec<(String, Vec<u8>, u16)> {
    let u16_at = |i: usize| u16::from_le_bytes([zip[i], zip[i + 1]]) as usize;
    let u32_at = |i: usize| u32::from_le_bytes(zip[i..i + 4].try_into().unwrap()) as usize;
    let end = (0..=zip.len() - 22).rev().find(|&i| zip[i..].starts_with(b"PK\x05\x06")).expect("not a zip");
    let mut at = u32_at(end + 16);
    let mut out = Vec::new();
    for _ in 0..u16_at(end + 10) {
        let (name, size, local) = (&zip[at + 46..at + 46 + u16_at(at + 28)], u32_at(at + 20), u32_at(at + 42));
        let data = local + 30 + u16_at(local + 26) + u16_at(local + 28);
        out.push((String::from_utf8_lossy(name).into_owned(), zip[data..data + size].to_vec(), u16_at(at + 10) as u16));
        at += 46 + u16_at(at + 28) + u16_at(at + 30) + u16_at(at + 32);
    }
    out
}
