use std::{iter, slice};

use super::*;
use crate::compression::patch;
use crate::compression::settings::parse_events;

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

/// `deduce` finds a model that writes the same stream as this one.
#[track_caller]
fn found(data: &[u8], params: &str, events: &str, hints: &[Model]) -> Model {
    let target = compress(data, &model(params, events)).unwrap();
    let deduced = deduce(data, &target, hints).unwrap();
    let got = deduced.model.unwrap_or_else(|| panic!("no model for {params} {events}"));
    assert!(compress(data, &got).unwrap() == target, "{} {}", got.settings, got.events_text());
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
        assert_eq!(got.settings.to_string().split('-').next(), params.split('-').next(), "{params} {events}");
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
                assert_eq!(got.events_text().split(',').next(), Some(&*format!("1000{middle}")), "{events}");
            }
        }
    }
}

/// The full window is tried first; a smaller one when that comes close.
#[test]
fn a_smaller_window_is_found() {
    // nothing repeats at first, then 20,000 bytes twice, then 500 bytes twice
    let mut x = 5_u32;
    let mut noise = |n: usize| -> Vec<u8> {
        let next = || {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            ((x >> 20) & 0x7F).to_le_bytes()[0]
        };
        iter::repeat_with(next).take(n).collect()
    };
    let (start, far, near) = (noise(120_000), noise(20_000), noise(500));
    let data = [(&*start), &far, &far, &near, &near].concat();
    assert_eq!(found(&data, "zlib-6-8-14-0", "", &[]).settings.wbits, 14);
}

/// With a hint the part is fitted at once.
#[test]
fn a_hint_saves_the_search() {
    let data = sample(150_000);
    let hint = model("zlib-9-9-15-0", "");
    let got = found(&data, "zlib-9-9-15-0", "20000S,30000F,40000P", slice::from_ref(&hint));
    assert_eq!(
        (got.settings.to_string(), got.events_text()),
        (hint.settings.to_string(), "20000S,30000F,40000P".into())
    );
}

/// A block ended early, or a flush after all the data, can change the very
/// first bytes, so only a hint finds it.
#[test]
fn a_hint_finds_what_no_first_guess_does() {
    let data = sample(150_000);
    let hint = model("zlib-6-8-15-0", "");
    for events in ["20000B", "20000B,30000S", "20000S,30000B,50000F", "150000PS"] {
        let got = found(&data, "zlib-6-8-15-0", events, slice::from_ref(&hint));
        assert_eq!(got.events_text(), events);
    }
}

/// Two compressors, one after the other: no model says that. The closest ones
/// come back, and a residual from the best of them rebuilds the stream.
#[test]
fn a_stream_no_model_writes_gets_the_closest_ones() {
    let data = sample(150_000);
    let (start, rest) = data.split_at(70_000);
    let mut target = Vec::new();
    let mut first = Deflater::new(&settings("zlib-1-8-15-0")).unwrap();
    first.compress(start, &mut target).unwrap();
    first.flush(FlushMode::Full, &mut target).unwrap();
    target.extend(compress(rest, &model("zlib-9-8-15-0", "")).unwrap());
    let hints = [model("zlib-1-8-15-0", ""), model("zlib-9-8-15-0", "")];
    let deduced = deduce(&data, &target, &hints).unwrap();
    assert!(deduced.model.is_none() && !deduced.nearest.is_empty() && deduced.nearest.len() <= RESIDUAL_CANDIDATES);
    let (model, patch) = best_residual(&data, &target, &deduced.nearest).unwrap().unwrap();
    assert!(patch.len() < target.len(), "{} of {}", patch.len(), target.len());
    assert_eq!(patch::apply_patch(&compress(&data, &model).unwrap(), &patch).unwrap(), target);
}

#[test]
fn nothing_to_deduce() {
    let deduced = deduce(b"", b"", &[]).unwrap();
    assert!(deduced.model.is_none() && deduced.tried == 0 && deduced.nearest.is_empty());
}

/// Hints that come again, or that name what is searched anyway, change nothing.
#[test]
fn a_hint_may_come_twice() {
    let data = sample(20_000);
    let hint = model("zlib-1-1-15-0", "");
    let got = found(&data, "zlib-6-8-15-0", "", &[hint.clone(), hint]);
    assert_eq!(got.settings.to_string(), "zlib-6-8-15-0");
}
