//! Little-endian x86_64 ABI for the future loader-to-kernel handoff.

use core::mem::size_of;

pub(crate) const MAGIC: u64 = u64::from_le_bytes(*b"AETHERBI");
pub(crate) const VERSION: u32 = 2;

pub(crate) const CAP_GOP: u64 = 1 << 0;
pub(crate) const CAP_LINEAR_FRAMEBUFFER: u64 = 1 << 1;

pub(crate) const VALID_FINAL_MEMORY_MAP: u64 = 1 << 0;
pub(crate) const VALID_DISPLAY_MODE: u64 = 1 << 1;
pub(crate) const VALID_FRAMEBUFFER: u64 = 1 << 2;
pub(crate) const VALID_PRELIMINARY_MEMORY_MAP: u64 = 1 << 3;
pub(crate) const VALID_ACPI_TOPOLOGY: u64 = 1 << 4;
pub(crate) const VALID_AP_BOOTSTRAP: u64 = 1 << 5;

pub(crate) const PIXEL_RGB: u32 = 0;
pub(crate) const PIXEL_BGR: u32 = 1;
pub(crate) const PIXEL_BITMASK: u32 = 2;
pub(crate) const PIXEL_BLT_ONLY: u32 = 3;
pub(crate) const PIXEL_UNKNOWN: u32 = u32::MAX;

/// Numeric fields only. Addresses are physical and gated by validity flags.
#[derive(Clone, Copy)]
#[repr(C)]
pub(crate) struct AetherBootInfo {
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

impl AetherBootInfo {
    pub(crate) const fn new() -> Self {
        Self {
            magic: MAGIC,
            protocol_version: VERSION,
            structure_size: size_of::<Self>() as u32,
            capabilities: 0,
            validity: 0,
            memory_map_address: 0,
            memory_descriptor_count: 0,
            memory_descriptor_stride: 0,
            memory_descriptor_version: 0,
            framebuffer_address: 0,
            framebuffer_size: 0,
            framebuffer_width: 0,
            framebuffer_height: 0,
            framebuffer_stride: 0,
            framebuffer_pixel_format: PIXEL_UNKNOWN,
            red_mask: 0,
            green_mask: 0,
            blue_mask: 0,
            reserved_mask: 0,
            acpi_rsdp:0, acpi_madt:0, acpi_lapic:0, acpi_flags:0,
            acpi_cpu_count:0, acpi_ioapic_count:0, acpi_iso_count:0,
            acpi_cpus:[[0;3];64],acpi_ioapics:[[0;3];8],acpi_isos:[[0;3];16],ap_bootstrap_base:0,
        }
    }
}
