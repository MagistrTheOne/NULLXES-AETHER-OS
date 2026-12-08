#![no_std]
#![no_main]
#![deny(unsafe_op_in_unsafe_fn)]

mod boot;
mod cpu;
mod debug;
mod panic;

use boot::protocol::AetherBootInfo;

/// Kernel entry point invoked by the loader using the System V ABI.
///
/// # Safety
/// The loader must enter with CPL 0 in 64-bit long mode, IF and DF clear,
/// a mapped kernel and System V stack, and a readable BootInfo allocation
/// if the pointer is non-null and aligned.
#[unsafe(no_mangle)]
#[unsafe(link_section = ".text.entry")]
pub unsafe extern "sysv64" fn aether_kernel_entry(boot_info: *const AetherBootInfo) -> ! {
    debug::write(b"AETHER KERNEL ENTRY\n");
    // SAFETY: The loader contract supplies the mapped backing storage.
    if !unsafe { boot::protocol::validate(boot_info) } {
        debug::write(b"AETHER BOOTINFO INVALID\n");
        // SAFETY: Even an invalid BootInfo does not change the CPL contract.
        unsafe { cpu::halt_forever() };
    }

    debug::write(b"AETHER BOOTINFO VALID\n");
    // SAFETY: The loader enters on a single bootstrap CPU at CPL 0.
    unsafe {
        cpu::initialize();
        debug::write(b"AETHER KERNEL ONLINE\n");
        cpu::halt_forever()
    }
}
