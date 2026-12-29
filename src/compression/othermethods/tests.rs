use std::iter;

use super::*;

const TEXT: &[u8] = b"one two three one two three one two three four";

fn lzma(preset: &str, data: &[u8]) -> Vec<u8> {
    // version 9.20, 5 bytes of properties: lc=3 lp=0 pb=2, 64 KiB dictionary
    compress(&format!("lzma-{preset}-091405005d00000100"), data).unwrap()
}

#[test]
fn every_codec_comes_back() {
    for codec in ["bzip2-1", "bzip2-9"] {
        assert_eq!(decompress(METHOD_BZIP2, &compress(codec, TEXT).unwrap(), 1000).unwrap(), TEXT);
    }
    for preset in ["0", "6", "9", "6e"] {
        assert_eq!(decompress(METHOD_LZMA, &lzma(preset, TEXT), 1000).unwrap(), TEXT);
    }
    let long: Vec<u8> = (0..300_000_u32).flat_map(|i| (i % 7919).to_le_bytes()).collect();
    assert_eq!(decompress(METHOD_LZMA, &lzma("1", &long), long.len()).unwrap(), long);
    assert_eq!(decompress(METHOD_BZIP2, &compress("bzip2-1", &long).unwrap(), long.len()).unwrap(), long);
}

#[test]
fn damaged_streams_are_errors() {
    let bz = compress("bzip2-9", TEXT).unwrap();
    let lz = lzma("6", TEXT);
    let changed = |data: &[u8], at: usize| {
        let mut bytes = data.to_vec();
        bytes[at] ^= 0xFF;
        bytes
    };
    for (method, comp, limit) in [
        (METHOD_BZIP2, &bz[..bz.len() - 4], 1000), // cut short
        (METHOD_BZIP2, &changed(&bz, 12), 1000),
        (METHOD_BZIP2, &bz, 10), // more than it said
        (METHOD_LZMA, &lz, 10),
        (METHOD_LZMA, &changed(&lz, 9), 1000), // the first byte of the stream is 0
        (METHOD_LZMA, &lz[..3], 1000),
        (METHOD_LZMA, &lz[..8], 1000),
        (METHOD_LZMA, &[9, 20, 6, 0, 0x5D, 0, 0, 1, 0, 0], 1000), // 6 bytes of properties
        (METHOD_LZMA, &[9, 20, 5, 0, 225, 0, 0, 1, 0], 1000),     // no such lc/lp/pb
        (METHOD_LZMA, &[9, 20, 5, 0, 13, 0, 0, 1, 0], 1000),      // lc + lp over 4
        (METHOD_LZMA, &[9, 20, 5, 0, 0x5D, 0, 0, 0, 0x7F], 1000), // a dictionary of 2 GiB
        (99, &bz, 1000),
    ] {
        assert!(decompress(method, comp, limit).is_err(), "{method} {comp:02x?} {limit}");
    }
}

#[test]
fn only_real_codec_names_compress() {
    for bad in [
        "",
        "bzip2-0",
        "bzip2-10",
        "bzip2-",
        "lzma-",
        "lzma-x-091405005d00000100",
        "lzma-6",
        "lzma-6x-091405005d00000100",
        "lzma-6-0914",
        "lzma-6-091405005D00000100",
        "deflate-6",
        "lzma-6-091405005d0000010", // an odd number of digits
        "lzma-6-09140500e100000100",
        "lzma-6-091405005d00000008", // a dictionary too large to compress with
    ] {
        assert!(compress(bad, TEXT).is_err(), "{bad}");
    }
}

#[test]
fn the_codec_is_found_or_the_closest_comes_first() {
    let bz = compress("bzip2-3", TEXT).unwrap();
    assert_eq!(deduce(METHOD_BZIP2, TEXT, &bz).unwrap().0.as_deref(), Some("bzip2-3"));
    let (exact, near) = deduce(METHOD_BZIP2, TEXT, &[(&*bz), b"tail"].concat()).unwrap();
    assert_eq!((exact, near.len(), near[0].as_str()), (None, 9, "bzip2-3"));
    let lz = lzma("0", TEXT);
    let (found, tried) = deduce(METHOD_LZMA, TEXT, &[(&*lz), b"tail"].concat()).unwrap();
    assert_eq!((found, tried.len()), (None, 20));
    assert_eq!(candidates(8, &bz).unwrap(), Vec::<String>::new());
}

/// Data that does not get smaller: the output runs full many times.
#[test]
fn incompressible_data_comes_back() {
    let mut x = 1_u64;
    let next = || {
        x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        x.to_be_bytes()[0]
    };
    let data: Vec<u8> = iter::repeat_with(next).take(3 << 20).collect();
    for (method, comp) in [(METHOD_BZIP2, compress("bzip2-9", &data).unwrap()), (METHOD_LZMA, lzma("1", &data))] {
        assert!(decompress(method, &comp, data.len()).unwrap() == data, "{method}");
    }
}
