//! Running a compressor over a part, with flushes at given places. Every
//! deflate stream here is written, compared and scored through this one loop.
//!
//! The output goes to a sink as it is produced; the sink returns false to stop
//! early (a comparison with the original stops at the first difference).

use crate::compression::settings::{Event, Model};
use crate::compression::zlib::Deflater;
use crate::num::to_usize;
use crate::util::{Error, Result, common_prefix};

/// Input is fed to compressors in pieces of this size.
pub const STREAM_CHUNK: usize = 1 << 16;

/// Receives the output piece by piece; returns false to stop.
pub type Sink<'data> = &'data mut dyn FnMut(&[u8]) -> bool;

/// Runs one step of a compressor on an emptied `buf` and hands what it wrote,
/// if anything, to the sink. False when the sink wants no more.
fn step<F: FnOnce(&mut Vec<u8>) -> Result<()>>(buf: &mut Vec<u8>, sink: Sink, work: F) -> Result<bool> {
    buf.clear();
    work(buf)?;
    Ok(buf.is_empty() || sink(buf))
}

/// Feeds `data` to `deflater` in pieces of `chunk` bytes and makes the flushes
/// of `events`. The stream is left open. False when the sink stopped it.
pub fn run(deflater: &mut Deflater, data: &[u8], events: &[Event], chunk: usize, sink: Sink) -> Result<bool> {
    let mut buf = Vec::with_capacity(chunk);
    let mut rest = data;
    let mut at = 0_usize;
    for event in events {
        let (before, after) = to_usize(event.at)
            .checked_sub(at)
            .and_then(|gap| rest.split_at_checked(gap))
            .ok_or_else(|| Error::new(format!("flush at {} out of order or past the end of the data", event.at)))?;
        for piece in before.chunks(chunk) {
            if !step(&mut buf, sink, |out| deflater.compress(piece, out))? {
                return Ok(false);
            }
        }
        for &mode in &event.modes {
            if !step(&mut buf, sink, |out| deflater.flush(mode, out))? {
                return Ok(false);
            }
        }
        rest = after;
        at += before.len();
    }
    for piece in rest.chunks(chunk) {
        if !step(&mut buf, sink, |out| deflater.compress(piece, out))? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The whole raw deflate stream that a fresh `deflater` writes for `data` with
/// the flushes of `events`. False when the sink stopped it.
pub fn stream(mut deflater: Deflater, data: &[u8], events: &[Event], sink: Sink) -> Result<bool> {
    Ok(run(&mut deflater, data, events, STREAM_CHUNK, sink)?
        && step(&mut Vec::new(), sink, |out| deflater.finish(out))?)
}

/// The whole stream in memory.
pub fn stream_to_vec(deflater: Deflater, data: &[u8], events: &[Event]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len() / 3 + 64);
    stream(deflater, data, events, &mut |bytes| {
        out.extend_from_slice(bytes);
        true
    })?;
    Ok(out)
}

/// The whole stream `model` writes for `data`.
pub fn compress(data: &[u8], model: &Model) -> Result<Vec<u8>> {
    stream_to_vec(Deflater::new(&model.settings)?, data, &model.events)
}

/// A sink that compares against `target` and stops at the first difference.
pub struct Compare<'target> {
    /// The bytes the stream should have.
    pub target: &'target [u8],
    /// How many bytes agreed so far; never more than `target` has.
    pub pos: usize,
    /// A difference was found.
    pub diverged: bool,
    /// `matching_prefix`'s answer once the stream stops.
    pub prefix: usize,
}

impl<'target> Compare<'target> {
    /// A comparison that has seen nothing yet.
    pub fn new(target: &'target [u8]) -> Self {
        Compare { target, pos: 0, diverged: false, prefix: 0 }
    }

    /// Compare the next bytes of the stream; false when they differ.
    pub fn feed(&mut self, bytes: &[u8]) -> bool {
        let (_, wanted) = self.target.split_at(self.pos);
        if !wanted.starts_with(bytes) {
            self.prefix = self.pos + common_prefix(bytes, wanted);
            self.diverged = true;
            return false;
        }
        self.pos += bytes.len();
        self.prefix = self.pos;
        true
    }

    /// Whether every piece agreed and the stream is exactly `target`.
    pub fn matches(&self) -> bool {
        !self.diverged && self.pos == self.target.len()
    }
}

#[cfg(test)]
mod tests;
