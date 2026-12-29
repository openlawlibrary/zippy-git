use std::iter;

use super::*;
use crate::compression::profiles;
use crate::limits::MAX_FIT_POINTS;
use crate::num::{to_u64, to_usize};

fn sample(n: usize) -> Vec<u8> {
    let mut x = 7_u32;
    iter::repeat_with(|| {
        x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        b"etaoin shrdlu<>/"[to_usize(x >> 20) % 16]
    })
    .take(n)
    .collect()
}

fn with_breaks(data: &[u8], breaks: &[u64], level: i32) -> Vec<u8> {
    let mut out = Vec::new();
    let all = stream_with_breaks(data, breaks, level, 8, 0, &mut |bytes| {
        out.extend_from_slice(bytes);
        true
    });
    assert!(all.unwrap());
    out
}

#[test]
fn forced_breaks_are_found_again() {
    let data = sample(400_000);
    for breaks in [&[][..], &[1000], &[1000, 1001, 250_000], &[399_999]] {
        let target = with_breaks(&data, breaks, 6);
        assert_eq!(fit_breaks(&data, &target, to_u64(data.len()), 6, 8, 0).unwrap().as_deref(), Some(breaks));
    }
}

#[test]
fn another_compressors_breaks_are_not_forced() {
    let data = sample(400_000);
    let n = to_u64(data.len());
    let level_9 = with_breaks(&data, &[1000], 9);
    assert_eq!(fit_breaks(&data, &level_9, n, 1, 8, 0).unwrap(), None);
    // the same block ends, other bytes in between
    assert_eq!(fit_breaks(&data, &with_breaks(&data, &[], 1), n, 9, 8, 0).unwrap(), None);
    // blocks of memLevel 9 end later than those of memLevel 1, and the reverse
    for (theirs, ours) in [(9, 1), (1, 9)] {
        let mut target = Vec::new();
        let profile = profiles::parse_spec(&format!("zlib-6-{theirs}-15-0")).unwrap();
        target.extend(profiles::compress_entry(&data, &profile, &Breaks::None).unwrap());
        assert_eq!(fit_breaks(&data, &target, n, 6, ours, 0).unwrap(), None);
    }
    assert_eq!(fit_breaks(&data, b"\xff\xff", n, 6, 8, 0).unwrap(), None, "no deflate stream");
}

#[test]
fn a_fit_of_breaks_has_limits() {
    let data = sample(3 << 20);
    let n = to_u64(data.len());
    let many: Vec<u64> = (1..=to_u64(MAX_FIT_POINTS) + 1).map(|i| i * 10).collect();
    assert_eq!(fit_breaks(&data, &with_breaks(&data, &many, 6), n, 6, 8, 0).unwrap(), None);
    // each round compresses from the last break on: the budget ends it
    let some: Vec<u64> = (1..=2000).map(|i| i * 1500).collect();
    assert_eq!(fit_breaks(&data, &with_breaks(&data, &some, 6), n, 6, 8, 0).unwrap(), None);
}

#[test]
fn breaks_out_of_order_and_a_reader_that_stops() {
    let data = sample(300_000);
    for bad in [&[5000, 4000][..], &[300_001]] {
        stream_with_breaks(&data, bad, 6, 8, 0, &mut |_| true).unwrap_err();
    }
    let mut pieces = 0;
    stream_with_breaks(&data, &[150_000], 6, 8, 0, &mut |_| {
        pieces += 1;
        true
    })
    .unwrap();
    for stop in 1..=pieces {
        let mut seen = 0;
        assert!(
            !stream_with_breaks(&data, &[150_000], 6, 8, 0, &mut |_| {
                seen += 1;
                seen < stop
            })
            .unwrap()
        );
    }
}

/// The budget can run out at any point of a fit: then the answer is none.
#[test]
fn a_fit_ends_wherever_its_budget_does() {
    let data = sample(400_000);
    let breaks = [1000, 150_000, 300_000];
    let target = with_breaks(&data, &breaks, 6);
    let mut found = Vec::new();
    for work in (0..4_000_000).step_by(16_411) {
        let got = fit_within(&data, &target, to_u64(data.len()), (6, 8, 0), work).unwrap();
        assert!(got.as_ref().is_none_or(|fitted| *fitted == breaks));
        found.push(got.is_some());
    }
    assert!(!found[0] && found[found.len() - 1] && found.is_sorted(), "more budget never finds less");
}
