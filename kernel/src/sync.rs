//! BSP blocking semaphore and mutex. Static addresses identify wait queues.
//! No allocation, no spin waiting, no IRQ-side blocking, no SMP.
use core::cell::UnsafeCell;
use crate::{cpu, scheduler::{self, IrqGuard}};

fn require_if() {
    if cpu::instructions::read_rflags() & 0x200 == 0 {
        scheduler::fail(b"blocking primitive with IF clear");
    }
}

pub(crate) struct Semaphore { count: UnsafeCell<usize>, limit: usize }
// SAFETY: all count accesses occur with IF clear on the BSP.
unsafe impl Sync for Semaphore {}
impl Semaphore {
    pub(crate) const fn new(initial: usize, limit: usize) -> Self {
        assert!(initial <= limit && limit > 0);
        Self { count: UnsafeCell::new(initial), limit }
    }
    fn key(&'static self) -> usize { self as *const Self as usize }
    pub(crate) fn acquire(&'static self) {
        require_if();
        let _guard = IrqGuard::new();
        loop {
            unsafe {
                let n = self.count.get().read();
                if n != 0 { self.count.get().write(n - 1); return; }
            }
            scheduler::park(self.key());
        }
    }
    pub(crate) fn release(&'static self) -> Result<(), &'static str> {
        let _guard = IrqGuard::new();
        unsafe {
            let n = self.count.get().read();
            if n == self.limit { return Err("semaphore overflow"); }
            self.count.get().write(n + 1);
        }
        scheduler::wake_one(self.key());
        Ok(())
    }
}

pub(crate) struct Mutex<T> { owner: UnsafeCell<usize>, value: UnsafeCell<T> }
// SAFETY: ownership is serialized with IRQ guards; T is accessible only to owner.
unsafe impl<T: Send> Sync for Mutex<T> {}
impl<T: 'static> Mutex<T> {
    pub(crate) const fn new(value: T) -> Self {
        Self { owner: UnsafeCell::new(0), value: UnsafeCell::new(value) }
    }
    fn key(&'static self) -> usize { self as *const Self as usize }
    pub(crate) fn lock(&'static self) -> MutexGuard<T> {
        require_if();
        let _irq = IrqGuard::new();
        let id = scheduler::current_id();
        loop {
            unsafe {
                let owner = self.owner.get().read();
                if owner == id { scheduler::fail(b"recursive mutex lock"); }
                if owner == 0 {
                    self.owner.get().write(id);
                    return MutexGuard { mutex: self, _not_send: core::marker::PhantomData };
                }
            }
            scheduler::park(self.key());
        }
    }
}
pub(crate) struct MutexGuard<T: 'static> {
    mutex: &'static Mutex<T>,
    _not_send: core::marker::PhantomData<*mut ()>,
}
impl<T> core::ops::Deref for MutexGuard<T> {
    type Target = T;
    fn deref(&self) -> &T { unsafe { &*self.mutex.value.get() } }
}
impl<T> core::ops::DerefMut for MutexGuard<T> {
    fn deref_mut(&mut self) -> &mut T { unsafe { &mut *self.mutex.value.get() } }
}
impl<T> Drop for MutexGuard<T> {
    fn drop(&mut self) {
        let _irq = IrqGuard::new();
        let id = scheduler::current_id();
        unsafe {
            if self.mutex.owner.get().read() != id { scheduler::fail(b"mutex owner mismatch"); }
            self.mutex.owner.get().write(0);
        }
        scheduler::wake_one(self.mutex.key());
    }
}
