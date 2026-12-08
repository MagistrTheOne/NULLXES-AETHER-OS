//! x86_64 primitives for the bootstrap CPU.

use core::arch::{
    asm,
    x86_64::{CpuidResult, __cpuid_count},
};

/// # Safety
/// The caller must execute at CPL 0.
#[inline]
pub(crate) unsafe fn cli() {
    // SAFETY: The caller guarantees CPL 0.
    unsafe { asm!("cli", options(nostack)) };
}

/// # Safety
/// The caller must execute at CPL 0 and provide a working interrupt table,
/// interrupt handlers, and interrupt stacks before enabling interrupts.
#[inline]
#[allow(dead_code)] // Reserved for interrupt initialization after STAGE 03.0.
pub(crate) unsafe fn sti() {
    // SAFETY: The caller guarantees privilege and interrupt readiness.
    unsafe { asm!("sti", options(nostack)) };
}

/// # Safety
/// The caller must execute at CPL 0 and be prepared for events that can
/// resume the CPU, including non-maskable interrupts.
#[inline]
pub(crate) unsafe fn hlt() {
    // SAFETY: The caller guarantees CPL 0 and owns the idle policy.
    unsafe { asm!("hlt", options(nostack, preserves_flags)) };
}

#[inline]
#[allow(dead_code)] // Available for future spin loops.
pub(crate) fn pause() {
    // SAFETY: PAUSE is unprivileged and does not touch the stack or memory.
    unsafe { asm!("pause", options(nomem, nostack, preserves_flags)) };
}

#[inline]
pub(crate) fn read_rflags() -> u64 {
    let flags: u64;
    // SAFETY: The balanced push/pop uses the current valid stack and restores
    // RSP. This target disables the red zone.
    unsafe { asm!("pushfq", "pop {}", out(reg) flags, options(preserves_flags)) };
    flags
}

/// # Safety
/// The caller must execute at CPL 0.
#[inline]
pub(crate) unsafe fn read_cr0() -> u64 {
    let value: u64;
    // SAFETY: The caller guarantees CPL 0. MOV reads CR0 without modifying it.
    unsafe { asm!("mov {}, cr0", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

/// # Safety
/// The caller must execute at CPL 0.
#[inline]
pub(crate) unsafe fn read_cr2() -> u64 {
    let value: u64;
    // SAFETY: The caller guarantees CPL 0. MOV reads CR2 without modifying it.
    unsafe { asm!("mov {}, cr2", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

/// # Safety
/// The caller must execute at CPL 0.
#[inline]
pub(crate) unsafe fn read_cr3() -> u64 {
    let value: u64;
    // SAFETY: The caller guarantees CPL 0. MOV reads CR3 without modifying it.
    unsafe { asm!("mov {}, cr3", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

/// # Safety
/// The caller must execute at CPL 0.
#[inline]
pub(crate) unsafe fn read_cr4() -> u64 {
    let value: u64;
    // SAFETY: The caller guarantees CPL 0. MOV reads CR4 without modifying it.
    unsafe { asm!("mov {}, cr4", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

#[inline]
pub(crate) fn cpuid(leaf: u32, subleaf: u32) -> CpuidResult {
    // SAFETY: CPUID is supported in the x86_64 entry environment and
    // unprivileged. The intrinsic preserves compiler-owned registers.
    unsafe { __cpuid_count(leaf, subleaf) }
}
