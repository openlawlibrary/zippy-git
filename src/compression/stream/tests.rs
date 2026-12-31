use super::*;
use crate::compression::settings::{FlushMode, Settings, parse_events};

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

/// The stream of `model`, piece by piece.
fn written(data: &[u8], model: &Model, sink: Sink) -> Result<bool> {
    stream(Deflater::new(&model.settings)?, data, &model.events, sink)
}

#[test]
fn a_model_stops_when_it_is_told_to_or_does_not_fit() {
    let data = sample(300_000);
    assert!(compress(&data[..100], &model("zlib-6-8-15-0", "101S")).is_err(), "flush past the end");
    for (params, events) in [
        ("zlib-6-8-15-0", ""),
        ("zlib-6-8-15-0", "150000S,150000F"),
        // small buffers: a piece before each flush and before the end
        ("zlib-6-1-15-0", ""),
        ("zlib-6-1-15-0", "150000S"),
    ] {
        let model = model(params, events);
        let mut pieces = 0;
        assert!(
            written(&data, &model, &mut |_| {
                pieces += 1;
                true
            })
            .unwrap()
        );
        for stop in 1..=pieces {
            let mut seen = 0;
            assert!(
                !written(&data, &model, &mut |_| {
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

#[test]
fn flushes_come_in_order() {
    let settings = settings("zlib-6-8-15-0");
    let events = [5000, 4000].map(|at| Event { at, modes: vec![FlushMode::Block] }).to_vec();
    let message = compress(&sample(6000), &Model { settings, events }).unwrap_err().message;
    assert_eq!(message, "flush at 4000 out of order or past the end of the data");
}

/// The comparison says how far two streams agree, and whether they are the same.
#[test]
fn a_comparison_stops_at_the_first_difference() {
    let mut same = Compare::new(b"abcdef");
    assert!(same.feed(b"abc") && !same.matches() && same.feed(b"def") && same.matches());
    assert!(!same.feed(b"g") && !same.matches(), "more than the target has");
    let mut other = Compare::new(b"abcdef");
    assert!(other.feed(b"ab") && !other.feed(b"cx"));
    assert_eq!((other.prefix, other.pos), (3, 2));
}
