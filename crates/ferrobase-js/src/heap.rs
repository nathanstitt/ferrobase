//! The heap of one QuickJS runtime (G125): an allocator that counts the bytes that the runtime holds, refuses an
//! allocation past the limit, and keeps that it refused one.
//!
//! The limit is here and not in QuickJS (`JS_SetMemoryLimit`): QuickJS refuses an allocation before it asks its
//! allocator, so no code outside of it would know. A refusal must be known, because QuickJS throws `null` when it has no
//! memory for an error object, and a `catch` can keep a call going past its limit.
//!
//! The count is what QuickJS asks for: each large block and each arena of small blocks (4 KiB), with the free blocks
//! in it. A runtime of this crate sets no limit in QuickJS.
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use rquickjs::allocator::{Allocator, RustAllocator};

/// The bytes above the limit that a heap gives after its first refusal. QuickJS then has the memory to make its
/// `InternalError: out of memory`, which no `catch` of the script takes; with no memory for it, it throws `null`, which
/// a `catch` takes. The error, its message and a new arena for each of their sizes are far below this.
const AFTER_REFUSAL_BYTES: usize = 64 * 1024;

/// The least growth between two GCs of the engine (G149). Below it the bytes up to the limit are live data, not
/// garbage, and a GC at each safe point would only take time.
///
/// Cost: at most one GC for each 1 MiB that the count grows above its value after the last GC. Each GC walks the whole
/// heap. The CPU budget of the call counts that time, so it bounds the total.
const MIN_GC_STEP: usize = 1024 * 1024;

/// The count, the limit and the refusal of one heap. The allocator of the runtime writes them; the engine reads them.
#[derive(Debug)]
pub(crate) struct Heap {
    used: AtomicUsize,
    limit: AtomicUsize,
    refused: AtomicBool,
    /// The count above which the engine runs a full GC at its next safe point (G149): half the way from the count after
    /// the last GC, or after the last limit, to the limit.
    gc_line: AtomicUsize,
}

impl Heap {
    /// A heap with no bytes and no limit.
    pub(crate) fn new() -> Arc<Heap> {
        Arc::new(Heap {
            used: AtomicUsize::new(0),
            limit: AtomicUsize::new(usize::MAX),
            refused: AtomicBool::new(false),
            gc_line: AtomicUsize::new(usize::MAX),
        })
    }

    /// The bytes that the runtime holds.
    pub(crate) fn used(&self) -> usize {
        self.used.load(Ordering::Relaxed)
    }

    /// Sets the most bytes that the runtime can hold, from the next allocation, and the line of the next GC.
    pub(crate) fn set_limit(&self, limit: usize) {
        self.limit.store(limit, Ordering::Relaxed);
        self.collected();
    }

    /// True when the engine runs a full GC at this safe point (G149): the count passed the line and no allocation was
    /// refused. QuickJS runs its own GC only when its count passes 1.5 times its count after its last GC, which can be
    /// far past the limit of a call; a call that holds garbage then ends out of memory. The allocator cannot run the
    /// GC: QuickJS is in the middle of its own work there, and it does not try a refused allocation again.
    pub(crate) fn gc_due(&self) -> bool {
        !self.refused() && self.used() > self.gc_line.load(Ordering::Relaxed)
    }

    /// Sets the line of the next GC after a GC: half the way from the count now to the limit, or no line when that
    /// half is below [`MIN_GC_STEP`].
    pub(crate) fn collected(&self) {
        let used = self.used();
        let step = self.limit.load(Ordering::Relaxed).saturating_sub(used) / 2;
        let line = if step < MIN_GC_STEP { usize::MAX } else { used.saturating_add(step) };
        self.gc_line.store(line, Ordering::Relaxed);
    }

    /// True when an allocation of the runtime was refused. It stays true, and the runtime is not used again.
    pub(crate) fn refused(&self) -> bool {
        self.refused.load(Ordering::Relaxed)
    }

    /// Takes a refusal back. Only for Rust code whose own allocation was refused and that freed all that it made, so
    /// that no JS saw the refusal (`parseWritten`, G121).
    pub(crate) fn take_back_refusal(&self) {
        self.refused.store(false, Ordering::Relaxed);
    }

    fn refuse(&self) -> *mut u8 {
        self.refused.store(true, Ordering::Relaxed);
        ptr::null_mut()
    }

    /// True when `more` bytes fit in the limit.
    fn fits(&self, more: usize) -> bool {
        let limit = self.limit.load(Ordering::Relaxed);
        let limit = if self.refused() { limit.saturating_add(AFTER_REFUSAL_BYTES) } else { limit };
        // No block of Rust is longer than `isize::MAX` with its header.
        more < isize::MAX as usize / 2 && self.used().checked_add(more).is_some_and(|total| total <= limit)
    }
}

/// The allocator of one runtime: `RustAllocator` (the global allocator of Rust), with the count and the limit of `Heap`.
pub(crate) struct CountingAllocator(pub(crate) Arc<Heap>);

// SAFETY: unsafe approved by the owner 2026-12-25 for G125. It is the one `unsafe impl` of this file, and each
// `unsafe` below is in it. The type does no memory
// operation of its own: `RustAllocator` does each one, and this type only counts and refuses. So the invariants of the
// trait are those of `RustAllocator`, which this type keeps:
// - Size and alignment: each size goes to `RustAllocator` unchanged, and each block that it gives goes to QuickJS
//   unchanged. So a block has at least the size asked, at the alignment of `u64`, and `usable_size` of this type is
//   that of `RustAllocator`.
// - `realloc` and `dealloc` match their `alloc`: each block that this type gives is a block of `RustAllocator`, and each
//   block that comes back goes to `RustAllocator` only. QuickJS gives back only blocks of the allocator of its runtime
//   (the contract of the callers of `dealloc` and `realloc`).
// - A refusal is a null pointer, which the trait allows; `realloc` then leaves the old block as it is, and its count.
// - `usable_size` is read only from a block that is not null and is still held: before `dealloc` and `realloc` free it,
//   and from the block that they give.
#[allow(unsafe_code)]
unsafe impl Allocator for CountingAllocator {
    fn alloc(&mut self, size: usize) -> *mut u8 {
        if !self.0.fits(size) {
            return self.0.refuse();
        }
        let block = RustAllocator.alloc(size);
        if block.is_null() {
            return self.0.refuse();
        }
        // SAFETY: a block that is not null, of `RustAllocator`, just given.
        self.0.used.fetch_add(unsafe { RustAllocator::usable_size(block) }, Ordering::Relaxed);
        block
    }

    fn calloc(&mut self, count: usize, size: usize) -> *mut u8 {
        // `RustAllocator` gives null for an empty array, which is no refusal, and panics on an overflow.
        if count == 0 || size == 0 {
            return ptr::null_mut();
        }
        if !count.checked_mul(size).is_some_and(|total| self.0.fits(total)) {
            return self.0.refuse();
        }
        let block = RustAllocator.calloc(count, size);
        if block.is_null() {
            return self.0.refuse();
        }
        // SAFETY: a block that is not null, of `RustAllocator`, just given.
        self.0.used.fetch_add(unsafe { RustAllocator::usable_size(block) }, Ordering::Relaxed);
        block
    }

    unsafe fn dealloc(&mut self, block: *mut u8) {
        // SAFETY: the caller gives a block of this allocator, so of `RustAllocator`, that is not freed yet.
        let size = unsafe { RustAllocator::usable_size(block) };
        self.0.used.fetch_sub(size, Ordering::Relaxed);
        // SAFETY: as above.
        unsafe { RustAllocator.dealloc(block) };
    }

    unsafe fn realloc(&mut self, block: *mut u8, new_size: usize) -> *mut u8 {
        // `RustAllocator::realloc` reads the header of its block, so a null block is a new one.
        if block.is_null() {
            return self.alloc(new_size);
        }
        // SAFETY: the caller gives a block of this allocator, so of `RustAllocator`, that is not freed yet.
        let old = unsafe { RustAllocator::usable_size(block) };
        let more = new_size.saturating_sub(old);
        if more > 0 && !self.0.fits(more) {
            return self.0.refuse();
        }
        // SAFETY: as above.
        let moved = unsafe { RustAllocator.realloc(block, new_size) };
        if moved.is_null() {
            return self.0.refuse();
        }
        // SAFETY: a block that is not null, of `RustAllocator`, just given.
        let new = unsafe { RustAllocator::usable_size(moved) };
        self.0.used.fetch_add(new, Ordering::Relaxed);
        self.0.used.fetch_sub(old, Ordering::Relaxed);
        moved
    }

    unsafe fn usable_size(block: *mut u8) -> usize {
        // SAFETY: the caller gives a block of this allocator, so of `RustAllocator`, that is not freed yet.
        unsafe { RustAllocator::usable_size(block) }
    }
}

#[cfg(test)]
mod tests {
    use rquickjs::{Context, Runtime};

    use super::{CountingAllocator, Heap};

    /// A script that makes small objects, large values and cycles, and grows an array.
    const WORK: &str = "(() => { const a = []; for (let i = 0; i < 2000; i++) { const o = { i, t: 'x'.repeat(i % 700) }; o.self = o; a.push(o) } return a.length })()";

    fn start() -> (std::sync::Arc<Heap>, Runtime, Context) {
        let heap = Heap::new();
        let runtime = Runtime::new_with_alloc(CountingAllocator(heap.clone())).unwrap();
        let context = Context::full(&runtime).unwrap();
        (heap, runtime, context)
    }

    #[test]
    fn the_count_returns_to_its_start_after_a_call_and_to_zero_after_the_runtime() {
        let (heap, runtime, context) = start();
        let run = || {
            let done = context.with(|ctx| ctx.eval::<usize, _>(WORK).unwrap());
            assert_eq!(done, 2000);
            runtime.run_gc();
        };
        // The first run makes the atoms and the shapes that stay.
        run();
        let before = heap.used();
        run();
        assert_eq!(heap.used(), before);
        assert!(!heap.refused());
        drop(context);
        drop(runtime);
        assert_eq!(heap.used(), 0);
    }

    #[test]
    fn a_gc_is_due_past_half_the_way_to_the_limit_and_not_after_it_ran() {
        let (heap, runtime, context) = start();
        // QuickJS runs no GC of its own here, so the garbage stays until the GC of the test.
        runtime.set_gc_threshold(usize::MAX);
        heap.set_limit(heap.used() + 8 * 1024 * 1024);
        assert!(!heap.gc_due());
        let garbage = "(() => { for (let i = 0; i < 2500; i++) { const o = { t: 'g'.repeat(2048 + (i % 8)) }; o.self = o } })()";
        context.with(|ctx| ctx.eval::<(), _>(garbage).unwrap());
        assert!(heap.gc_due());
        runtime.run_gc();
        heap.collected();
        assert!(!heap.gc_due());
        // Half the way to the limit is below the least step: no line, so no GC at each safe point.
        heap.set_limit(heap.used() + super::MIN_GC_STEP);
        context
            .with(|ctx| ctx.eval::<(), _>("(() => { const o = { t: 'g'.repeat(1 << 19) }; o.self = o; globalThis.kept = o })()").unwrap());
        assert!(!heap.gc_due());
    }

    #[test]
    fn a_refusal_stays_and_no_catch_of_the_script_takes_it() {
        for work in
            ["const a = []; for (;;) a.push({ i: a.length })", "JSON.parse('[' + '{},'.repeat(1 << 18) + '0]')", "'x'.repeat(8 << 20)"]
        {
            let (heap, runtime, context) = start();
            heap.set_limit(heap.used() + 4 * 1024 * 1024);
            let script = format!("(() => {{ try {{ {work}; return 'done' }} catch {{ return 'caught' }} }})()");
            let end = context.with(|ctx| ctx.eval::<String, _>(script).map_err(|_| ctx.catch().is_uncatchable_error()));
            assert_eq!(end, Err(true), "{work}");
            assert!(heap.refused(), "{work}");
            let limit = heap.limit.load(std::sync::atomic::Ordering::Relaxed);
            assert!(heap.used() <= limit + super::AFTER_REFUSAL_BYTES, "{work}");
            drop(context);
            drop(runtime);
            assert_eq!(heap.used(), 0, "{work}");
        }
    }
}
