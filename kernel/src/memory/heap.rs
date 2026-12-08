//! STAGE 03.5: single-BSP 1 MiB bump allocator.
//! Deallocation intentionally does not reclaim space.
use core::{alloc::{GlobalAlloc, Layout}, cell::UnsafeCell};
use super::vmm::{HEAP_START, HEAP_PAGES};

struct Bump(UnsafeCell<usize>);
// SAFETY: only BSP executes; allocator mutation is protected by an IRQ guard.
unsafe impl Sync for Bump {}
#[global_allocator]
static HEAP: Bump = Bump(UnsafeCell::new(0));

unsafe impl GlobalAlloc for Bump {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _irq = crate::scheduler::IrqGuard::new();
        let offset = unsafe { &mut *self.0.get() };
        let current = match (HEAP_START as usize).checked_add(*offset) {
            Some(v) => v, None => return core::ptr::null_mut(),
        };
        let aligned = match current.checked_add(layout.align() - 1) {
            Some(v) => v & !(layout.align() - 1),
            None => return core::ptr::null_mut(),
        };
        let end = match aligned.checked_add(layout.size()) {
            Some(v) => v, None => return core::ptr::null_mut(),
        };
        if end > HEAP_START as usize + HEAP_PAGES * 4096 {
            return core::ptr::null_mut();
        }
        *offset = end - HEAP_START as usize;
        aligned as *mut u8
    }
    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {}
}


/// Allocate a diagnostic block using the installed global bump allocator.
/// # Safety
/// Only call after VMM maps the heap, on the single BSP with IF=0.
pub(crate) unsafe fn allocate_probe(layout: Layout) -> *mut u8 {
    // SAFETY: caller upholds allocator's early single-BSP contract.
    unsafe { core::alloc::GlobalAlloc::alloc(&HEAP, layout) }
}
