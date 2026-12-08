use uefi::Status;
use uefi::boot::{MemoryAttribute, MemoryType};

use crate::handoff::MemoryMap;

const PAGE_BYTES: u64 = 4096;

/// Numeric summary of one firmware snapshot, with no references into its buffer.
pub(crate) struct BootInfo {
    pub descriptor_count: usize,
    pub conventional_bytes: u64,
    pub reserved_regions: usize,
    pub runtime_regions: usize,
    pub boot_services_regions: usize,
}

pub(crate) enum DiscoveryError {
    Firmware(Status),
    EmptyRegion,
    Overflow,
}

pub(crate) fn summarize(map: &MemoryMap) -> Result<BootInfo, DiscoveryError> {
    let descriptors = map.descriptors();
    let mut info = BootInfo {
        descriptor_count: descriptors.len(),
        conventional_bytes: 0,
        reserved_regions: 0,
        runtime_regions: 0,
        boot_services_regions: 0,
    };

    for descriptor in descriptors {
        let bytes = descriptor
            .page_count
            .checked_mul(PAGE_BYTES)
            .ok_or(DiscoveryError::Overflow)?;
        let last_byte_offset = bytes.checked_sub(1).ok_or(DiscoveryError::EmptyRegion)?;
        descriptor
            .phys_start
            .checked_add(last_byte_offset)
            .ok_or(DiscoveryError::Overflow)?;

        // Each counter increments at most once per descriptor.
        match descriptor.ty {
            MemoryType::CONVENTIONAL => {
                info.conventional_bytes = info
                    .conventional_bytes
                    .checked_add(bytes)
                    .ok_or(DiscoveryError::Overflow)?;
            }
            MemoryType::RESERVED => info.reserved_regions += 1,
            MemoryType::BOOT_SERVICES_CODE | MemoryType::BOOT_SERVICES_DATA => {
                info.boot_services_regions += 1;
            }
            _ => {}
        }

        if descriptor.att.contains(MemoryAttribute::RUNTIME)
            || matches!(
                descriptor.ty,
                MemoryType::RUNTIME_SERVICES_CODE | MemoryType::RUNTIME_SERVICES_DATA
            )
        {
            info.runtime_regions += 1;
        }
    }

    Ok(info)
}
