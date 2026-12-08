//! Mirror of bootloader/src/boot_protocol.rs. Addresses in the payload are physical.

use core::mem::{align_of, offset_of, size_of};

const MAGIC: u64 = u64::from_le_bytes(*b"AETHERBI");
const VERSION: u32 = 1;
const VALID_FINAL_MEMORY_MAP: u64 = 1 << 0;
const VALID_PRELIMINARY_MEMORY_MAP: u64 = 1 << 3;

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
}

const _: () = {
    assert!(size_of::<AetherBootInfo>() == 104);
    assert!(align_of::<AetherBootInfo>() == 8);
    assert!(offset_of!(AetherBootInfo, validity) == 24);
    assert!(offset_of!(AetherBootInfo, memory_map_address) == 32);
    assert!(offset_of!(AetherBootInfo, framebuffer_address) == 56);
    assert!(offset_of!(AetherBootInfo, framebuffer_pixel_format) == 84);
    assert!(offset_of!(AetherBootInfo, reserved_mask) == 100);
};

/// # Safety
/// If non-null and aligned, the pointer must address a readable, initialized
/// 104-byte allocation that the loader leaves immutable during validation.
pub(crate) unsafe fn validate(ptr: *const AetherBootInfo) -> bool {
    if ptr.is_null() || !ptr.is_aligned() {
        return false;
    }
    // SAFETY: Alignment was checked and the remaining requirements are
    // guaranteed by the loader. All fields are fixed-width integers.
    let info = unsafe { &*ptr };
    info.magic == MAGIC
        && info.protocol_version == VERSION
        && info.structure_size == size_of::<AetherBootInfo>() as u32
        && info.validity & VALID_FINAL_MEMORY_MAP != 0
        && info.validity & VALID_PRELIMINARY_MEMORY_MAP == 0
}
