use super::*;

/// Text with some repetition, so that every setting compresses it differently.
fn sample(n: usize) -> Vec<u8> {
    let mut x = 1u32;
    let mut out = Vec::new();
    while out.len() < n {
        x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        out.extend(format!("<w:t>word{} text</w:t>", (x >> 16) % 300).bytes());
    }
    out.truncate(n);
    out
}

fn model(params: &str, events: &str) -> Model {
    parse_model(params, events).unwrap()
}

/// `deduce` finds a model that writes the same stream as this one.
#[track_caller]
fn found(data: &[u8], params: &str, events: &str, hints: &[Model]) -> Model {
    let target = compress(data, &model(params, events)).unwrap();
    let got = deduce(data, &target, hints).unwrap().model;
    let got = got.unwrap_or_else(|| panic!("no model for {params} {events}"));
    assert!(compress(data, &got).unwrap() == target, "{} {}", got.params_text(), got.events_text());
    got
}

#[test]
fn a_compressor_is_found_whatever_it_flushed() {
    let data = sample(150_000);
    for (params, events) in [
        ("zlib-6-8-15-0", ""),
        ("zlib-1-7-15-0", "20000S"),
        ("ng-9-9-15-0", "20000F,30000F"),
        // more than one kind of flush: the simple guesses do not fit
        ("zlib-6-8-15-0", "20000S,30000F,40000S"),
        ("zlib-9-9-15-0", "20000P,30000S"),
        ("ng-6-8-15-0", "20000F,30000S,50000SF"),
        // before any data, and at its end
        ("zlib-6-8-15-0", "0S,20000F"),
    ] {
        let got = found(&data, params, events, &[]);
        assert_eq!(got.params_text().split('-').next(), params.split('-').next(), "{params} {events}");
    }
}

/// After a flush at the very end, the block before it is not the last one: that
/// must not hide which flush came in the middle.
#[test]
fn a_flush_in_the_middle_and_one_at_the_end() {
    for data in [sample(3000), sample(30_000)] {
        let n = data.len();
        for middle in ["S", "F", "SF"] {
            for end in ["S", "F", "P", "B", "PS"] {
                let events = format!("1000{middle},{}{end}", n - 1000);
                let got = found(&data, "zlib-6-8-15-0", &events, &[]);
                assert_eq!(got.events[0].1, middle, "{events}");
            }
        }
    }
}

/// More empty blocks at one place than any flushes zlib knows would leave.
#[test]
fn a_fit_gives_up_on_a_run_of_empty_blocks() {
    let data = sample(50_000);
    let m = model("zlib-6-8-15-0", "20000S");
    let (mut at, mut target) = (0, compress(&data, &m).unwrap());
    while target[at..at + 4] != *b"\0\0\xff\xff" {
        at += 1;
    }
    target.splice(at + 4..at + 4, b"\0\0\0\xff\xff".repeat(4));
    assert_eq!(structure(&target, data.len() as u64).unwrap().1[&20_000], 5);
    assert!(fit(&data, &target, &m.p).unwrap().is_none());
}

/// The full window is tried first; a smaller one when that comes close.
#[test]
fn a_smaller_window_is_found() {
    // nothing repeats at first, then 20,000 bytes twice, then 500 bytes twice
    let mut x = 5u32;
    let mut noise = |n: usize| -> Vec<u8> {
        let next = || {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (x >> 20) as u8 & 0x7F
        };
        std::iter::repeat_with(next).take(n).collect()
    };
    let (start, far, near) = (noise(120_000), noise(20_000), noise(500));
    let data = [&start[..], &far, &far, &near, &near].concat();
    assert_eq!(found(&data, "zlib-6-8-14-0", "", &[]).p.wbits, 14);
}

/// With a hint the part is fitted at once.
#[test]
fn a_hint_saves_the_search() {
    let data = sample(150_000);
    let hint = model("zlib-9-9-15-0", "");
    let got = found(&data, "zlib-9-9-15-0", "20000S,30000F,40000P", std::slice::from_ref(&hint));
    assert_eq!((got.params_text(), got.events_text()), (hint.params_text(), "20000S,30000F,40000P".into()));
}

/// A block ended early, or a flush after all the data, can change the very
/// first bytes, so only a hint finds it.
#[test]
fn a_hint_finds_what_no_first_guess_does() {
    let data = sample(150_000);
    let hint = model("zlib-6-8-15-0", "");
    for events in ["20000B", "20000B,30000S", "20000S,30000B,50000F", "150000PS"] {
        let got = found(&data, "zlib-6-8-15-0", events, std::slice::from_ref(&hint));
        assert_eq!(got.events_text(), events);
    }
}

/// Two compressors, one after the other: no model says that. The closest ones
/// come back, and a residual from the best of them rebuilds the stream.
#[test]
fn a_stream_no_model_writes_gets_the_closest_ones() {
    let data = sample(150_000);
    let (a, b) = data.split_at(70_000);
    let mut target = Vec::new();
    let mut first = new_co(&model("zlib-1-8-15-0", "").p).unwrap();
    first.compress(a, &mut target).unwrap();
    first.flush(Z_FULL_FLUSH, &mut target).unwrap();
    target.extend(compress(b, &model("zlib-9-8-15-0", "")).unwrap());
    let hints = [model("zlib-1-8-15-0", ""), model("zlib-9-8-15-0", "")];
    let r = deduce(&data, &target, &hints).unwrap();
    assert!(r.model.is_none() && !r.nearest.is_empty() && r.nearest.len() <= RESIDUAL_CANDIDATES);
    let (m, patch) = best_residual(&data, &target, &r.nearest).unwrap().unwrap();
    assert!(patch.len() < target.len(), "{} of {}", patch.len(), target.len());
    assert!(crate::patch::apply_patch(&compress(&data, &m).unwrap(), &patch).unwrap() == target);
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
        let got = fit(&data, &written(params, events), &model(base, "").p).unwrap();
        assert!(got.is_none(), "{params} {events} as {base}");
    }
}

#[test]
fn a_fit_has_limits() {
    let data = sample(5000);
    let p = model("zlib-6-8-15-0", "").p;
    assert!(fit(&data, b"\xff\xff\xff", &p).unwrap().is_none(), "no deflate stream");
    // one flush per byte: more points than a fit follows
    let events = vec!["1S"; crate::util::MAX_FIT_POINTS + 1].join(",");
    let cut = compress(&data, &model("zlib-6-8-15-0", &events)).unwrap();
    assert!(fit(&data, &cut, &p).unwrap().is_none());
    // many points in a large part: the budget of compressed bytes ends it
    let data = sample(2 << 20);
    let events = format!("{}{}", "8000S,8000F,".repeat(130), "8000S");
    let cut = compress(&data, &model("zlib-6-8-15-0", &events)).unwrap();
    assert!(fit(&data, &cut, &p).unwrap().is_none());
}

#[test]
fn nothing_to_deduce() {
    let r = deduce(b"", b"", &[]).unwrap();
    assert!(r.model.is_none() && r.tried == 0 && r.nearest.is_empty());
}

#[test]
fn a_model_has_one_spelling() {
    for (params, events) in [("zlib-6-8-15-0", ""), ("ng-0-1-9-4", "0S,5PSFB,17B"), ("zlib-9-9-10-3", "12F")] {
        let m = model(params, events);
        assert_eq!((m.params_text().as_str(), m.events_text().as_str()), (params, events));
    }
    for bad in [
        "",
        "zlib",
        "zlib-6-8-15",
        "gzip-6-8-15-0",
        "zlib-10-8-15-0",
        "zlib-6-0-15-0",
        "zlib-6-8-8-0",
        "zlib-6-8-15-5",
        "zlib-+6-8-15-0",
        "zlib- 6-8-15-0",
        "zlib-6-8-1_5-0",
        "zlib-6-8-15-0+sync",
        "zlib-6-8-15-0+tune8.4.258.32",
    ] {
        assert!(parse_model(bad, "").is_err(), "{bad}");
    }
    for bad in [
        "S",
        "5",
        "05S",
        "5S,",
        "5S,0S",
        "5S,05S",
        "5X",
        "-5S",
        "5S 6S",
        "18446744073709551615S,1S",
        "99999999999999999999S",
    ] {
        assert!(parse_model("zlib-6-8-15-0", bad).is_err(), "{bad}");
    }
}

#[test]
fn a_model_stops_when_it_is_told_to_or_does_not_fit() {
    let data = sample(300_000);
    assert!(compress(&data[..100], &model("zlib-6-8-15-0", "101S")).is_err(), "event past the end");
    for (params, events) in [
        ("zlib-6-8-15-0", ""),
        ("zlib-6-8-15-0", "150000S,150000F"),
        // small buffers: a piece before each flush and before the end
        ("zlib-6-1-15-0", ""),
        ("zlib-6-1-15-0", "150000S"),
    ] {
        let m = model(params, events);
        let mut pieces = 0;
        assert!(
            stream(&data, &m, &mut |_| {
                pieces += 1;
                true
            })
            .unwrap()
        );
        for stop in 1..=pieces {
            let mut seen = 0;
            assert!(
                !stream(&data, &m, &mut |_| {
                    seen += 1;
                    seen < stop
                })
                .unwrap(),
                "piece {stop} of {pieces}"
            );
            assert_eq!(seen, stop);
        }
    }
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
                    let Some(m) = fit(&data, &target, &model(base, "").p).unwrap() else { continue };
                    assert!(compress(&data, &m).unwrap() == target, "{params} {events} as {base}");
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
        let m = model(params, events);
        let target = compress(&data, &m).unwrap();
        let mut found = Vec::new();
        for work in (0..4_000_000).step_by(16_411) {
            let got = fit_within(&data, &target, &m.p, work).unwrap();
            assert!(got.as_ref().is_none_or(|got| compress(&data, got).unwrap() == target));
            found.push(got.is_some());
        }
        assert!(!found[0] && found[found.len() - 1] && found.is_sorted(), "more budget never finds less");
    }
}

/// Hints that come again, or that name what is searched anyway, change nothing.
#[test]
fn a_hint_may_come_twice() {
    let data = sample(20_000);
    let hint = model("zlib-1-1-15-0", "");
    let got = found(&data, "zlib-6-8-15-0", "", &[hint.clone(), hint]);
    assert_eq!(got.params_text(), "zlib-6-8-15-0");
}
