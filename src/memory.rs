//! A ceiling on what one process allocates.

use std::alloc::{GlobalAlloc, Layout, System};
use std::process;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

/// The program's allocator: the system's, with a ceiling that only the
/// preflate helper process sets (`cap_allocations`). Past the ceiling the
/// process ends at once; its parent reports the document.
pub struct Capped;

/// Whether there is a ceiling.
static CAP_ON: AtomicBool = AtomicBool::new(false);
/// Bytes that may still be allocated under the ceiling.
static CAP_LEFT: AtomicIsize = AtomicIsize::new(0);

/// From now on this process may allocate `bytes` more than it frees.
pub fn cap_allocations(bytes: usize) {
    CAP_LEFT.store(isize::try_from(bytes).unwrap_or(isize::MAX), Ordering::SeqCst);
    CAP_ON.store(true, Ordering::SeqCst);
}

/// Count an allocation (or, below zero, a release) against the ceiling. It
/// neither allocates nor panics, which an allocator must not do.
#[inline]
fn charge(bytes: isize) {
    if CAP_ON.load(Ordering::Relaxed) && CAP_LEFT.fetch_sub(bytes, Ordering::Relaxed) < bytes {
        process::abort();
    }
}

// SAFETY: every method hands its arguments unchanged to the system's
// allocator, which keeps the promises of `GlobalAlloc`, and returns its answer
// unchanged. `charge` before it only counts, or ends the process. The sizes
// are at most isize::MAX (a rule of `Layout` and of `realloc`), so as signed
// numbers they and their differences do not overflow.
unsafe impl GlobalAlloc for Capped {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        charge(layout.size().cast_signed());
        // SAFETY: the caller promises a size above zero, which is all `System` asks.
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        charge(layout.size().cast_signed());
        // SAFETY: the caller promises a size above zero, which is all `System` asks.
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        charge(-layout.size().cast_signed());
        // SAFETY: the caller promises that `ptr` came from this allocator with this
        // layout, and all memory of this allocator comes from `System`.
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        charge(new_size.cast_signed() - layout.size().cast_signed());
        // SAFETY: as for dealloc; the caller also promises that `new_size` is above
        // zero and, rounded up to the alignment, at most isize::MAX.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}
