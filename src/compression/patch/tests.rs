use std::time::Instant;

use super::*;

#[test]
fn a_patch_rebuilds_what_was_wanted() {
    let long: Vec<u8> = (0..2000_u32).flat_map(u32::to_le_bytes).collect();
    let mut changed = long.clone();
    changed[3000] ^= 1;
    changed[5000] ^= 1;
    for (have, want) in [
        (&b""[..], &b""[..]),
        (b"", b"new"),
        (b"old", b""),
        (b"same", b"same"),
        (b"abcdef", b"abXdef"),
        (b"abcdef", b"abdef"),
        (&long, &changed),
        (&long, &long[8..]),
    ] {
        for patch in [make_patch(have, want), diff_patch(have, want), diff_patch_within(have, want, &mut 0)] {
            assert_eq!(apply_patch(have, &patch).unwrap(), want);
        }
    }
}

#[test]
fn damaged_patches_are_errors() {
    for (bad, why) in [
        (&b"ZR2\x08"[..], "not a zippy residual"),
        (b"ZR1\x88", "truncated"),
        (b"ZR1\x07\x05ab", "past its data"),
        (b"ZR1\x0b\x00", "past its data"), // skips 5 of 4 bytes
        (b"ZR1\x0a", "past the model's output"),
        (b"ZR1\x04", "whole model output"),
    ] {
        assert!(apply_patch(b"have", bad).unwrap_err().message.contains(why), "{bad:02x?}");
    }
}

#[test]
fn numbers_of_any_size() {
    for n in [0, 1, 127, 128, 300, u64::from(u32::MAX), u64::MAX] {
        let mut bytes = Vec::new();
        varint(n, &mut bytes);
        assert_eq!(read_varint(&bytes, 0).unwrap(), (n, bytes.len()));
    }
    // more digits than 64 bits: read to its end, never a panic
    assert_eq!(read_varint(&[[0x80; 20].as_slice(), &[1]].concat(), 0).unwrap().1, 21);
}

#[test]
fn low_entropy_regions_skip_the_quadratic_diff() {
    // two 120 KB regions of two byte values: the matcher would compare ~7e9 pairs
    let old: Vec<u8> = (0..120_000).map(|i| if i % 7 == 0 { b'a' } else { b'b' }).collect();
    let new: Vec<u8> = (0..120_000).map(|i| if i % 5 == 0 { b'a' } else { b'b' }).collect();
    assert!(diff_work(&old, &new) > DIFF_WORK);
    let start = Instant::now();
    let patch = diff_patch(&old, &new);
    assert!(start.elapsed().as_secs() < 5);
    assert_eq!(apply_patch(&old, &patch).unwrap(), new);
    // ordinary gaps (zip headers) still get a real diff
    let x = b"PK\x03\x04 header bytes of an entry, version 20".repeat(20);
    let mut y = x.clone();
    y[100] ^= 1;
    assert!(diff_work(&x, &y) < DIFF_WORK);
    assert!(diff_patch(&x, &y).len() < 40);
}

#[test]
fn many_pieces_of_one_document_share_a_diff_budget() {
    let old = vec![7_u8; 14_000];
    let mut new = old.clone();
    new.push(8);
    let mut left = DOC_DIFF_WORK;
    let mut paid = 0;
    for _ in 0..100 {
        let before = left;
        let patch = diff_patch_within(&old, &new, &mut left);
        assert_eq!(apply_patch(&old, &patch).unwrap(), new);
        if left < before {
            paid += 1;
        }
    }
    // 14,000 * 14,001 pairs each: the budget pays for 8 real diffs, the rest are linear
    assert_eq!(paid, 8);
}

#[test]
fn one_byte_matches_do_not_make_the_diff_cubic() {
    // a = x1 x2 ..., b = x1 y x2 y ...: every pass finds a one-byte match
    let old: Vec<u8> = (0..60_000_u32).map(|i| i.to_le_bytes()[0] % 250).collect();
    let new: Vec<u8> = old.iter().flat_map(|&x| [x, 255]).collect();
    let start = Instant::now();
    let patch = diff_patch(&old, &new);
    let limit = if cfg!(coverage) { 600 } else { 60 };
    assert!(start.elapsed().as_secs() < limit, "{:?}", start.elapsed());
    assert_eq!(apply_patch(&old, &patch).unwrap(), new);
}

#[test]
fn roundtrip() {
    let old = b"hello world, this is a test of the patch".to_vec();
    let new = b"hello wurld, this is a tost of the patch!!".to_vec();
    for patch in [make_patch(&old, &new), diff_patch(&old, &new)] {
        assert_eq!(apply_patch(&old, &patch).unwrap(), new);
    }
}
