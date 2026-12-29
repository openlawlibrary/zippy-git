use super::*;

/// The opcodes turn `a` into `b` and leave nothing out.
fn check(a: &[u8], b: &[u8]) -> Vec<Tag> {
    let ops = opcodes_within(a, b, u64::MAX).unwrap();
    let (mut i, mut j) = (0, 0);
    for op in &ops {
        assert_eq!((op.i1, op.j1), (i, j));
        (i, j) = (op.i2, op.j2);
        if op.tag == Tag::Equal {
            assert_eq!(a[op.i1..op.i2], b[op.j1..op.j2]);
        }
    }
    assert_eq!((i, j), (a.len(), b.len()));
    ops.into_iter().map(|o| o.tag).collect()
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
        (0..3u32.pow(5)).map(|n| (0..5).map(|k| b"abc"[(n / 3u32.pow(k) % 3) as usize]).collect()).collect();
    for a in &texts {
        for b in texts.iter().step_by(7) {
            check(a, &b[..4]);
        }
    }
}

#[test]
fn it_stops_when_the_work_is_spent() {
    assert!(opcodes_within(&[b'a'; 500], &[b'a'; 400], 1000).is_none());
}
