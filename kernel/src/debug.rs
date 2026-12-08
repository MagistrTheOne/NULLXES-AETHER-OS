use core::arch::asm;

pub(crate) fn write(message: &[u8]) {
    for &byte in message {
        // SAFETY: The kernel runs at CPL 0. Port 0xE9 is QEMU debugcon and
        // needs no firmware protocol or mapped memory.
        unsafe { asm!("out 0xe9, al", in("al") byte, options(nomem, nostack, preserves_flags)) };
    }
}
