use uefi::Status;
use uefi::boot::{self, MemoryAttribute, MemoryType};
use uefi::mem::memory_map::MemoryMap;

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

pub(crate) fn discover() -> Result<BootInfo, DiscoveryError> {
    let map = boot::memory_map(MemoryType::LOADER_DATA)
        .map_err(|error| DiscoveryError::Firmware(error.status()))?;
    let mut info = BootInfo {
        descriptor_count: map.len(),
        conventional_bytes: 0,
        reserved_regions: 0,
        runtime_regions: 0,
        boot_services_regions: 0,
    };

    for descriptor in map.entries() {
        let bytes = descriptor
            .page_count
            .checked_mul(PAGE_BYTES)
            .ok_or(DiscoveryError::Overflow)?;
        let last_byte_offset = bytes.checked_sub(1).ok_or(DiscoveryError::EmptyRegion)?;
        descriptor
            .phys_start
            .checked_add(last_byte_offset)
            .ok_or(DiscoveryError::Overflow)?;

        // Each counter increments at most once per descriptor and is bounded by map.len().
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

    // The owned map frees its pool buffer as this function returns.
    Ok(info)
}
