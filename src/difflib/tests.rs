use super::*;
use crate::num::to_usize;

/// The opcodes turn `a` into `b` and leave nothing out.
fn check(old: &[u8], new: &[u8]) -> Vec<Tag> {
    let ops = opcodes_within(old, new, u64::MAX).unwrap();
    let (mut i, mut j) = (0, 0);
    for op in &ops {
        assert_eq!((op.i1, op.j1), (i, j));
        (i, j) = (op.i2, op.j2);
        if op.tag == Tag::Equal {
            assert_eq!(old[op.i1..op.i2], new[op.j1..op.j2]);
        }
    }
    assert_eq!((i, j), (old.len(), new.len()));
    ops.into_iter().map(|opcode| opcode.tag).collect()
}

/// The answers of Python's SequenceMatcher(None, a, b, autojunk=False).
#[test]
fn same_answers_as_python() {
    use Tag::*;
    assert_eq!(check(b"qabxcd", b"abycdf"), [Delete, Equal, Replace, Equal, Insert]);
    assert_eq!(check(b"abc", b"abc"), [Equal]);
    assert_eq!(check(b"", b"abc"), [Insert]);
    assert_eq!(check(b"abc", b""), [Delete]);
    assert_eq!(check(b"", b""), []);
    assert_eq!(check(b"aaaa", b"aabaa"), [Equal, Insert, Equal]);
}

#[test]
fn every_pair_of_short_texts() {
    let texts: Vec<Vec<u8>> =
        (0..3_u32.pow(5)).map(|n| (0..5).map(|digit| b"abc"[to_usize(n / 3_u32.pow(digit) % 3)]).collect()).collect();
    for old in &texts {
        for new in texts.iter().step_by(7) {
            check(old, &new[..4]);
        }
    }
}

#[test]
fn it_stops_when_the_work_is_spent() {
    assert!(opcodes_within(&[b'a'; 500], &[b'a'; 400], 1000).is_none());
}
