use super::*;

#[test]
fn table_loads_and_every_profile_has_one_text() {
    let profiles = table();
    assert!(profiles.len() >= 16);
    for profile in profiles {
        assert_eq!(profile.spec(), profile.listed_spec);
        let back = parse_spec(&profile.spec()).unwrap();
        assert_eq!(back, *profile, "{}", profile.name);
    }
}

#[test]
fn specs_have_one_spelling() {
    for good in [
        "zlib-0-1-9-4",
        "ng-9-9-15-0+sync",
        "zlib-6-7-15-0+tune8.4.258.32+full",
        "zlib-3-5-12-2+tune0.0.1.1",
        "zlib-9-9-15-0+tune258.258.258.4096",
    ] {
        assert_eq!(parse_spec(good).unwrap().spec(), good);
    }
    // tune values past zlib's own (a match search with no early exit)
    for slow in [
        "zlib-9-9-15-0+tune32768.32768.32768.32768",
        "zlib-6-8-15-0+tune8.4.259.32",
        "zlib-6-8-15-0+tune8.4.258.0",
        "zlib-6-8-15-0+tune8.4.258.4097",
        "zlib-6-8-15-0+tune8.259.258.32",
    ] {
        assert!(parse_spec(slow).is_none(), "{slow}");
    }
    for bad in [
        "",
        "zlib",
        "zlib-6-8-15",
        "zlib-6-8-15-0-0",
        "gzip-6-8-15-0",
        "zlib-06-8-15-0",
        "zlib-10-8-15-0",
        "zlib-6-0-15-0",
        "zlib-6-8-16-0",
        "zlib-6-8-8-0",
        "zlib-6-8-15-5",
        "zlib--6-8-15-0",
        "zlib-6-8-15-0+",
        "zlib-6-8-15-0+sync+full",
        "zlib-6-8-15-0+full+tune8.4.258.32",
        "zlib-6-8-15-0+tune8.4.258",
        "zlib-6-8-15-0+tune8.4.258.99999",
        "zlib-6-8-15-0+SYNC",
        "zlib-6-8-15-0 ",
        "python-docx",
        "fallback",
    ] {
        assert!(parse_spec(bad).is_none(), "{bad}");
    }
}

#[test]
fn a_bad_table_is_refused() {
    let one = |body: &str| load_table(&format!("{{\"profiles\": [{body}]}}"));
    let ok =
        r#"{"name": "a", "engine": "zlib", "level": 6, "memlevel": 8, "wbits": 15, "strategy": 0, "flush": "none"}"#;
    one(ok).unwrap();
    assert!(one(&format!("{ok}, {ok}")).is_err(), "same name");
    assert!(one(&format!("{ok}, {}", ok.replace("\"a\"", "\"b\""))).is_err(), "same compressor");
    one(&ok.replace("\"level\": 6", "\"level\": 12")).unwrap_err();
    one(&ok.replace("\"none\"", "\"sometimes\"")).unwrap_err();
    assert!(one(&ok.replace("\"strategy\"", "\"stratgy\"")).is_err(), "unknown key");
    one("").unwrap_err();
}

/// Every flush a profile can name, compressed, compared and scored.
#[test]
fn a_profile_writes_and_compares() {
    let data = b"some text, some more text, and some more ".repeat(9000);
    for spec in ["zlib-6-8-15-0", "ng-6-8-15-0+sync", "zlib-1-7-15-0+tune8.4.258.32+full"] {
        let profile = parse_spec(spec).unwrap();
        let out = compress_entry(&data, &profile, &Breaks::None).unwrap();
        assert_eq!(matching_prefix(&data, &out, &profile).unwrap(), out.len(), "{spec}");
        assert_eq!(matching_prefix(&data, &out[..40], &profile).unwrap(), 40, "{spec}");
        assert_eq!(matching_prefix(&data, b"\xff", &profile).unwrap(), 0, "{spec}");
    }
}

/// Each kind of compressor stops as soon as its reader has seen enough.
#[test]
fn a_profile_stops_when_it_is_told_to() {
    let data: Vec<u8> = (0..60_000_u32).flat_map(|i| (i.wrapping_mul(2_654_435_761) >> 20).to_le_bytes()).collect();
    for profile in table() {
        let flushes = if profile.flush == Flush::Full { &[100_000_u64, 200_000][..] } else { &[] };
        let breaks = Breaks::full_flushes(flushes.to_vec());
        let pieces = |stop: usize| {
            let mut seen = 0;
            let all = stream_entry(&data, profile, &breaks, &mut |_| {
                seen += 1;
                seen != stop
            });
            (all.unwrap(), seen)
        };
        let (all, n) = pieces(0);
        assert!(all && n > 0);
        (1..=n).for_each(|stop| assert_eq!(pieces(stop), (false, stop), "{}", profile.name));
    }
}

/// A pointer that asks a compressor for what it does not do.
#[test]
fn flushes_and_breaks_need_a_profile_that_has_them() {
    let error = |spec: &str, breaks| compress_entry(b"text", &parse_spec(spec).unwrap(), &breaks).unwrap_err().0;
    assert!(error("zlib-6-8-15-0", Breaks::FullFlushes(vec![2])).contains("has no full flushes"));
    assert!(error("ng-6-8-15-0", Breaks::BlockEnds(vec![2])).contains("cannot replay block breaks"));
}

#[test]
fn a_mistake_in_the_table_is_named() {
    let table = |rest: &str| format!(r#"{{"profiles": [{{"name": "x", "engine": "zlib", "flush": "none", {rest}}}]}}"#);
    for (rest, says) in [
        (r#""speed": 1"#, "unknown key speed"),
        (r#""tune": [1, 2, 3]"#, "tune must be four whole numbers"),
        (r#""level": "six""#, "level must be a whole number"),
    ] {
        let message = load_table(&table(rest)).unwrap_err().0;
        assert!(message.contains("profile x") && message.contains(says), "{message}");
    }
    for (text, says) in [
        ("{}", "no \"profiles\" list"),
        (r#"{"profiles": [{}]}"#, "profile 0 has no name"),
        (
            r#"{"profiles": [{"name": "x", "level": 6, "memlevel": 8, "wbits": 15, "strategy": 0, "flush": "none"}]}"#,
            "no engine",
        ),
    ] {
        let message = load_table(text).unwrap_err().0;
        assert!(message.contains(says), "{message}");
    }
}
