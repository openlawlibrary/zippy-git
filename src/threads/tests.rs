use super::*;

#[test]
fn work_in_parallel_comes_back_in_order() {
    for threads in [1, 3, 50] {
        assert_eq!(parallel_n(20, threads, |i| i * i), (0..20).map(|i| i * i).collect::<Vec<_>>());
    }
}
