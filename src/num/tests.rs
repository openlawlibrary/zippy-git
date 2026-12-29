use super::*;

#[test]
fn a_number_keeps_its_value_or_becomes_the_largest() {
    assert_eq!((to_u16(0xFFFF_usize), to_u16(0x1_0000_usize)), (u16::MAX, u16::MAX));
    assert_eq!((to_u32(7_u64), to_u32(1_u64 << 32)), (7, u32::MAX));
    assert_eq!((to_i32(7_usize), to_i32(usize::MAX)), (7, i32::MAX));
    assert_eq!((to_i64(7_u64), to_i64(u64::MAX)), (7, i64::MAX));
    assert_eq!((to_u64(7_usize), to_usize(7_u64)), (7, 7));
}
