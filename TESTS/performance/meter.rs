//! Shared, standalone benchmark allocator. Measures successfully requested Rust
//! heap bytes, not allocator internals (including realloc copies), C/JVM heaps,
//! or RSS. Peak resets are only for quiescent, single-thread benchmark scopes.
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicIsize, AtomicUsize, Ordering::Relaxed},
};

struct Meter;

#[global_allocator]
static ALLOCATOR: Meter = Meter;

static ALLOCS: AtomicUsize = AtomicUsize::new(0);
static REALLOCS: AtomicUsize = AtomicUsize::new(0);
static ALLOC_BYTES: AtomicUsize = AtomicUsize::new(0);
static REALLOC_BYTES: AtomicUsize = AtomicUsize::new(0);
static LIVE: AtomicIsize = AtomicIsize::new(0);
static PEAK: AtomicIsize = AtomicIsize::new(0);

// SAFETY: transparent delegation to System with the original pointer/layout.
// The accounting uses atomics only and never allocates or unwinds in the hook.
unsafe impl GlobalAlloc for Meter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller supplies a valid allocation layout.
        let ptr = unsafe { System.alloc(layout) };
        account_alloc(ptr, layout);
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller supplies a valid allocation layout.
        let ptr = unsafe { System.alloc_zeroed(layout) };
        account_alloc(ptr, layout);
        ptr
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller supplies the original layout and a valid new size.
        let next = unsafe { System.realloc(ptr, layout, new_size) };
        if !next.is_null() {
            REALLOCS.fetch_add(1, Relaxed);
            REALLOC_BYTES.fetch_add(new_size, Relaxed);
            change_live((new_size as isize).wrapping_sub(layout.size() as isize));
        }
        next
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller supplies the System pointer and its original layout.
        unsafe { System.dealloc(ptr, layout) };
        LIVE.fetch_sub(layout.size() as isize, Relaxed);
    }
}

fn account_alloc(ptr: *mut u8, layout: Layout) {
    if !ptr.is_null() {
        ALLOCS.fetch_add(1, Relaxed);
        ALLOC_BYTES.fetch_add(layout.size(), Relaxed);
        change_live(layout.size() as isize);
    }
}

fn change_live(delta: isize) {
    let before = LIVE.fetch_add(delta, Relaxed);
    PEAK.fetch_max(before.wrapping_add(delta), Relaxed);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub alloc: usize,
    pub realloc: usize,
    pub alloc_bytes: usize,
    pub realloc_bytes: usize,
    pub retained_delta: isize,
}

impl Counts {
    pub fn read() -> Self {
        Self {
            alloc: ALLOCS.load(Relaxed),
            realloc: REALLOCS.load(Relaxed),
            alloc_bytes: ALLOC_BYTES.load(Relaxed),
            realloc_bytes: REALLOC_BYTES.load(Relaxed),
            retained_delta: LIVE.load(Relaxed),
        }
    }

    /// Begin a new high-water measurement. Peak scopes cannot be nested.
    pub fn begin_peak() -> Self {
        let baseline = Self::read();
        PEAK.store(baseline.retained_delta, Relaxed);
        baseline
    }

    pub fn peak_since(self) -> usize {
        (PEAK.load(Relaxed) - self.retained_delta) as usize
    }

    pub fn since(self) -> Self {
        let now = Self::read();
        Self {
            alloc: now.alloc - self.alloc,
            realloc: now.realloc - self.realloc,
            alloc_bytes: now.alloc_bytes - self.alloc_bytes,
            realloc_bytes: now.realloc_bytes - self.realloc_bytes,
            retained_delta: now.retained_delta - self.retained_delta,
        }
    }
}
