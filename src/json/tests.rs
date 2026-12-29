use super::*;

#[test]
fn reads_what_the_table_uses() {
    let v = parse(r#" {"a": [1, -2, {"b": "x\"y"}], "t": true, "n": null} "#).unwrap();
    assert_eq!(v.get("a").unwrap().as_array().unwrap()[1], Json::Int(-2));
    assert_eq!(v.get("a").unwrap().as_array().unwrap()[2].get("b").unwrap().as_str(), Some("x\"y"));
    assert_eq!(v.keys(), ["a", "t", "n"]);
}

#[test]
fn refuses_what_it_does_not_read() {
    for bad in ["", "{", "[1,]", "{\"a\":1,\"a\":2}", "1.5", "1e3", "\"\\u0041\"", "[1] x", "{'a':1}", "nul"] {
        assert!(parse(bad).is_err(), "{bad}");
    }
    assert!(parse(&("[".repeat(100) + &"]".repeat(100))).is_err());
}

#[test]
fn every_value_and_every_mistake() {
    let v = parse(r#"{"o": {}, "a": [], "f": false, "s": "\\ \/ \n\t\r é"}"#).unwrap();
    assert_eq!((v.get("o"), v.get("a")), (Some(&Json::Object(vec![])), Some(&Json::Array(vec![]))));
    assert_eq!((v.get("f"), v.get("no")), (Some(&Json::Bool(false)), None));
    let s = v.get("s").unwrap();
    assert_eq!(s.as_str(), Some("\\ / \n\t\r é"));
    // asked for as something else
    assert!(s.get("x").is_none() && s.as_int().is_none() && s.as_array().is_none() && s.keys().is_empty());
    assert!(v.as_str().is_none());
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
        assert!(parse(bad).unwrap_err().0.contains(why), "{bad}");
    }
}
