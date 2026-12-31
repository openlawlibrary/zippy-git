use super::*;
use crate::compression::deduce::compress;
use crate::compression::settings::{Model, Settings};

#[test]
fn only_a_whole_stream_is_described() {
    let data = b"one two three one two three";
    let comp = compress(data, &Model::bare(Settings::parse("zlib-6-8-15-0").unwrap())).unwrap();
    let corrections = split_one(&comp).unwrap();
    assert_eq!(recreate_one(data, &corrections).unwrap(), comp);
    let more = [(&*comp), b"more"].concat();
    let message = split_one(&more).unwrap_err();
    assert!(message.contains("trailing data after the deflate stream"), "{message}");
}
