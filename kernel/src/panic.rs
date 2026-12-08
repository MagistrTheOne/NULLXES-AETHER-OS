use core::panic::PanicInfo;

#[panic_handler]
fn panic(_info: &PanicInfo<'_>) -> ! {
    crate::debug::write(b"AETHER KERNEL PANIC\n");
    // SAFETY: All kernel code in STAGE 03.0 runs at CPL 0 under the entry
    // contract. Halt without depending on a console, heap, or firmware.
    unsafe { crate::cpu::halt_forever() }
}
