//! Mirror of bootloader/src/boot_protocol.rs. Addresses in the payload are physical.

use core::mem::{align_of, offset_of, size_of};

const MAGIC: u64 = u64::from_le_bytes(*b"AETHERBI");
const VERSION: u32 = 2;
const VALID_FINAL_MEMORY_MAP: u64 = 1 << 0;
const VALID_PRELIMINARY_MEMORY_MAP: u64 = 1 << 3;
pub(crate) const VALID_ACPI_TOPOLOGY: u64 = 1 << 4;
pub(crate) const VALID_AP_BOOTSTRAP: u64 = 1 << 5;

#[repr(C)]
pub struct AetherBootInfo {
    pub magic: u64,
    pub protocol_version: u32,
    pub structure_size: u32,
    pub capabilities: u64,
    pub validity: u64,
    pub memory_map_address: u64,
    pub memory_descriptor_count: u64,
    pub memory_descriptor_stride: u32,
    pub memory_descriptor_version: u32,
    pub framebuffer_address: u64,
    pub framebuffer_size: u64,
    pub framebuffer_width: u32,
    pub framebuffer_height: u32,
    pub framebuffer_stride: u32,
    pub framebuffer_pixel_format: u32,
    pub red_mask: u32,
    pub green_mask: u32,
    pub blue_mask: u32,
    pub reserved_mask: u32,

    // Version 2: validated firmware topology snapshot; addresses are diagnostic.
    pub acpi_rsdp: u64,
    pub acpi_madt: u64,
    pub acpi_lapic: u64,
    pub acpi_flags: u32,
    pub acpi_cpu_count: u32,
    pub acpi_ioapic_count: u32,
    pub acpi_iso_count: u32,
    // CPU: APIC ID, ACPI UID, MADT flags.
    pub acpi_cpus: [[u32;3];64],
    // I/O APIC: ID, MMIO physical base, GSI base.
    pub acpi_ioapics: [[u32;3];8],
    // ISA override: source IRQ, GSI, flags.
    pub acpi_isos: [[u32;3];16],
    pub ap_bootstrap_base: u64,
}

const _: () = {
    assert!(size_of::<AetherBootInfo>() == 1208);
    assert!(align_of::<AetherBootInfo>() == 8);
    assert!(offset_of!(AetherBootInfo, validity) == 24);
    assert!(offset_of!(AetherBootInfo, memory_map_address) == 32);
    assert!(offset_of!(AetherBootInfo, framebuffer_address) == 56);
    assert!(offset_of!(AetherBootInfo, framebuffer_pixel_format) == 84);
    assert!(offset_of!(AetherBootInfo, reserved_mask) == 100);
    assert!(offset_of!(AetherBootInfo, acpi_rsdp) == 104);
    assert!(offset_of!(AetherBootInfo, acpi_cpus) == 144);
    assert!(offset_of!(AetherBootInfo, ap_bootstrap_base) == 1200);
};

/// # Safety
/// If the pointer passes the numerical checks, the loader must have mapped
/// a readable, initialized BootInfo page and kept it immutable.
pub(crate) unsafe fn validate(ptr: *const AetherBootInfo) -> bool {
    const PAGE: usize = 4096;
    const LOWER_CANONICAL_END: usize = 1 << 47;
    const PHYSICAL_END: u64 = 1 << 52;
    let address = ptr.addr();
    if address == 0 || address & (PAGE - 1) != 0
        || address.checked_add(size_of::<AetherBootInfo>()).is_none_or(|end| end > LOWER_CANONICAL_END)
    {
        return false;
    }
    // SAFETY: Alignment was checked and the remaining requirements are
    // guaranteed by the loader. All fields are fixed-width integers.
    let info = unsafe { &*ptr };
    let stride = u64::from(info.memory_descriptor_stride);
    let map_end = info.memory_descriptor_count.checked_mul(stride)
        .and_then(|bytes| info.memory_map_address.checked_add(bytes));
    info.magic == MAGIC
        && info.protocol_version == VERSION
        && info.structure_size == size_of::<AetherBootInfo>() as u32
        && info.acpi_cpu_count <= 64 && info.acpi_ioapic_count <= 8 && info.acpi_iso_count <= 16
        && (info.validity & VALID_ACPI_TOPOLOGY == 0 || (info.acpi_cpu_count != 0 && info.acpi_lapic != 0 && info.acpi_lapic & 4095 == 0 && info.acpi_lapic < PHYSICAL_END))
        && (info.validity & VALID_AP_BOOTSTRAP == 0 || (info.ap_bootstrap_base >= 4096 && info.ap_bootstrap_base & 4095 == 0 && info.ap_bootstrap_base <= 0xfe000))
        && info.validity & VALID_FINAL_MEMORY_MAP != 0
        && info.validity & VALID_PRELIMINARY_MEMORY_MAP == 0
        && info.memory_map_address != 0
        && info.memory_map_address & (PAGE as u64 - 1) == 0
        && info.memory_descriptor_count != 0
        && stride >= 40
        && stride % 8 == 0
        && info.memory_descriptor_version == 1
        && map_end.is_some_and(|end| end <= PHYSICAL_END)
}
