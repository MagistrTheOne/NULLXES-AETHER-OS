use core::{fmt, mem::size_of, ptr::NonNull, slice};

use crate::boot_protocol::AetherBootInfo;
use crate::elf::{self, MAX_SEGMENTS, PAGE};
use uefi::boot::{self, AllocateType, MemoryType, OpenProtocolAttributes, OpenProtocolParams};
use uefi::proto::console::serial::Serial;
use uefi::proto::media::file::{File, FileAttribute, FileMode, FileType, RegularFile};
use uefi::{Status, cstr16};

const PAGE_BYTES: usize = PAGE as usize;
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
const STACK_PAGES: usize = 16;
pub(crate) const GUARD_PAGES: usize = 1;

pub(crate) struct Pages {
    pub(crate) base: NonNull<u8>,
    count: usize,
    pub(crate) bytes: usize,
}

impl Pages {
    pub(crate) fn allocate(count: usize, kind: MemoryType) -> uefi::Result<Self> {
        // Permanent kernel/arena/DMA and loader scratch allocations remain DMA32.
        Self::allocate_with(count,kind,AllocateType::MaxAddress(0xffff_ffff))
    }
    pub(crate) fn allocate_with(count:usize,kind:MemoryType,policy:AllocateType)->uefi::Result<Self>{
        let bytes = count.checked_mul(PAGE_BYTES).ok_or(Status::BAD_BUFFER_SIZE)?;
        if bytes == 0 || bytes > isize::MAX as usize {
            return Err(Status::BAD_BUFFER_SIZE.into());
        }
        let base = boot::allocate_pages(policy, kind, count)?;
        let allocation = Self { base, count, bytes };
        if allocation.address() % PAGE != 0
            || allocation.address().checked_add(bytes as u64).is_none()
        {
            return Err(Status::COMPROMISED_DATA.into());
        }
        // SAFETY: UEFI provides a page-aligned, writable mapping for these
        // newly owned pages. The allocation size and range were checked.
        unsafe { base.as_ptr().write_bytes(0, bytes) };
        Ok(allocation)
    }

    pub(crate) fn address(&self) -> u64 {
        self.base.as_ptr().addr() as u64
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: The full range is initialized and remains owned by self.
        unsafe { slice::from_raw_parts(self.base.as_ptr(), self.bytes) }
    }

    pub(crate) fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: The full range is initialized and exclusively borrowed.
        unsafe { slice::from_raw_parts_mut(self.base.as_ptr(), self.bytes) }
    }
}

impl Drop for Pages {
    fn drop(&mut self) {
        // SAFETY: The original allocation has one owner and Boot Services
        // stay active on paths that drop these allocations.
        let _ = unsafe { boot::free_pages(self.base, self.count) };
    }
}

pub(crate) struct LoadedSegment {
    pub(crate) pages: Pages,
    pub(crate) virtual_page: u64,
    pub(crate) flags: u32,
}

pub(crate) struct PreparedKernel {
    pub(crate) segments: [Option<LoadedSegment>; MAX_SEGMENTS],
    pub(crate) entry: u64,
    pub(crate) stack: Pages,
    pub(crate) boot_info: Pages,
}

impl PreparedKernel {
    pub(crate) fn store_boot_info(&mut self, info: AetherBootInfo) {
        // SAFETY: The dedicated writable allocation is page-aligned, large
        // enough for the fixed-size ABI, and exclusively borrowed.
        unsafe { self.boot_info.base.cast::<AetherBootInfo>().as_ptr().write_volatile(info) };
    }
}

#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Progress {
    Start,
    Found,
    Header,
    Segments,
    Loaded,
    Stack,
    Ready,
}

enum Failure {
    Firmware(Status),
    Elf(&'static str),
}

impl From<uefi::Error> for Failure {
    fn from(error: uefi::Error) -> Self {
        Self::Firmware(error.status())
    }
}

pub(crate) struct Preparation {
    progress: Progress,
    pub kernel: Option<PreparedKernel>,
    error: Option<Failure>,
}

fn read_kernel_file(progress: &mut Progress) -> uefi::Result<(Pages, usize)> {
    let mut fs = boot::get_image_file_system(boot::image_handle())?;
    let mut root = fs.open_volume()?;
    let handle = root.open(
        cstr16!("\\EFI\\NULLXES\\AETHER\\KERNEL.ELF"),
        FileMode::Read,
        FileAttribute::empty(),
    )?;
    let FileType::Regular(file) = handle.into_type()? else {
        return Err(Status::UNSUPPORTED.into());
    };
    *progress = Progress::Found;
    read_file(file)
}

fn read_file(mut file: RegularFile) -> uefi::Result<(Pages, usize)> {
    file.set_position(RegularFile::END_OF_FILE)?;
    let size = file.get_position()?;
    if !(1..=MAX_FILE_BYTES).contains(&size) {
        return Err(Status::BAD_BUFFER_SIZE.into());
    }
    file.set_position(0)?;
    let size = size as usize;
    let mut pages = Pages::allocate(size.div_ceil(PAGE_BYTES), MemoryType::LOADER_DATA)?;
    let mut remaining = &mut pages.bytes_mut()[..size];
    while !remaining.is_empty() {
        let got = file.read(remaining)?;
        if got > remaining.len() {
            return Err(Status::COMPROMISED_DATA.into());
        }
        if got == 0 {
            return Err(Status::END_OF_FILE.into());
        }
        remaining = &mut remaining[got..];
    }
    Ok((pages, size))
}

fn load(progress: &mut Progress) -> Result<PreparedKernel, Failure> {
    let (scratch, size) = read_kernel_file(progress)?;
    let bytes = &scratch.bytes()[..size];
    let header = elf::Header::parse(bytes).map_err(Failure::Elf)?;
    *progress = Progress::Header;
    let image = header.validate(bytes).map_err(Failure::Elf)?;
    *progress = Progress::Segments;

    let mut segments = [const { None }; MAX_SEGMENTS];
    for (slot, segment) in segments.iter_mut().zip(image.segments.iter().flatten()) {
        let count = ((segment.page_end - segment.virtual_page) / PAGE) as usize;
        let mut pages = Pages::allocate(count, MemoryType::LOADER_DATA)?;
        // The checked virtual range and p_filesz <= p_memsz bound this copy.
        let start = segment.page_offset;
        let end = start
            .checked_add(segment.bytes.len())
            .ok_or(Failure::Elf("copy range overflow"))?;
        pages
            .bytes_mut()
            .get_mut(start..end)
            .ok_or(Failure::Elf("copy outside PT_LOAD allocation"))?
            .copy_from_slice(segment.bytes);
        *slot = Some(LoadedSegment {
            pages,
            virtual_page: segment.virtual_page,
            flags: segment.flags,
        });
    }
    *progress = Progress::Loaded;
    let stack = Pages::allocate(STACK_PAGES + GUARD_PAGES, MemoryType::LOADER_DATA)?;
    *progress = Progress::Stack;
    let boot_info = Pages::allocate(
        size_of::<AetherBootInfo>().div_ceil(PAGE_BYTES),
        MemoryType::LOADER_DATA,
    )?;
    *progress = Progress::Ready;

    Ok(PreparedKernel {
        segments,
        entry: image.entry,
        stack,
        boot_info,
    })
}

impl Preparation {
    pub(crate) fn run() -> Self {
        let mut progress = Progress::Start;
        let (kernel, error) = match load(&mut progress) {
            Ok(kernel) => (Some(kernel), None),
            Err(error) => (None, Some(error)),
        };
        Self { progress, kernel, error }
    }

    pub(crate) fn report(&self, out: &mut impl fmt::Write) -> fmt::Result {
        writeln!(out, "\nAETHER KERNEL PREPARATION")?;
        if self.progress >= Progress::Found {
            writeln!(out, "KERNEL FILE FOUND")?;
        }
        if self.progress >= Progress::Header {
            writeln!(out, "ELF HEADER VALID")?;
        }
        if self.progress >= Progress::Segments {
            writeln!(out, "PT_LOAD SEGMENTS VALIDATED")?;
        }
        if self.progress >= Progress::Loaded {
            writeln!(out, "KERNEL IMAGE LOADED")?;
        }
        if self.progress >= Progress::Stack {
            writeln!(out, "KERNEL STACK PREPARED")?;
        }
        if let Some(kernel) = &self.kernel {
            let mut identity_backed = true;
            for segment in kernel.segments.iter().flatten() {
                let physical = segment.pages.address();
                identity_backed &= segment.virtual_page == physical;
                writeln!(
                    out,
                    "LOAD VA {:#x} PA {:#x} PAGES {} FLAGS {:#x}",
                    segment.virtual_page, physical, segment.pages.count, segment.flags
                )?;
            }
            writeln!(out, "KERNEL ENTRY VA PREPARED: {:#x}", kernel.entry)?;
            writeln!(out, "BOOTINFO PA: {:#x}", kernel.boot_info.address())?;
            writeln!(
                out,
                "STACK TOP PA: {:#x}",
                kernel.stack.address() + kernel.stack.bytes as u64
            )?;
            if identity_backed {
                writeln!(out, "LOAD ADDRESSES MATCH; HANDOFF MAPPINGS NOT VERIFIED")?;
            } else {
                writeln!(out, "KERNEL VIRTUAL MAPPINGS REQUIRED")?;
            }
        }
        match &self.error {
            Some(Failure::Firmware(status)) => writeln!(out, "KERNEL LOAD ERROR: {status:?}"),
            Some(Failure::Elf(reason)) => writeln!(out, "KERNEL ELF ERROR: {reason}"),
            None => Ok(()),
        }
    }

    pub(crate) fn report_to_serial(&self) {
        let Ok(handle) = boot::get_handle_for_protocol::<Serial>() else { return };
        // SAFETY: This application uses Serial I/O synchronously. No callback
        // here changes the installed protocol or accesses it concurrently.
        // The scoped reference is released after reporting.
        let serial = unsafe {
            boot::open_protocol::<Serial>(
                OpenProtocolParams { handle, agent: boot::image_handle(), controller: None },
                OpenProtocolAttributes::GetProtocol,
            )
        };
        if let Ok(mut serial) = serial {
            if serial.get().is_some() {
                let _ = self.report(&mut SerialWriter(&mut serial));
            }
        }
    }
}

struct SerialWriter<'a>(&'a mut Serial);

impl fmt::Write for SerialWriter<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for part in text.split_inclusive('\n') {
            if let Some(content) = part.strip_suffix('\n') {
                if !content.is_empty() {
                    self.0.write(content.as_bytes()).map_err(|_| fmt::Error)?;
                }
                self.0.write(b"\r\n").map_err(|_| fmt::Error)?;
            } else {
                self.0.write(part.as_bytes()).map_err(|_| fmt::Error)?;
            }
        }
        Ok(())
    }
}
