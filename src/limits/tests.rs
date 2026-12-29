use super::*;

#[test]
fn fits_of_a_document_cost_a_multiple_of_its_size() {
    // 65,534 entries of 100 bytes, three fits each: under 7 GiB, not terabytes
    assert!(fit_budget(100) * 0xFFFE * 3 < 7 << 30);
    assert_eq!(fit_budget(0), 0);
    assert_eq!(fit_budget(1 << 20), (64 << 20) + (1 << 20));
}
