use super::*;

/// What is read is written again, letter for letter.
#[test]
fn a_model_has_one_spelling() {
    for text in ["zlib-6-8-15-0", "ng-0-1-9-4", "zlib-9-9-10-3"] {
        assert_eq!(Settings::parse(text).unwrap().to_string(), text);
    }
    let settings = Settings::parse("zlib-6-8-15-0").unwrap();
    assert_eq!(Model::bare(settings).events_text(), "");
    for text in ["0S,5PSFB,17B", "12F", "20000SF,1S"] {
        assert_eq!(Model { settings, events: parse_events(text).unwrap() }.events_text(), text);
    }
}

#[test]
fn settings_have_no_other_spelling() {
    for bad in [
        "",
        "zlib",
        "zlib-6-8-15",
        "zlib-6-8-15-0-0",
        "gzip-6-8-15-0",
        "zlib-10-8-15-0",
        "zlib-6-0-15-0",
        "zlib-6-8-8-0",
        "zlib-6-8-15-5",
        "zlib-+6-8-15-0",
        "zlib- 6-8-15-0",
        "zlib-06-8-15-0",
        "zlib-6-8-1_5-0",
        "zlib-6-8-15-0+sync",
        "zlib-6-8-15-0+tune8.4.258.32",
    ] {
        assert!(Settings::parse(bad).is_none(), "{bad}");
    }
}

#[test]
fn events_have_no_other_spelling() {
    for bad in [
        "",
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
        assert!(parse_events(bad).is_none(), "{bad}");
    }
}

/// Gaps in the text, offsets in the model.
#[test]
fn events_count_from_the_start() {
    let events = parse_events("5S,7FP").unwrap();
    let expected = [
        Event { at: 5, modes: vec![FlushMode::Sync] },
        Event { at: 12, modes: vec![FlushMode::Full, FlushMode::Partial] },
    ];
    assert_eq!(events, expected);
}
