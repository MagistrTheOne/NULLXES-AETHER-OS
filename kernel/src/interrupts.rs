//! STAGE 03.6: own early exception IDT.
//! IRQs remain disabled; PIC/APIC/timer and returning handlers are future work.
use core::{arch::{asm, global_asm}, cell::UnsafeCell, mem::size_of};
#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Gate {
    lo: u16, cs: u16, ist: u8, flags: u8,
    mid: u16, hi: u32, zero: u32,
}
impl Gate {
    const EMPTY: Self = Self {
        lo: 0, cs: 0, ist: 0, flags: 0, mid: 0, hi: 0, zero: 0,
    };
    fn new(target: u64, cs: u16, ist: u8) -> Self {
        Self {
            lo: target as u16, cs, ist, flags: 0x8e,
            mid: (target >> 16) as u16, hi: (target >> 32) as u32, zero: 0,
        }
    }
}
#[repr(C, packed)]
struct Idtr { limit: u16, base: u64 }
struct Idt(core::cell::UnsafeCell<[Gate; 256]>);
// SAFETY: only BSP writes this static with IF=0.
unsafe impl Sync for Idt {}
static IDT: Idt = Idt(UnsafeCell::new([Gate::EMPTY; 256]));
unsafe extern "C" {
    fn aether_kernel_exception();
    fn aether_kernel_double_fault();
    fn aether_pit_irq0();
    fn aether_reschedule_irq();
    fn aether_user_gate();
    fn aether_user_pf_gate();
    fn aether_user_gp_gate();
}
/// # Safety
/// CPL0 with valid loader GDT, TSS and IST1/IST2; BSP, IF=0.
pub(crate) unsafe fn initialize() {
    let cs: u16;
    unsafe { asm!("mov {0:x}, cs", out(reg) cs, options(nomem, nostack, preserves_flags)) };
    let normal = aether_kernel_exception as *const () as u64;
    let double = aether_kernel_double_fault as *const () as u64;
    let gates = unsafe { &mut *IDT.0.get() };
    for (i, gate) in gates.iter_mut().enumerate() {
        *gate = Gate::new(if i == 8 { double } else if i == 32 {
            aether_pit_irq0 as *const () as u64
        } else if i == 48 { aether_reschedule_irq as *const () as u64
        } else if i == 128 { aether_user_gate as *const () as u64
        } else if i == 14 { aether_user_pf_gate as *const () as u64
        } else if i == 13 { aether_user_gp_gate as *const () as u64
        } else { normal }, cs, if i == 8 { 2 } else if i == 32 || i == 48 || i == 128 { 0 } else { 1 });
        if i == 128 { gate.flags = 0xee; }
    }
    let descriptor = Idtr {
        limit: (size_of::<[Gate; 256]>() - 1) as u16,
        base: gates.as_ptr() as u64,
    };
    unsafe { asm!("lidt [{}]", in(reg) &descriptor, options(readonly, nostack, preserves_flags)) };
}
global_asm!(r#"
    .text
    .p2align 4
    .globl aether_kernel_exception
aether_kernel_exception:
    cli
    cld
    lea rsi, [rip + .Lexception]
    jmp .Lprint
    .globl aether_kernel_double_fault
aether_kernel_double_fault:
    cli
    cld
    lea rsi, [rip + .Ldouble]
.Lprint:
    lodsb
    test al, al
    jz .Lhalt
    out 0xe9, al
    jmp .Lprint
.Lhalt:
    hlt
    jmp .Lhalt
.Lexception:
    .asciz "AETHER KERNEL EXCEPTION HALT\n"
.Ldouble:
    .asciz "AETHER KERNEL DOUBLE FAULT HALT\n"
"#);

// Switch from the synchronous boot validator to scheduled user gates.
unsafe extern "C" {
    fn aether_rt_0();
    fn aether_rt_1();
    fn aether_rt_3();
    fn aether_rt_4();
    fn aether_rt_5();
    fn aether_rt_6();
    fn aether_rt_7();
    fn aether_rt_10();
    fn aether_rt_11();
    fn aether_rt_12();
    fn aether_rt_13();
    fn aether_rt_14();
    fn aether_rt_16();
    fn aether_rt_17();
    fn aether_rt_19();
    fn aether_rt_21();
    fn aether_rt_128();
    fn aether_irq_1();
    fn aether_irq_2();
    fn aether_irq_3();
    fn aether_irq_4();
    fn aether_irq_5();
    fn aether_irq_6();
    fn aether_irq_7();
    fn aether_irq_8();
    fn aether_irq_9();
    fn aether_irq_10();
    fn aether_irq_11();
    fn aether_irq_12();
    fn aether_irq_13();
    fn aether_irq_14();
    fn aether_irq_15();
}
pub(crate) unsafe fn install_runtime() {
    let cs: u16;
    unsafe { asm!("mov {0:x}, cs", out(reg) cs, options(nomem, nostack, preserves_flags)); }
    let gates = unsafe { &mut *IDT.0.get() };
    for (vector, target) in [(0usize, aether_rt_0 as *const () as u64),
        (1usize, aether_rt_1 as *const () as u64),
        (3usize, aether_rt_3 as *const () as u64),
        (4usize, aether_rt_4 as *const () as u64),
        (5usize, aether_rt_5 as *const () as u64),
        (6usize, aether_rt_6 as *const () as u64),
        (7usize, aether_rt_7 as *const () as u64),
        (10usize, aether_rt_10 as *const () as u64),
        (11usize, aether_rt_11 as *const () as u64),
        (12usize, aether_rt_12 as *const () as u64),
        (13usize, aether_rt_13 as *const () as u64),
        (14usize, aether_rt_14 as *const () as u64),
        (16usize, aether_rt_16 as *const () as u64),
        (17usize, aether_rt_17 as *const () as u64),
        (19usize, aether_rt_19 as *const () as u64),
        (21usize, aether_rt_21 as *const () as u64),
        (128usize, aether_rt_128 as *const () as u64)] {
        gates[vector] = Gate::new(target, cs, 0);
        if vector == 128 { gates[vector].flags = 0xee; }
    }
    for (line, target) in [(1usize, aether_irq_1 as *const () as u64),
        (2usize, aether_irq_2 as *const () as u64),
        (3usize, aether_irq_3 as *const () as u64),
        (4usize, aether_irq_4 as *const () as u64),
        (5usize, aether_irq_5 as *const () as u64),
        (6usize, aether_irq_6 as *const () as u64),
        (7usize, aether_irq_7 as *const () as u64),
        (8usize, aether_irq_8 as *const () as u64),
        (9usize, aether_irq_9 as *const () as u64),
        (10usize, aether_irq_10 as *const () as u64),
        (11usize, aether_irq_11 as *const () as u64),
        (12usize, aether_irq_12 as *const () as u64),
        (13usize, aether_irq_13 as *const () as u64),
        (14usize, aether_irq_14 as *const () as u64),
        (15usize, aether_irq_15 as *const () as u64)] {
        gates[32 + line] = Gate::new(target, cs, 0);
    }
}
