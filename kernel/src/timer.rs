//! PIT8254 driver. IRQ routing and PIC acknowledgement belong to drivers.
use core::sync::atomic::{AtomicU64, Ordering};
use crate::{context::Frame, debug, drivers};
static TICKS: AtomicU64 = AtomicU64::new(0);
pub(crate) fn ticks() -> u64 { TICKS.load(Ordering::Relaxed) }
pub(crate) fn initialize() -> Result<(), &'static str> {
    let divisor = 11932u16;
    drivers::outb(0x43, 0x34);
    drivers::outb(0x40, divisor as u8);
    drivers::outb(0x40, (divisor >> 8) as u8);
    debug::write(b"AETHER PIT 100HZ ARMED\n");
    Ok(())
}
pub(crate) fn on_irq() -> bool {
    let count = TICKS.fetch_add(1, Ordering::Relaxed) + 1;
    if count == 1 { debug::write(b"AETHER IRQ0 FIRST TICK\n"); }
    if count == 100 { debug::write(b"AETHER PIT 100 TICKS PASS\n"); }
    true
}
#[unsafe(no_mangle)]
extern "sysv64" fn aether_pit_tick(frame: *mut Frame) -> *mut Frame {
    drivers::dispatch(frame, 0)
}
