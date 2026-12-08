use core::mem::{align_of, size_of};
use core::ptr::NonNull;

use crate::boot_protocol::{AetherBootInfo, VALID_PRELIMINARY_MEMORY_MAP};
use uefi::boot::{self, MemoryDescriptor, MemoryType};
use uefi::{Status, StatusExt, table};

struct PoolBuffer(NonNull<u8>);

impl Drop for PoolBuffer {
    fn drop(&mut self) {
        // SAFETY: The buffer came from AllocatePool and has one owner.
        // Stage 02.8 drops it while Boot Services are still active.
        let _ = unsafe { boot::free_pool(self.0) };
    }
}

/// Owns a preliminary snapshot until the application returns to the firmware.
/// A future handoff must refresh the map and use the new key without intervening
/// firmware operations that can change the map.
pub(crate) struct MemoryMap {
    buffer: PoolBuffer,
    count: usize,
    stride: u32,
    version: u32,
    _snapshot_key: usize,
}

impl MemoryMap {
    pub(crate) fn capture() -> uefi::Result<Self> {
        let system_table = table::system_table_raw().ok_or(Status::NOT_READY)?;
        // SAFETY: The EFI entry point initialized this pointer, and this
        // application remains entirely within Boot Services.
        let services = unsafe { system_table.as_ref().boot_services.as_ref() }
            .ok_or(Status::NOT_READY)?;
        let mut capacity = 4096usize;

        for _ in 0..8 {
            if capacity > isize::MAX as usize {
                return Err(Status::BAD_BUFFER_SIZE.into());
            }
            let buffer = PoolBuffer(boot::allocate_pool(MemoryType::LOADER_DATA, capacity)?);
            let ptr = buffer.0.as_ptr();
            if !ptr.cast::<MemoryDescriptor>().is_aligned() {
                return Err(Status::COMPROMISED_DATA.into());
            }
            let (mut size, mut key, mut stride, mut version) = (capacity, 0, 0, 0);
            // SAFETY: The aligned pool allocation is writable for capacity
            // bytes, and each output parameter points to a live local. Zero
            // the buffer before the call so descriptor padding is initialized
            // even when firmware only writes the defined fields.
            let status = unsafe {
                ptr.write_bytes(0, capacity);
                (services.get_memory_map)(&mut size, ptr.cast(), &mut key, &mut stride, &mut version)
            };
            if status == Status::BUFFER_TOO_SMALL {
                if size <= capacity {
                    return Err(Status::COMPROMISED_DATA.into());
                }
                let slack = stride
                    .max(size_of::<MemoryDescriptor>())
                    .checked_mul(8)
                    .ok_or(Status::BAD_BUFFER_SIZE)?;
                capacity = size.checked_add(slack).ok_or(Status::BAD_BUFFER_SIZE)?;
                continue;
            }
            status.to_result()?;
            if size == 0
                || size > capacity
                || stride < size_of::<MemoryDescriptor>()
                || stride % align_of::<MemoryDescriptor>() != 0
                || size % stride != 0
                || version != MemoryDescriptor::VERSION
            {
                return Err(Status::COMPROMISED_DATA.into());
            }
            return Ok(Self {
                buffer,
                count: size / stride,
                stride: u32::try_from(stride).map_err(|_| Status::BAD_BUFFER_SIZE)?,
                version,
                _snapshot_key: key,
            });
        }

        Err(Status::BUFFER_TOO_SMALL.into())
    }

    pub(crate) fn publish_preliminary(&self, info: &mut AetherBootInfo) {
        info.memory_map_address = self.buffer.0.as_ptr().addr() as u64;
        info.memory_descriptor_count = self.count as u64;
        info.memory_descriptor_stride = self.stride;
        info.memory_descriptor_version = self.version;
        info.validity |= VALID_PRELIMINARY_MEMORY_MAP;
    }

    pub(crate) fn descriptors(&self) -> impl ExactSizeIterator<Item = MemoryDescriptor> + '_ {
        (0..self.count).map(|index| {
            let offset = index * self.stride as usize;
            // SAFETY: Capture checked descriptor version, divisibility, stride
            // and alignment. Every offset is in the initialized, owned range.
            // The descriptor fields are integers (or integer wrappers).
            unsafe { self.buffer.0.as_ptr().add(offset).cast::<MemoryDescriptor>().read() }
        })
    }
}
