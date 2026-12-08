//! BSP device registry, 8259 PIC routing and polled 16550 UART.
use core::{arch::asm, cell::UnsafeCell};
use crate::{context::Frame, debug, scheduler, timer};
const MAX: usize = 8;
struct Driver {
    name: &'static [u8], irq: Option<u8>, init: fn() -> Result<(), &'static str>,
    interrupt: Option<fn() -> bool>, write: Option<fn(&[u8]) -> usize>,
}
struct Registry(UnsafeCell<[Option<Driver>; MAX]>);
// Populated before IF=1, immutable after boot.
unsafe impl Sync for Registry {}
static DEVICES: Registry = Registry(UnsafeCell::new([const { None }; MAX]));
#[inline] pub(crate) fn outb(port: u16, value: u8) {
    unsafe { asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack, preserves_flags)); }
}
#[inline] pub(crate) fn inb(port: u16) -> u8 {
    let value: u8;
    unsafe { asm!("in al, dx", in("dx") port, out("al") value, options(nomem, nostack, preserves_flags)); }
    value
}
fn wait() { outb(0x80, 0); }
fn pic_init() {
    outb(0x21, 0xff); outb(0xa1, 0xff);
    outb(0x20, 0x11); wait(); outb(0xa0, 0x11); wait();
    outb(0x21, 0x20); wait(); outb(0xa1, 0x28); wait();
    outb(0x21, 4); wait(); outb(0xa1, 2); wait();
    outb(0x21, 1); wait(); outb(0xa1, 1); wait();
    outb(0x21, 0xff); outb(0xa1, 0xff);
    debug::write(b"AETHER PIC REMAPPED\n");
}
fn register(driver: Driver) -> Result<usize, &'static str> {
    let devices = unsafe { &mut *DEVICES.0.get() };
    if let Some(line) = driver.irq {
        if line >= 16 || line == 2 || driver.interrupt.is_none() ||
            devices.iter().flatten().any(|d| d.irq == Some(line)) {
            return Err("invalid or occupied IRQ");
        }
    } else if driver.interrupt.is_some() { return Err("IRQ handler without line"); }
    let slot = devices.iter().position(Option::is_none).ok_or("driver registry full")?;
    (driver.init)()?;
    debug::write(b"AETHER DRIVER ONLINE: ");
    debug::write(driver.name);
    debug::write(b"\n");
    devices[slot] = Some(driver);
    Ok(slot)
}
fn enable_registered_irqs() {
    let mut mask = 0xffffu16;
    for device in unsafe { &*DEVICES.0.get() }.iter().flatten() {
        if let Some(line) = device.irq {
            mask &= !(1u16 << line);
            if line >= 8 { mask &= !(1u16 << 2); }
        }
    }
    outb(0xa1, (mask >> 8) as u8);
    outb(0x21, mask as u8);
}
fn spurious(line: u8) -> bool {
    if line == 7 || line == 15 {
        let port = if line == 7 { 0x20 } else { 0xa0 };
        outb(port, 0x0b);
        if inb(port) & 0x80 == 0 {
            if line == 15 { outb(0x20, 0x20); }
            return true;
        }
    }
    false
}
fn ack(line: u8) {
    if line >= 8 { outb(0xa0, 0x20); }
    outb(0x20, 0x20);
}
pub(crate) fn dispatch(frame: *mut Frame, line: u8) -> *mut Frame {
    if line >= 16 { scheduler::fail(b"invalid PIC line"); }
    if spurious(line) { return frame; }
    let mut reschedule = false;
    for device in unsafe { &*DEVICES.0.get() }.iter().flatten() {
        if device.irq == Some(line) {
            if let Some(handler) = device.interrupt { reschedule = handler(); }
            break;
        }
    }
    ack(line);
    if reschedule { scheduler::on_tick(frame) } else { frame }
}
#[unsafe(no_mangle)]
extern "sysv64" fn aether_device_irq(frame: *mut Frame, line: u64) -> *mut Frame {
    dispatch(frame, line as u8)
}
const COM1: u16 = 0x3f8;
fn uart_init() -> Result<(), &'static str> {
    let old = inb(COM1+7);
    outb(COM1+7, 0x5a);
    let first = inb(COM1+7);
    outb(COM1+7, 0xa5);
    let second = inb(COM1+7);
    outb(COM1+7, old);
    if first != 0x5a || second != 0xa5 { return Err("UART not detected"); }
    outb(COM1+3, 3);
    outb(COM1+1, 0);
    outb(COM1+3, 0x80);
    outb(COM1, 1); outb(COM1+1, 0);
    outb(COM1+3, 3);
    outb(COM1+2, 0xc7);
    outb(COM1+4, 3);
    Ok(())
}
fn uart_write(bytes: &[u8]) -> usize {
    let mut done = 0;
    for &byte in bytes {
        let mut ready = false;
        for _ in 0..100_000 {
            if inb(COM1+5) & 0x20 != 0 { ready = true; break; }
            core::hint::spin_loop();
        }
        if !ready { break; }
        outb(COM1, byte);
        done += 1;
    }
    done
}
pub(crate) fn write(id: usize, bytes: &[u8]) -> Result<usize, &'static str> {
    let _irq = scheduler::IrqGuard::new();
    let driver = unsafe { &*DEVICES.0.get() }.get(id).and_then(Option::as_ref)
        .ok_or("unknown device")?;
    Ok(driver.write.ok_or("device not writable")?(bytes))
}
pub(crate) fn initialize() -> Result<(), &'static str> {
    if crate::cpu::instructions::read_rflags() & 0x200 != 0 { return Err("driver init IF set"); }
    pic_init();
    register(Driver { name: b"PIT8254", irq: Some(0), init: timer::initialize,
        interrupt: Some(timer::on_irq), write: None })?;
    if let Ok(id) = register(Driver { name: b"COM1 16550", irq: None,
        init: uart_init, interrupt: None, write: Some(uart_write) }) {
        let _ = write(id, b"AETHER COM1 DRIVER ONLINE\r\n");
    } else { debug::write(b"AETHER OPTIONAL COM1 UNAVAILABLE\n"); }
    match crate::input::initialize() {
        Ok(mouse) => {
            register(Driver { name: b"PS2 KEYBOARD", irq: Some(1), init: crate::input::ready,
                interrupt: Some(crate::input::on_irq), write: None })?;
            if mouse {
                register(Driver { name: b"PS2 MOUSE", irq: Some(12), init: crate::input::ready,
                    interrupt: Some(crate::input::on_irq), write: None })?;
            }
        }
        Err(e) => { debug::write(b"AETHER INPUT UNAVAILABLE: "); debug::write(e.as_bytes()); debug::write(b"\n"); }
    }
    enable_registered_irqs();
    debug::write(b"AETHER DEVICE DRIVER FRAMEWORK ONLINE\n");
    Ok(())
}

#[inline] pub(crate) fn outl(port: u16, value: u32) {
    unsafe { asm!("out dx, eax", in("dx") port, in("eax") value, options(nomem, nostack, preserves_flags)); }
}
#[inline] pub(crate) fn inl(port: u16) -> u32 {
    let value: u32;
    unsafe { asm!("in eax, dx", in("dx") port, out("eax") value, options(nomem, nostack, preserves_flags)); }
    value
}
#[inline] pub(crate) fn outw(port: u16, value: u16) {
    unsafe { asm!("out dx, ax", in("dx") port, in("ax") value, options(nomem, nostack, preserves_flags)); }
}
