use super::*;

/// The order decides which of two equal compressors a pointer names.
#[test]
fn the_list_and_its_order_stay() {
    let large = candidates(1 << 20);
    let first: Vec<String> = large.iter().take(8).map(ToString::to_string).collect();
    let expected = ["15", "14", "13", "12", "11", "10", "9"].map(|wbits| format!("zlib-6-8-{wbits}-0"));
    assert_eq!(first[..7], expected);
    assert_eq!(first[7], "zlib-6-9-15-0");
    assert_eq!((large.len(), candidates(1000).len(), candidates(0).len()), (3375, 1467, 513));
    let text = |settings: &Settings| settings.to_string();
    let has = |wanted: &str| large.iter().any(|settings| text(settings) == wanted);
    assert!(has("zlib-0-8-15-0") && !has("zlib-0-8-15-1") && !has("zlib-3-8-15-1") && has("ng-3-8-15-1"));
    assert!(has("zlib-6-8-15-2") && !has("zlib-6-8-14-2") && !has("zlib-9-8-15-3"));
}
