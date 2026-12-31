use std::iter;

use super::*;
use crate::compression::settings::{Engine, parse_events};
use crate::compression::stream::compress;
use crate::limits::MAX_FIT_POINTS;

/// Text with some repetition, so that every setting compresses it differently.
fn sample(n: usize) -> Vec<u8> {
    let mut x = 1_u32;
    let mut out = Vec::new();
    while out.len() < n {
        x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        out.extend(format!("<w:t>word{} text</w:t>", (x >> 16) % 300).bytes());
    }
    out.truncate(n);
    out
}

fn settings(text: &str) -> Settings {
    Settings::parse(text).unwrap()
}

fn model(params: &str, events: &str) -> Model {
    let mut model = Model::bare(settings(params));
    if !events.is_empty() {
        model.events = parse_events(events).unwrap();
    }
    model
}

/// More empty blocks at one place than any flushes zlib knows would leave.
#[test]
fn a_fit_gives_up_on_a_run_of_empty_blocks() {
    let data = sample(50_000);
    let model = model("zlib-6-8-15-0", "20000S");
    let (mut at, mut target) = (0, compress(&data, &model).unwrap());
    while target[at..at + 4] != *b"\0\0\xff\xff" {
        at += 1;
    }
    target.splice(at + 4..at + 4, b"\0\0\0\xff\xff".repeat(4));
    assert_eq!(BlockEnds::scan(&target, to_u64(data.len())).unwrap().empty_inside()[&20_000], 5);
    assert!(fit(&data, &target, &model.settings).unwrap().is_none());
}

/// Blocks cut where these parameters would not cut them, with nothing flushed.
#[test]
fn a_fit_gives_up_on_other_parameters() {
    let data = sample(400_000);
    let written = |params: &str, events: &str| compress(&data, &model(params, events)).unwrap();
    for (params, events, base) in [
        ("zlib-1-8-15-0", "", "zlib-9-8-15-0"),
        ("zlib-6-9-15-0", "", "zlib-6-1-15-0"),
        ("zlib-6-1-15-0", "", "zlib-6-9-15-0"),
        ("ng-6-8-15-0", "100S", "zlib-6-8-15-0"),
    ] {
        let got = fit(&data, &written(params, events), &settings(base)).unwrap();
        assert!(got.is_none(), "{params} {events} as {base}");
    }
}

#[test]
fn a_fit_has_limits() {
    let data = sample(5000);
    let params = settings("zlib-6-8-15-0");
    assert!(fit(&data, b"\xff\xff\xff", &params).unwrap().is_none(), "no deflate stream");
    // one flush per byte: more points than a fit follows
    let events = vec!["1S"; limits::MAX_FIT_POINTS + 1].join(",");
    let cut = compress(&data, &model("zlib-6-8-15-0", &events)).unwrap();
    assert!(fit(&data, &cut, &params).unwrap().is_none());
    // many points in a large part: the budget of compressed bytes ends it
    let large = sample(2 << 20);
    let many = format!("{}{}", "8000S,8000F,".repeat(130), "8000S");
    let often = compress(&large, &model("zlib-6-8-15-0", &many)).unwrap();
    assert!(fit(&large, &often, &params).unwrap().is_none());
}

/// Streams of one compressor offered to another, or damaged near their end: a
/// fit says no, or gives a model that writes exactly this stream.
#[test]
fn a_fit_is_exact_or_none() {
    let data = sample(60_000);
    let all = ["zlib-1-1-15-0", "zlib-6-1-15-0", "zlib-6-8-15-0", "zlib-6-9-15-0", "ng-6-8-15-0", "zlib-6-8-9-2"];
    let mut exact = 0;
    for params in all {
        for events in ["", "10000S", "10000B,20000B", "10000SS,30000FF", "0S,30000PB", "60000S"] {
            let whole = compress(&data, &model(params, events)).unwrap();
            // the last block goes on with an empty one: still a stream of the same data
            let mut longer = compress(&data[..50_000], &model(params, "50000S")).unwrap();
            longer.truncate(longer.len() - 2);
            longer.extend(compress(&data[50_000..], &model("zlib-9-8-15-0", "")).unwrap());
            for target in [whole, longer] {
                for base in all {
                    let Some(model) = fit(&data, &target, &settings(base)).unwrap() else { continue };
                    assert!(compress(&data, &model).unwrap() == target, "{params} {events} as {base}");
                    exact += 1;
                }
            }
        }
    }
    assert!(exact >= 25, "{exact}");
}

/// The budget can run out at any point of a fit: then the answer is none, and
/// with enough it is the model.
#[test]
fn a_fit_ends_wherever_its_budget_does() {
    let data = sample(200_000);
    for (params, events) in
        [("zlib-6-1-15-0", "30000S,30000F,40000SS,60000P"), ("zlib-6-8-15-0", "1000B,100000B,60000B")]
    {
        let model = model(params, events);
        let target = compress(&data, &model).unwrap();
        let mut found = Vec::new();
        for work in (0..4_000_000).step_by(16_411) {
            let blocks = BlockEnds::scan(&target, to_u64(data.len())).unwrap();
            let got = fit_within(&data, &target, &model.settings, Points::of_flushes(&blocks), work).unwrap();
            assert!(got.as_ref().is_none_or(|fitted| compress(&data, fitted).unwrap() == target));
            found.push(got.is_some());
        }
        assert!(!found[0] && found[found.len() - 1] && found.is_sorted(), "more budget never finds less");
    }
}

// --- blocks that were only cut early ---

/// Text without repetition longer than chance gives.
fn letters(n: usize) -> Vec<u8> {
    let mut x = 7_u32;
    iter::repeat_with(|| {
        x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        b"etaoin shrdlu<>/"[to_usize(x >> 20) % 16]
    })
    .take(n)
    .collect()
}

/// Settings of zlib that differ in the level and memLevel only.
fn zlib(level: i32, memlevel: i32) -> Settings {
    Settings { engine: Engine::Zlib, level, memlevel, wbits: 15, strategy: 0 }
}

fn compressed(data: &[u8], breaks: &[u64], settings: &Settings) -> Vec<u8> {
    let events = breaks.iter().map(|&at| Event { at, modes: vec![FlushMode::Block] }).collect();
    compress(data, &Model { settings: *settings, events }).unwrap()
}

fn with_breaks(data: &[u8], breaks: &[u64], level: i32) -> Vec<u8> {
    compressed(data, breaks, &zlib(level, 8))
}

#[test]
fn forced_breaks_are_found_again() {
    let data = letters(400_000);
    for breaks in [&[][..], &[1000], &[1000, 1001, 250_000], &[399_999]] {
        let target = with_breaks(&data, breaks, 6);
        assert_eq!(fit_breaks(&data, &target, &zlib(6, 8)).unwrap().as_deref(), Some(breaks));
    }
}

#[test]
fn another_compressors_breaks_are_not_forced() {
    let data = letters(400_000);
    let level_9 = with_breaks(&data, &[1000], 9);
    assert_eq!(fit_breaks(&data, &level_9, &zlib(1, 8)).unwrap(), None);
    // the same block ends, other bytes in between
    assert_eq!(fit_breaks(&data, &with_breaks(&data, &[], 1), &zlib(9, 8)).unwrap(), None);
    // blocks of memLevel 9 end later than those of memLevel 1, and the reverse
    for (theirs, ours) in [(9, 1), (1, 9)] {
        let target = compressed(&data, &[], &zlib(6, theirs));
        assert_eq!(fit_breaks(&data, &target, &zlib(6, ours)).unwrap(), None);
    }
    assert_eq!(fit_breaks(&data, b"\xff\xff", &zlib(6, 8)).unwrap(), None, "no deflate stream");
}

#[test]
fn a_fit_of_breaks_has_limits() {
    let data = letters(3 << 20);
    let many: Vec<u64> = (1..=to_u64(MAX_FIT_POINTS) + 1).map(|i| i * 10).collect();
    assert_eq!(fit_breaks(&data, &with_breaks(&data, &many, 6), &zlib(6, 8)).unwrap(), None);
    // each round compresses from the last break on: the budget ends it
    let some: Vec<u64> = (1..=2000).map(|i| i * 1500).collect();
    assert_eq!(fit_breaks(&data, &with_breaks(&data, &some, 6), &zlib(6, 8)).unwrap(), None);
}

/// The budget can run out at any point of a fit: then the answer is none.
#[test]
fn a_fit_of_breaks_ends_wherever_its_budget_does() {
    let data = letters(400_000);
    let breaks = [1000, 150_000, 300_000];
    let target = with_breaks(&data, &breaks, 6);
    let mut found = Vec::new();
    for work in (0..4_000_000).step_by(16_411) {
        let blocks = BlockEnds::scan(&target, to_u64(data.len())).unwrap();
        let got = fit_within(&data, &target, &zlib(6, 8), Points::of_breaks(&blocks), work).unwrap();
        assert!(got.as_ref().is_none_or(|fitted| compress(&data, fitted).unwrap() == target));
        found.push(got.is_some());
    }
    assert!(!found[0] && found[found.len() - 1] && found.is_sorted(), "more budget never finds less");
}
