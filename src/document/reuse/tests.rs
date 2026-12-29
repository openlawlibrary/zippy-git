use super::*;
use crate::compression::profiles;

#[test]
fn what_is_asked_for_often_stays_and_the_size_is_limited() {
    let mut recent = Recent::new();
    let part = Arc::new(vec![0_u8; 1 << 20]);
    recent.put(0, Arc::clone(&part));
    for index in 1..200 {
        recent.put(index, Arc::clone(&part));
        assert!(recent.get(&0).is_some(), "asked for each time, gone after {index}");
        assert!((recent.new.len() + recent.old.len()) << 20 <= MAX_BYTES);
    }
    assert!(recent.get(&1).is_none());
    assert!(recent.get(&199).is_some());
}

#[test]
fn a_stream_is_kept_per_part_and_compressor() {
    let first = profiles::parse_spec("zlib-6-8-15-0").unwrap();
    let second = profiles::parse_spec("zlib-9-8-15-0").unwrap();
    let id = Oid::from_str(&"5".repeat(40)).unwrap();
    let made = |profile: &Profile, byte: u8| stream::<()>(id, profile, || Ok(vec![byte])).unwrap()[0];
    assert_eq!((made(&first, 1), made(&second, 2), made(&first, 3), made(&second, 4)), (1, 2, 1, 2));
    stream(Oid::from_str(&"6".repeat(40)).unwrap(), &first, || Err("no")).unwrap_err();
}
