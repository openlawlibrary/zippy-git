use super::*;
use crate::compression::zlib::{Deflater, Engine, Z_FINISH};

#[test]
fn only_a_whole_stream_is_described() {
    let data = b"one two three one two three";
    let mut comp = Vec::new();
    let mut co = Deflater::new(Engine::Zlib, 6, 15, 8, 0).unwrap();
    co.compress(data, &mut comp).unwrap();
    co.flush(Z_FINISH, &mut comp).unwrap();
    let corrections = split_one(&comp).unwrap();
    assert_eq!(recreate_one(data, &corrections).unwrap(), comp);
    let more = [(&*comp), b"more"].concat();
    let message = split_one(&more).unwrap_err();
    assert!(message.contains("trailing data after the deflate stream"), "{message}");
}
