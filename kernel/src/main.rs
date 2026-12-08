#![no_std]
#![no_main]
#![deny(unsafe_op_in_unsafe_fn)]

mod boot;
mod cpu;
mod panic;

use boot::protocol::AetherBootInfo;

/// Kernel entry point invoked by the future loader using the System V ABI.
///
/// # Safety
/// The loader must enter with CPL 0 in 64-bit long mode, IF and DF clear,
/// a mapped kernel and System V stack, and a readable BootInfo allocation
/// if the pointer is non-null and aligned.
#[unsafe(no_mangle)]
#[unsafe(link_section = ".text.entry")]
pub unsafe extern "sysv64" fn aether_kernel_entry(boot_info: *const AetherBootInfo) -> ! {
    // SAFETY: The loader contract supplies the mapped backing storage.
    if !unsafe { boot::protocol::validate(boot_info) } {
        // SAFETY: Even an invalid BootInfo does not change the CPL contract.
        unsafe { cpu::halt_forever() };
    }

    // SAFETY: The loader enters on a single bootstrap CPU at CPL 0.
    unsafe {
        cpu::initialize();
        cpu::halt_forever()
    }
}
