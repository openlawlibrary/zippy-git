use std::ptr;

use super::*;
use crate::compression::settings::{Engine, FlushMode, Settings};

/// zlib's own defaults, for a raw stream.
fn defaults(engine: Engine) -> Settings {
    Settings { engine, level: 6, memlevel: 8, wbits: 15, strategy: 0 }
}

fn packed(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut co = Deflater::new(&defaults(Engine::Zlib)).unwrap();
    co.compress(data, &mut out).unwrap();
    co.finish(&mut out).unwrap();
    out
}

/// Pointers mean zlib-ng 2.2.5; another release writes other bytes.
#[test]
fn zlib_ng_is_the_version_pointers_mean() {
    assert_eq!(zlib_ng_version(), "2.2.5");
}

#[test]
fn settings_zlib_does_not_have_are_errors() {
    for (engine, name) in [(Engine::Zlib, "deflateInit2"), (Engine::Ng, "zng_deflateInit2")] {
        let err = Deflater::new(&Settings { memlevel: 99, ..defaults(engine) }).err().unwrap();
        assert_eq!(err.message, format!("{name} failed: -2"));
    }
    assert!(Deflater::new(&defaults(Engine::Ng)).unwrap().tune([8, 4, 258, 32]).is_err());
}

#[test]
fn a_finished_compressor_takes_nothing_more() {
    let mut co = Deflater::new(&defaults(Engine::Ng)).unwrap();
    let mut out = Vec::new();
    co.finish(&mut out).unwrap();
    let n = out.len();
    assert!(co.compress(b"more", &mut out).is_err() && co.finish(&mut out).is_err() && co.try_clone().is_err());
    assert_eq!(out.len(), n);
}

#[test]
fn a_copy_goes_on_alone() {
    for engine in [Engine::Zlib, Engine::Ng] {
        let mut first = Deflater::new(&defaults(engine)).unwrap();
        let mut start = Vec::new();
        first.compress(b"start ", &mut start).unwrap();
        let mut second = first.try_clone().unwrap();
        for (co, rest) in [(&mut first, &b"one"[..]), (&mut second, b"two")] {
            let mut out = start.clone();
            co.compress(rest, &mut out).unwrap();
            co.finish(&mut out).unwrap();
            assert_eq!(inflate_raw(&out, 9, 100).unwrap(), ([b"start ", rest].concat(), true));
        }
    }
}

#[test]
fn unpacking_a_whole_a_cut_and_a_damaged_stream() {
    let data: Vec<u8> = (0..100_000_u32).flat_map(|i| (i * i).to_le_bytes()).collect();
    let comp = packed(&data);
    assert!(inflate_raw(&comp, 0, usize::MAX).unwrap() == (data.clone(), true), "whatever size was declared");
    let (half, ended) = inflate_raw(&comp[..comp.len() / 2], data.len(), usize::MAX).unwrap();
    assert!(!ended && data.starts_with(&half));
    assert_eq!(inflate_raw(b"", 10, 100).unwrap(), (Vec::new(), false));
    let err = inflate_raw(b"\x07", 10, 100).unwrap_err();
    assert_eq!(err.message, "Error -3 while decompressing data: invalid block type");
    assert!(inflate_raw(&comp, 0, 1000).unwrap_err().message.contains("far more"));
    assert_eq!(inflate::message(ptr::null()), "");
}

#[test]
fn block_ends_of_a_stream() {
    let mut out = Vec::new();
    let mut co = Deflater::new(&defaults(Engine::Zlib)).unwrap();
    for piece in [b"one".as_slice(), b"two"] {
        co.compress(piece, &mut out).unwrap();
        co.flush(FlushMode::Sync, &mut out).unwrap();
    }
    co.finish(&mut out).unwrap();
    let ends = scan_boundaries(&out, 6).unwrap();
    assert_eq!(ends, [3, 3, 6, 6, 6]);
    assert!(more_blocks_than(&out, 3).unwrap() && !more_blocks_than(&out, 5).unwrap());
    assert!(!more_blocks_than(b"\x07", 0).unwrap() && !more_blocks_than(&out[..3], 1).unwrap());

    // in pieces, and by a copy; nothing after the end counts
    let mut whole = BlockInflater::new(6).unwrap();
    let mut seen = whole.feed(&out[..4]).unwrap();
    let mut copy = whole.copy().unwrap();
    seen.extend(copy.feed(&out[4..]).unwrap());
    assert_eq!(seen, ends[..seen.len()]);
    assert!(copy.feed(b"more").unwrap().is_empty() && copy.feed(b"more").unwrap().is_empty());
    assert_eq!(whole.feed(b"").unwrap(), Vec::<u64>::new());
    BlockInflater::new(6).unwrap().feed(b"\x07").unwrap_err();
    // room for 3 of 6 bytes
    assert_eq!(BlockInflater::new(3).unwrap().feed(&out).unwrap()[..2], [3, 3]);

    assert_eq!(scan_boundaries(b"", 6).unwrap(), []);
    assert!(scan_boundaries(&out[..4], 6).is_err(), "cut short");
    assert!(scan_boundaries(&out, 1 << 40).is_err(), "no stream this small unpacks to that");
}
