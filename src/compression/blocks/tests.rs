use super::*;
use crate::compression::settings::{Model, Settings, parse_events};
use crate::compression::stream::compress;
use crate::num::to_u64;

/// The block ends of 6,000 bytes compressed with these flushes.
fn blocks(events: &str) -> BlockEnds {
    let data = b"text and ".repeat(1000)[..6000].to_vec();
    let settings = Settings::parse("zlib-6-8-15-0").unwrap();
    let comp = compress(&data, &Model { settings, events: parse_events(events).unwrap() }).unwrap();
    BlockEnds::scan(&comp, to_u64(data.len())).unwrap()
}

#[test]
fn a_flush_leaves_an_empty_block() {
    let found = blocks("1000S,1000B,1000SF");
    assert_eq!(found.inside(), [1000, 2000, 3000]);
    assert_eq!(found.empty_inside().into_iter().collect::<Vec<_>>(), [(1000, 1), (3000, 2)]);
    assert_eq!(found.empty_at_end(), 0);
    assert_eq!(found.repeated(), EmptyBlocks { any: true, inside: vec![1000, 3000] });
}

/// Before the first byte every block is an empty one, but only two of them are a repetition.
#[test]
fn empty_blocks_at_both_ends() {
    let found = blocks("0S,6000S");
    assert_eq!(found.inside(), [0]);
    assert_eq!(found.empty_inside()[&0], 1);
    assert_eq!(found.empty_at_end(), 2, "the flush, and the block that ends the stream");
    assert_eq!(found.repeated(), EmptyBlocks { any: true, inside: Vec::new() });
}
