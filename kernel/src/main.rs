#![no_std]
#![no_main]
#![deny(unsafe_op_in_unsafe_fn)]

mod boot;
mod cpu;
mod context;
mod debug;
mod drivers;
mod graphics;
mod gpu;
mod input;
mod net;
mod netstack;
mod xstate;
mod security;
mod usercopy;
mod smp;
mod ap;
mod work;
mod shared;
mod compositor;
mod clipboard;
mod io;
mod pci;
mod storage;
mod diskfs;
mod nvme;
mod datafs;
mod gui;
mod elf;
mod process;
mod interrupts;
mod memory;
mod panic;
mod runtime;
mod scheduler;
mod sync;
mod syscall;
mod timer;
mod user;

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
    }

    // SAFETY: BootInfo was validated and the loader identity-mapped its
    // final memory-map buffer. We remain on the single BSP with IF=0.
    let info = unsafe { &*boot_info };
    if let Err(reason) = unsafe { memory::initialize(info) } {
        debug::write(b"AETHER PMM INIT FAILED: ");
        debug::write(reason.as_bytes());
        debug::write(b"\n");
    }
    // SAFETY: STAGE 03.2 loader identity-maps its active paging arena.
    let mut mapper = match unsafe { memory::vmm::Mapper::initialize() } {
        Ok(mapper) => mapper,
        Err(reason) => {
            debug::write(b"AETHER VMM FAILED: ");
            debug::write(reason.as_bytes());
            debug::write(b"\n");
            unsafe { cpu::halt_forever() }
        }
    };
    if let Err(reason) = mapper.map_heap() {
        debug::write(b"AETHER VMM FAILED: ");
        debug::write(reason.as_bytes());
        debug::write(b"\n");
        unsafe { cpu::halt_forever() }
    }
    debug::write(b"AETHER VMM ONLINE\n");
    debug::write(b"AETHER KERNEL HEAP ONLINE\n");

    // SAFETY: loader GDT/TSS and IST1/IST2 remain valid, BSP IF=0.
    unsafe { interrupts::initialize() };
    debug::write(b"AETHER EXCEPTION IDT ONLINE\n");
    if let Err(reason) = runtime::validate(&mut mapper) {
        debug::write(b"AETHER RUNTIME VALIDATION FAILED: ");
        debug::write(reason.as_bytes());
        debug::write(b"\n");
        unsafe { cpu::halt_forever() }
    }
    if let Err(reason) = user::validate(&mut mapper) {
        debug::write(b"AETHER RING3 SETUP FAILED: ");
        debug::write(reason.as_bytes());
        debug::write(b"\n");
        unsafe { cpu::halt_forever() }
    }
    unsafe { interrupts::install_runtime(); }
    if let Err(e) = xstate::initialize() {
        debug::write(b"AETHER XSTATE INIT FAILED: ");
        debug::write(e.as_bytes());
        debug::write(b"\n");
        unsafe { cpu::halt_forever(); }
    }
    security::initialize();
    usercopy::enable();
    smp::initialize(info,&mut mapper);
    io::initialize();
    graphics::initialize(info);
    storage::initialize(&mut mapper);
    diskfs::initialize();
    nvme::initialize(&mut mapper);
    datafs::initialize();
    gui::initialize();
    net::initialize(&mut mapper);
    gpu::initialize(&mut mapper);
    compositor::initialize();
    if let Err(e)=scheduler::protect_stacks(&mut mapper){
        debug::write(b"AETHER STACK GUARD INIT FAILED: ");
        debug::write(e.as_bytes());debug::write(b"\n");
        unsafe{cpu::halt_forever();}
    }
    ap::initialize(info,&mut mapper);
    work::initialize();
    shared::initialize();
    debug::write(b"AETHER USER VA 1024 MIB PRIVATE QUOTA 256 MIB REQUEST LIMIT 32 MIB\n");
    process::initialize(mapper);
    if let Err(reason) = drivers::initialize() {
        debug::write(b"AETHER DRIVER INIT FAILED: ");
        debug::write(reason.as_bytes());
        debug::write(b"\n");
        unsafe { cpu::halt_forever() }
    }
    scheduler::run();
}
