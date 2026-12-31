//! Work on several threads.

use std::cell::Cell;
use std::num::NonZero;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::{env, iter, thread};

use crate::util::lock;

thread_local! {
    /// Set on threads that must not start threads of their own.
    static SERIAL: Cell<bool> = const { Cell::new(false) };
}

/// This thread is one of several working on documents in parallel (the
/// delayed-checkout pool): work inside one document stays on it.
pub fn set_serial() {
    SERIAL.with(|flag| flag.set(true));
}

/// More threads made a checkout of 20,000 documents slower on 12 CPUs:
/// they wait for libgit2's lock on the pack files.
const MAX_DEFAULT_JOBS: usize = 8;

/// `ZIPPY_JOBS`: how many threads zippy may use. None when it is unset or no number.
fn setting() -> Option<usize> {
    let number: i64 = env::var("ZIPPY_JOBS").ok()?.trim().parse().ok()?;
    Some(usize::try_from(number).unwrap_or(1).max(1))
}

/// How many threads this computer runs at once.
fn cpus() -> usize {
    thread::available_parallelism().map_or(1, NonZero::get)
}

/// How many documents a checkout rebuilds at the same time.
pub fn jobs() -> usize {
    setting().unwrap_or_else(|| cpus().min(MAX_DEFAULT_JOBS))
}

/// Threads for work inside one document (deduce search, preflate): every CPU,
/// unless `ZIPPY_JOBS` says otherwise. 1 = serial.
pub fn threads() -> usize {
    static THREADS: OnceLock<usize> = OnceLock::new();
    if SERIAL.with(Cell::get) {
        return 1;
    }
    *THREADS.get_or_init(|| setting().unwrap_or_else(cpus))
}

/// Runs job(0..n) on up to `threads()` threads, results in order.
pub fn parallel<T: Send, F>(n: usize, job: F) -> Vec<T>
where
    F: Fn(usize) -> T + Sync,
{
    parallel_n(n, threads(), job)
}

/// Runs job(0..n) on up to `max_threads` threads, results in order.
#[expect(clippy::expect_used, reason = "The scope ends when every job has run; if one panicked, it panics itself")]
pub fn parallel_n<T: Send, F>(n: usize, max_threads: usize, job: F) -> Vec<T>
where
    F: Fn(usize) -> T + Sync,
{
    if n <= 1 || max_threads <= 1 {
        return (0..n).map(&job).collect();
    }
    let next = AtomicUsize::new(0);
    let threads = max_threads.min(n);
    let slots: Vec<Mutex<Option<T>>> = iter::repeat_with(|| Mutex::new(None)).take(n).collect();
    thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(slot) = slots.get(i) else { break };
                    let result = job(i);
                    *lock(slot) = Some(result);
                }
            });
        }
    });
    slots.into_iter().map(|slot| slot.into_inner().ok().flatten().expect("every job has run")).collect()
}

#[cfg(test)]
mod tests;
