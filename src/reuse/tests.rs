use super::*;

#[test]
fn what_is_asked_for_often_stays_and_the_size_is_limited() {
    let mut c = Recent::new();
    let part = Arc::new(vec![0u8; 1 << 20]);
    c.put(0, Arc::clone(&part));
    for k in 1..200 {
        c.put(k, Arc::clone(&part));
        assert!(c.get(&0).is_some(), "asked for each time, gone after {k}");
        assert!((c.new.len() + c.old.len()) << 20 <= MAX_BYTES);
    }
    assert!(c.get(&1).is_none());
    assert!(c.get(&199).is_some());
}

#[test]
fn a_stream_is_kept_per_part_and_compressor() {
    let a = crate::profiles::parse_spec("zlib-6-8-15-0").unwrap();
    let b = crate::profiles::parse_spec("zlib-9-8-15-0").unwrap();
    let id = Oid::from_str(&"5".repeat(40)).unwrap();
    let made = |p: &Profile, v: u8| stream::<()>(id, p, || Ok(vec![v])).unwrap()[0];
    assert_eq!((made(&a, 1), made(&b, 2), made(&a, 3), made(&b, 4)), (1, 2, 1, 2));
    assert!(stream(Oid::from_str(&"6".repeat(40)).unwrap(), &a, || Err("no")).is_err());
}
