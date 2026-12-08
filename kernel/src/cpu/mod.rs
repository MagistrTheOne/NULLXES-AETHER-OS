pub(crate) mod instructions;

use core::{mem::MaybeUninit, ptr};
use instructions::{cli, cpuid, hlt, read_cr0, read_cr2, read_cr3, read_cr4, read_rflags};

/// Raw debugger data from the bootstrap CPU. This layout is internal.
#[repr(C)]
struct CpuSnapshot {
    rflags: u64,
    cr0: u64,
    cr2: u64,
    cr3: u64,
    cr4: u64,
    vendor: [u8; 12],
    max_basic_leaf: u32,
    max_extended_leaf: u32,
    signature: u32,
    features_ecx: u32,
    features_edx: u32,
    extended_features_edx: u32,
}

#[unsafe(no_mangle)]
static mut AETHER_EARLY_CPU: MaybeUninit<CpuSnapshot> = MaybeUninit::zeroed();

/// # Safety
/// Call once at CPL 0 on the bootstrap CPU. No concurrent access to the
/// snapshot is permitted during initialization.
pub(crate) unsafe fn initialize() {
    // SAFETY: The bootstrap entry guarantees CPL 0.
    unsafe { cli() };

    let basic = cpuid(0, 0);
    let extended = cpuid(0x8000_0000, 0);
    let mut vendor = [0; 12];
    vendor[0..4].copy_from_slice(&basic.ebx.to_le_bytes());
    vendor[4..8].copy_from_slice(&basic.edx.to_le_bytes());
    vendor[8..12].copy_from_slice(&basic.ecx.to_le_bytes());

    let standard_features = (basic.eax >= 1).then(|| cpuid(1, 0));
    let extended_features = (extended.eax >= 0x8000_0001).then(|| cpuid(0x8000_0001, 0));

    // SAFETY: These reads are allowed at CPL 0 and leave the registers intact.
    let (cr0, cr2, cr3, cr4) = unsafe { (read_cr0(), read_cr2(), read_cr3(), read_cr4()) };
    let snapshot = CpuSnapshot {
        rflags: read_rflags(),
        cr0,
        cr2,
        cr3,
        cr4,
        vendor,
        max_basic_leaf: basic.eax,
        max_extended_leaf: extended.eax,
        signature: standard_features.as_ref().map_or(0, |leaf| leaf.eax),
        features_ecx: standard_features.as_ref().map_or(0, |leaf| leaf.ecx),
        features_edx: standard_features.as_ref().map_or(0, |leaf| leaf.edx),
        extended_features_edx: extended_features.as_ref().map_or(0, |leaf| leaf.edx),
    };

    // SAFETY: The mapped kernel owns this aligned static. The bootstrap CPU
    // is its only writer. Volatile keeps the snapshot available to a debugger.
    unsafe { ptr::write_volatile(&raw mut AETHER_EARLY_CPU, MaybeUninit::new(snapshot)) };
}

/// # Safety
/// The caller must execute at CPL 0 in the mapped early kernel environment.
pub(crate) unsafe fn halt_forever() -> ! {
    // SAFETY: The caller guarantees CPL 0. A resumable event can return from
    // HLT, so the loop halts again without enabling maskable interrupts.
    unsafe {
        cli();
        loop {
            hlt();
        }
    }
}
