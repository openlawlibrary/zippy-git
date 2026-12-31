use super::*;

#[test]
fn reads_what_the_table_uses() {
    let json = parse(r#" {"a": [1, -2, {"b": "x\"y"}], "t": true, "n": null} "#).unwrap();
    assert_eq!(json.get("a").unwrap().as_array().unwrap()[1], Json::Int(-2));
    assert_eq!(json.get("a").unwrap().as_array().unwrap()[2].get("b").unwrap().as_str(), Some("x\"y"));
    assert_eq!(json.keys(), ["a", "t", "n"]);
}

#[test]
fn refuses_what_it_does_not_read() {
    for bad in ["", "{", "[1,]", "{\"a\":1,\"a\":2}", "1.5", "1e3", "\"\\u0041\"", "[1] x", "{'a':1}", "nul"] {
        assert!(parse(bad).is_err(), "{bad}");
    }
    parse(&format!("{}{}", "[".repeat(100), "]".repeat(100))).unwrap_err();
}

#[test]
fn every_value_and_every_mistake() {
    let json = parse(&r#"{"o": {}, "a": [], "f": false, "s": "\\ \/ \n\t\r E"}"#.replace('E', "\u{e9}")).unwrap();
    assert_eq!((json.get("o"), json.get("a")), (Some(&Json::Object(vec![])), Some(&Json::Array(vec![]))));
    assert_eq!((json.get("f"), json.get("no")), (Some(&Json::Bool(false)), None));
    let text = json.get("s").unwrap();
    assert_eq!(text.as_str(), Some("\\ / \n\t\r \u{e9}"));
    // asked for as something else
    assert!(text.get("x").is_none() && text.as_int().is_none() && text.as_array().is_none() && text.keys().is_empty());
    assert!(json.as_str().is_none());
    for (bad, why) in [
        ("{\"a\" 1}", "expected ':'"),
        ("{\"a\": 1 \"b\"", "expected ',' or '}'"),
        ("[1 2]", "expected ',' or ']'"),
        ("-", "bad number"),
        ("99999999999999999999", "bad number"),
        ("\"abc", "string without an end"),
        ("\"abc\\", "string without an end"),
        ("\"a\nb\"", "control character"),
        ("[", "expected a value"),
    ] {
        assert!(parse(bad).unwrap_err().message.contains(why), "{bad}");
    }
}
