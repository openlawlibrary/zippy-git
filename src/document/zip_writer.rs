//! The one zip writer. Smudge writes documents with it; clean runs it on the
//! original's compressed bytes, and records what differs as a layout patch.

use std::borrow::Cow;
use std::ops::Range;

use crate::num::{to_u16, to_u32, to_u64};
use crate::pointer::{DataDescriptor, Entry};
use crate::util::{Error, Result};

/// The four bytes before each entry's data: a local file header.
pub const SIG_LFH: u32 = 0x0403_4B50;
/// The four bytes before each record of the central directory.
pub const SIG_CFH: u32 = 0x0201_4B50;
/// The four bytes before the record that ends the archive.
pub const SIG_EOCD: u32 = 0x0605_4B50;
/// The four bytes a data descriptor may start with.
pub const SIG_DD: u32 = 0x0807_4B50;
/// The zip method number of data that is not compressed.
pub const METHOD_STORE: u16 = 0;
/// The zip method number of deflate.
pub const METHOD_DEFLATE: u16 = 8;

/// A deflate stream of no bytes, as compressors write it.
pub const EMPTY_DEFLATE: &[u8] = b"\x03\x00";

/// The data of a folder's entry: nothing, compressed with `method`.
pub fn dir_data(method: u16) -> &'static [u8] {
    if method == METHOD_DEFLATE { EMPTY_DEFLATE } else { b"" }
}

/// What the writer is handed for an entry.
pub struct Content<'data> {
    /// the bytes as they stand in the archive
    pub packed: Cow<'data, [u8]>,
    /// the checksum of the plain bytes
    pub crc: u32,
    /// the number of plain bytes
    pub unpacked: u64,
}

impl<'data> Content<'data> {
    /// Bytes the archive gives no checksum and size for: a folder's, or those
    /// of an entry that could not be unpacked (the layout patch has the real ones).
    pub fn unchecked(packed: &'data [u8]) -> Content<'data> {
        Content { packed: Cow::Borrowed(packed), crc: 0, unpacked: 0 }
    }
}

/// An archive as the writer made it.
pub struct Archive {
    /// the whole file
    pub bytes: Vec<u8>,
    /// where each entry's data is in it, in entry order
    pub regions: Vec<Range<usize>>,
}

/// Sizes and offsets from here on need zip64.
const ZIP64_FROM: u64 = 0xFFFF_FFFF;

/// The numbers in a row, two bytes each.
fn put_u16(out: &mut Vec<u8>, values: &[u16]) {
    out.extend(values.iter().flat_map(|value| value.to_le_bytes()));
}

/// The numbers in a row, four bytes each.
fn put_u32(out: &mut Vec<u8>, values: &[u32]) {
    out.extend(values.iter().flat_map(|value| value.to_le_bytes()));
}

/// The archive with these entries; `content` is asked for each in turn.
pub fn write_archive<'data>(
    entries: &[Entry],
    content: &mut dyn FnMut(usize, &Entry) -> Result<Content<'data>>,
    comment: &[u8],
) -> Result<Archive> {
    let mut out: Vec<u8> = Vec::new();
    let mut directory: Vec<u8> = Vec::new();
    let mut regions = Vec::with_capacity(entries.len());
    for (n, entry) in entries.iter().enumerate() {
        let header_at = to_u64(out.len());
        let data = content(n, entry)?;
        let packed = to_u64(data.packed.len());
        if packed >= ZIP64_FROM || data.unpacked >= ZIP64_FROM || header_at >= ZIP64_FROM {
            return Err(Error::new("zip64 is not supported (an entry or offset exceeds 4 GiB)".into()));
        }
        if n == 0 {
            // a guess, not a promise: never more than 1 GiB up front, and a
            // refusal is this document's failure, not the process's
            let guess = data.packed.len().saturating_mul(entries.len().min(4)).saturating_add(4096).min(1 << 30);
            out.try_reserve(guess).map_err(|_err| Error::new("not enough memory to rebuild the document".into()))?;
        }
        // the checksum and the sizes, as every record has them
        let numbers = [data.crc, to_u32(packed), to_u32(data.unpacked)];
        local_header(&mut out, entry, if entry.descriptor == DataDescriptor::None { numbers } else { [0; 3] });
        let start = out.len();
        out.extend_from_slice(&data.packed);
        regions.push(start..out.len());
        match entry.descriptor {
            DataDescriptor::None => {}
            DataDescriptor::Bare => put_u32(&mut out, &numbers),
            DataDescriptor::Signed => {
                put_u32(&mut out, &[SIG_DD]);
                put_u32(&mut out, &numbers);
            }
        }
        directory_line(&mut directory, entry, numbers, to_u32(header_at));
    }
    let directory_at = to_u64(out.len());
    if directory_at >= ZIP64_FROM || entries.len() >= 0xFFFF {
        return Err(Error::new("zip64 is not supported (too many entries or too large)".into()));
    }
    out.extend_from_slice(&directory);
    put_u32(&mut out, &[SIG_EOCD]);
    put_u16(&mut out, &[0, 0, to_u16(entries.len()), to_u16(entries.len())]);
    put_u32(&mut out, &[to_u32(to_u64(directory.len())), to_u32(directory_at)]);
    put_u16(&mut out, &[to_u16(comment.len())]);
    out.extend_from_slice(comment);
    Ok(Archive { bytes: out, regions })
}

/// The header in front of an entry's data; `numbers` are its checksum and sizes.
fn local_header(out: &mut Vec<u8>, entry: &Entry, numbers: [u32; 3]) {
    let header = &entry.lfh;
    put_u32(out, &[SIG_LFH]);
    put_u16(out, &[header.version_needed, header.flags, header.method, header.dos_time, header.dos_date]);
    put_u32(out, &numbers);
    put_u16(out, &[to_u16(entry.name_raw.len()), to_u16(header.extra.len())]);
    out.extend_from_slice(&entry.name_raw);
    out.extend_from_slice(&header.extra);
}

/// An entry's line in the central directory; its local header is at `header_at`.
fn directory_line(out: &mut Vec<u8>, entry: &Entry, numbers: [u32; 3], header_at: u32) {
    let (header, line) = (&entry.lfh, &entry.cd);
    put_u32(out, &[SIG_CFH]);
    put_u16(
        out,
        &[line.version_made_by, line.version_needed, header.flags, header.method, line.dos_time, line.dos_date],
    );
    put_u32(out, &numbers);
    // the 0 is the number of the disk the entry starts on
    let lengths = [to_u16(entry.name_raw.len()), to_u16(line.extra.len()), to_u16(line.comment.len())];
    put_u16(out, &lengths);
    put_u16(out, &[0, line.internal_attr]);
    put_u32(out, &[line.external_attr, header_at]);
    out.extend_from_slice(&entry.name_raw);
    out.extend_from_slice(&line.extra);
    out.extend_from_slice(&line.comment);
}

#[cfg(test)]
mod tests;
