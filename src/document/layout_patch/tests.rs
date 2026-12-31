use super::*;

/// Two entries of 4 bytes, "head" before each and "tail" after them.
const WRITTEN: &[u8] = b"headAAAAheadBBBBtail";
const REGIONS: [Range<usize>; 2] = [4..8, 12..16];

fn written() -> Archive {
    Archive { bytes: WRITTEN.to_vec(), regions: REGIONS.to_vec() }
}

#[track_caller]
fn rebuilt(original: &[u8], regions: &[Range<usize>]) -> Vec<u8> {
    let patch = make_layout(original, regions, &written()).unwrap();
    assert_eq!(apply_layout(&written(), &patch).unwrap(), original);
    patch
}

#[test]
fn a_layout_patch_rebuilds_the_original() {
    rebuilt(WRITTEN, &REGIONS);
    rebuilt(b"HEADAAAA..BBBB", &[4..8, 10..14]);
    rebuilt(b"headBBBBheadAAAA", &[12..16, 4..8]); // another order
    let patch = rebuilt(b"headAAzzAAheadBBBBtail", &[4..10, 14..18]); // other data in an entry
    assert!(patch.windows(2).any(|w| w == b"zz"));
}

#[test]
fn entries_that_share_bytes_have_no_layout() {
    for regions in [[4..10, 8..12], [4..8, 18..22]] {
        make_layout(WRITTEN, &regions, &written()).unwrap_err();
    }
}

#[test]
fn damaged_layout_patches_are_errors() {
    for bad in [
        &b"ZL2"[..],
        b"ZL1",                             // no tail
        b"ZL1\x03\x01\x00",                 // no tail after an entry
        b"ZL1\x01\x00\x03",                 // an entry without what stands before it
        b"ZL1\x03\x01\x02\x03",             // entry 2 of 2
        b"ZL1\x03\x01\x00\x03\x01\x00\x03", // entry 0 twice
        b"ZL1\x03\x09\x00\x03",             // no such kind
        b"ZL1\x00\x05ab",                   // a patch longer than the file
        b"ZL1\x03\x02\x00\x05ab",
        b"ZL1\x03\x01",
    ] {
        assert!(apply_layout(&written(), bad).is_err(), "{bad:02x?}");
    }
}
