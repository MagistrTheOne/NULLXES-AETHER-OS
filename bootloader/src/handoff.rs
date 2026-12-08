use core::fmt::{self, Write};
use core::mem::{align_of, size_of};
use core::ptr::NonNull;

use crate::boot_protocol::{
    AetherBootInfo, VALID_FINAL_MEMORY_MAP, VALID_FRAMEBUFFER, VALID_PRELIMINARY_MEMORY_MAP, VALID_ACPI_TOPOLOGY, VALID_AP_BOOTSTRAP,
};
use crate::elf::PAGE;
use crate::kernel_loader::{GUARD_PAGES, Pages, PreparedKernel};
use crate::paging::Tables;
use crate::transition::{Cpu, Transition};
use uefi::boot::{self, MemoryDescriptor, MemoryType};
use uefi::proto::loaded_image::LoadedImage;
use uefi::{Status, StatusExt, table};

const FINAL_MAP_PAGES: usize = 64;
const EXIT_ATTEMPTS: usize = 3;
const MAX_FRAMEBUFFER_BYTES: u64 = 256 * 1024 * 1024;

fn debug(message: &[u8]) {
    for &byte in message {
        // SAFETY: This runs at CPL 0 and uses QEMU's debugcon I/O port.
        unsafe { core::arch::asm!("out 0xe9, al", in("al") byte, options(nomem, nostack, preserves_flags)) };
    }
}

struct DebugPort;

impl fmt::Write for DebugPort {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        debug(value.as_bytes());
        Ok(())
    }
}

pub(crate) fn report_pre_exit_failure(status: Status) {
    let _ = writeln!(DebugPort, "AETHER HANDOFF PREPARATION FAILED: {status:?}");
}

fn halt(message: &[u8]) -> ! {
    // SAFETY: Handing back control after an attempted exit is unsafe. We
    // remain at CPL 0 and use neither firmware calls nor allocation drops.
    unsafe { core::arch::asm!("cli", options(nostack)) };
    debug(message);
    loop {
        // SAFETY: CPL is still 0. If an NMI resumes execution, halt again.
        unsafe { core::arch::asm!("hlt", options(nostack, preserves_flags)) };
    }
}

struct Ready {
    tables: Tables,
    transition: Transition,
    map: Pages,
    physical_limit: u64,
    ap_bootstrap: Option<Pages>,
}

fn code_pages() -> uefi::Result<(u64, u64)> {
    let (code, bytes) = Transition::code_range()?;
    let image = boot::open_protocol_exclusive::<LoadedImage>(boot::image_handle())?;
    let (base, size) = image.get().ok_or(Status::NOT_FOUND)?.info();
    let base = base.addr() as u64;
    let end = base.checked_add(size).ok_or(Status::BAD_BUFFER_SIZE)?;
    let rounded_end = end.checked_add(PAGE - 1).ok_or(Status::BAD_BUFFER_SIZE)? & !(PAGE - 1);
    if base == 0 || base & (PAGE - 1) != 0 || code < base
        || code.checked_add(bytes).is_none_or(|code_end| code_end > rounded_end)
    {
        return Err(Status::COMPROMISED_DATA.into());
    }
    Ok((code, bytes))
}

fn prepare(kernel: &PreparedKernel, info: &mut AetherBootInfo) -> uefi::Result<Ready> {
    let cpu = Cpu::inspect()?;
    let (code, code_bytes) = code_pages()?;
    let map = Pages::allocate(FINAL_MAP_PAGES, MemoryType::LOADER_DATA)?;
    let mut tables = Tables::new(cpu.physical_limit)?;
    tables.map_arena()?;
    let mut executable_entry = false;
    for segment in kernel.segments.iter().flatten() {
        let executable = segment.flags & 1 != 0;
        let writable = segment.flags & 2 != 0;
        let bytes = segment.pages.bytes as u64;
        let end = segment.virtual_page.checked_add(bytes).ok_or(Status::BAD_BUFFER_SIZE)?;
        executable_entry |= executable && (segment.virtual_page..end).contains(&kernel.entry);
        tables.map(segment.virtual_page, segment.pages.address(), bytes, writable, executable, 0)?;
    }
    if !executable_entry {
        return Err(Status::LOAD_ERROR.into());
    }

    let stack = kernel.stack.address();
    let top = stack.checked_add(kernel.stack.bytes as u64).ok_or(Status::BAD_BUFFER_SIZE)?;
    let guard = GUARD_PAGES as u64 * PAGE;
    let bottom = stack.checked_add(guard).ok_or(Status::BAD_BUFFER_SIZE)?;
    if GUARD_PAGES != 1 || top <= bottom || top & 15 != 0 {
        return Err(Status::COMPROMISED_DATA.into());
    }
    let boot_info = kernel.boot_info.address();
    let transition = Transition::new(&cpu, tables.root(), top, boot_info, kernel.entry)?;
    let cpu_data = transition.storage.address();
    let map_addr = map.address();
    tables.map(code, code, code_bytes, false, true, 0)?;
    tables.map(cpu_data, cpu_data, transition.storage.bytes as u64, true, false, 0)?;
    tables.map(bottom, bottom, top - bottom, true, false, 0)?;
    tables.map(boot_info, boot_info, kernel.boot_info.bytes as u64, false, false, 0)?;
    tables.map(map_addr, map_addr, map.bytes as u64, false, false, 0)?;
    if info.validity & VALID_FRAMEBUFFER != 0 {
        let start = info.framebuffer_address;
        let size = info.framebuffer_size;
        if start == 0 || size == 0 || size > MAX_FRAMEBUFFER_BYTES {
            return Err(Status::UNSUPPORTED.into());
        }
        let end = start.checked_add(size)
            .and_then(|end| end.checked_add(PAGE - 1))
            .ok_or(Status::BAD_BUFFER_SIZE)? & !(PAGE - 1);
        let base = start & !(PAGE - 1);
        tables.map(base, base, end - base, true, false, cpu.uc_bits)?;
    }
    // Reserve only; no AP is started in this stage. Both pages remain NX.
    let mut ap_bootstrap=None;
    if info.validity&VALID_ACPI_TOPOLOGY!=0 && info.acpi_cpus[..info.acpi_cpu_count as usize].iter().filter(|r|r[2]&1!=0).count()>1 {
        if let Ok(p)=Pages::allocate_with(2,MemoryType::LOADER_DATA,boot::AllocateType::MaxAddress(0xfffff)){
            let base=p.address();
            if base>=PAGE && base<=0xfe000{
                tables.map(base,base,2*PAGE,true,false,0)?;
                info.ap_bootstrap_base=base;info.validity|=VALID_AP_BOOTSTRAP;
                ap_bootstrap=Some(p);
            }
        }
    }
    tables.require_guard(stack)?;
    Ok(Ready { tables, transition, map, physical_limit: cpu.physical_limit, ap_bootstrap })
}

fn validate_final_map(bytes: &[u8], stride: usize, version: u32, limit: u64) -> uefi::Result {
    if bytes.is_empty() || stride < size_of::<MemoryDescriptor>()
        || stride % align_of::<MemoryDescriptor>() != 0 || bytes.len() % stride != 0
        || u32::try_from(stride).is_err() || version != MemoryDescriptor::VERSION
    {
        return Err(Status::COMPROMISED_DATA.into());
    }
    for row in bytes.chunks_exact(stride) {
        let phys = u64::from_le_bytes(row[8..16].try_into().map_err(|_| Status::COMPROMISED_DATA)?);
        let pages = u64::from_le_bytes(row[24..32].try_into().map_err(|_| Status::COMPROMISED_DATA)?);
        if phys & (PAGE - 1) != 0 || pages == 0
            || pages.checked_mul(PAGE).and_then(|len| phys.checked_add(len)).is_none_or(|end| end > limit)
        {
            return Err(Status::COMPROMISED_DATA.into());
        }
    }
    Ok(())
}

/// Returns only when preparation fails before the first ExitBootServices call.
/// Once an exit has been attempted, firmware may have partially shut down.
pub(crate) fn start(mut kernel: PreparedKernel, mut info: AetherBootInfo) -> uefi::Result<core::convert::Infallible> {
    let Ready { tables, transition, mut map, physical_limit, ap_bootstrap } = prepare(&kernel, &mut info)?;
    let image = boot::image_handle().as_ptr();
    let system_table = table::system_table_raw().ok_or(Status::NOT_READY)?;
    // SAFETY: The entry point initialized the EFI system table. Copy the
    // function pointers now so no table references live across firmware exit.
    let (get_map, exit) = unsafe {
        let services = system_table.as_ref().boot_services.as_ref().ok_or(Status::NOT_READY)?;
        (services.get_memory_map, services.exit_boot_services)
    };
    let address = map.address();
    debug(b"AETHER HANDOFF START\n");

    for attempt in 0..EXIT_ATTEMPTS {
        let bytes = map.bytes_mut();
        let (mut size, mut key, mut stride, mut version) = (bytes.len(), 0, 0, 0);
        // SAFETY: The mapped, aligned LOADER_DATA buffer and live output
        // parameters meet GetMemoryMap's contract. Bytes were initialized.
        let status = unsafe { get_map(&mut size, bytes.as_mut_ptr().cast(), &mut key, &mut stride, &mut version) };
        let result = status.to_result().and_then(|()| {
            let used = bytes.get(..size).ok_or(Status::BAD_BUFFER_SIZE)?;
            validate_final_map(used, stride, version, physical_limit)
        });
        if let Err(error) = result {
            if attempt == 0 {
                return Err(error);
            }
            halt(b"AETHER FINAL MEMORY MAP RETRY FAILED\n");
        }

        // SAFETY: The image handle and key came from this EFI application
        // and the most recent successful map. Only CPU reads occurred since.
        let status = unsafe { exit(image, key) };
        match status {
            Status::SUCCESS => {
                // SAFETY: The EFI application is still at CPL 0. Stop
                // maskable interrupts immediately after the firmware exit.
                unsafe { core::arch::asm!("cli", options(nostack)) };
                info.memory_map_address = address;
                info.memory_descriptor_count = (size / stride) as u64;
                info.memory_descriptor_stride = stride as u32;
                info.memory_descriptor_version = version;
                info.validity = (info.validity & !VALID_PRELIMINARY_MEMORY_MAP) | VALID_FINAL_MEMORY_MAP;
                kernel.store_boot_info(info);
                // These allocations become kernel-owned. Their EFI Drop
                // implementations must never execute after successful exit.
                core::mem::forget(kernel);
                core::mem::forget(tables);
                core::mem::forget(map);
                core::mem::forget(ap_bootstrap);
                // SAFETY: All mappings and descriptors were installed in
                // owned memory before exit. The prepared trampoline never returns.
                unsafe { transition.enter() }
            }
            Status::INVALID_PARAMETER => continue,
            _ => halt(b"AETHER EXIT BOOT SERVICES FAILED\n"),
        }
    }
    halt(b"AETHER EXIT BOOT SERVICES KEY RETRIES EXHAUSTED\n")
}

struct PoolBuffer(NonNull<u8>);

impl Drop for PoolBuffer {
    fn drop(&mut self) {
        // SAFETY: The buffer came from AllocatePool and has one owner.
        // Stage 02.8 drops it while Boot Services are still active.
        let _ = unsafe { boot::free_pool(self.0) };
    }
}

/// Owns the preliminary snapshot used by the diagnostic console.
/// Final handoff uses a separate page allocation and a newly acquired key.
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
