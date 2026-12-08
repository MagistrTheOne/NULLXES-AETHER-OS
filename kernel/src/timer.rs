//! STAGE 03.8: legacy 8259 PIC + PIT IRQ0, bootstrap CPU only.
//! QEMU/PC compatibility path. APIC and SMP are future work.
use core::{arch::{asm, global_asm}, sync::atomic::{AtomicU64, Ordering}};
use crate::debug;

static TICKS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn ticks() -> u64 { TICKS.load(Ordering::Relaxed) }

#[inline]
unsafe fn outb(port: u16, value: u8) {
    unsafe { asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack, preserves_flags)) }
}
#[inline]
unsafe fn wait() { unsafe { outb(0x80, 0) } }

/// # Safety
/// CPL0, IF=0, IDT vector 0x20 points to a valid IRQ0 iretq stub.
/// Do not call after enabling interrupts.
pub(crate) unsafe fn initialize() {
    // Mask everything while remapping. Explicit masks are restored below.
    unsafe {
        outb(0x21, 0xff); outb(0xa1, 0xff);
        outb(0x20, 0x11); wait();
        outb(0xa0, 0x11); wait();
        outb(0x21, 0x20); wait(); // master IRQ0..7 => 0x20..0x27
        outb(0xa1, 0x28); wait(); // slave IRQ8..15 => 0x28..0x2f
        outb(0x21, 0x04); wait(); // slave connected on IRQ2
        outb(0xa1, 0x02); wait();
        outb(0x21, 0x01); wait(); // 8086 mode
        outb(0xa1, 0x01); wait();

        // PIT channel 0: mode 2 rate generator, ~100 Hz.
        let divisor: u16 = 11932;
        outb(0x43, 0x34);
        outb(0x40, divisor as u8);
        outb(0x40, (divisor >> 8) as u8);

        // Only IRQ0 unmasked; slave and other master IRQs remain masked.
        outb(0xa1, 0xff);
        outb(0x21, 0xfe);
    }
    debug::write(b"AETHER PIC REMAPPED\n");
    debug::write(b"AETHER PIT 100HZ ARMED\n");
}

#[unsafe(no_mangle)]
extern "C" fn aether_pit_tick() {
    let count = TICKS.fetch_add(1, Ordering::Relaxed) + 1;
    if count == 1 { debug::write(b"AETHER IRQ0 FIRST TICK\n"); }
    if count == 100 { debug::write(b"AETHER PIT 100 TICKS PASS\n"); }
    // Master PIC end-of-interrupt; no slave EOI for IRQ0.
    unsafe { outb(0x20, 0x20) };
}

// IRQ0 is an interrupt gate. CPU saves RIP/CS/RFLAGS and clears IF.
// Preserve all caller-saved AND callee-saved GPRs; align stack before Rust call.
// No error code is pushed for IRQ0. Return with iretq, not ret.
global_asm!(r#"
    .text
    .p2align 4
    .globl aether_pit_irq0
aether_pit_irq0:
    cld
    push rax
    push rcx
    push rdx
    push rbx
    push rbp
    push rsi
    push rdi
    push r8
    push r9
    push r10
    push r11
    push r12
    push r13
    push r14
    push r15
    mov r12, rsp
    and rsp, -16
    call aether_pit_tick
    mov rsp, r12
    pop r15
    pop r14
    pop r13
    pop r12
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdi
    pop rsi
    pop rbp
    pop rbx
    pop rdx
    pop rcx
    pop rax
    iretq
"#);
