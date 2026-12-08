//! Validation of the fixed-address, static ELF64 contract in kernel/README.md.

pub(crate) const PAGE: u64 = 4096;
pub(crate) const MAX_SEGMENTS: usize = 16;
const KERNEL_BASE: u64 = 0x0020_0000;
const LOWER_CANONICAL_END: u64 = 1 << 47;
const MAX_IMAGE_BYTES: u64 = 128 * 1024 * 1024;
const HEADER_SIZE: usize = 64;
const PROGRAM_SIZE: usize = 56;
const SECTION_SIZE: usize = 64;
const PF_X: u32 = 1;
const PF_W: u32 = 2;
const PF_R: u32 = 4;

type Result<T> = core::result::Result<T, &'static str>;

pub(crate) struct Header {
    entry: u64,
    program_offset: u64,
    program_count: u16,
    section_offset: u64,
    section_size: u16,
    section_count: u16,
    section_names: u16,
}

pub(crate) struct Segment<'a> {
    pub bytes: &'a [u8],
    pub virtual_page: u64,
    pub page_end: u64,
    pub page_offset: usize,
    pub flags: u32,
}

pub(crate) struct Image<'a> {
    pub entry: u64,
    pub segments: [Option<Segment<'a>>; MAX_SEGMENTS],
}

fn bytes_at(file: &[u8], offset: u64, len: u64) -> Result<&[u8]> {
    let end = offset.checked_add(len).ok_or("file range overflow")?;
    let start = usize::try_from(offset).map_err(|_| "file offset too large")?;
    let end = usize::try_from(end).map_err(|_| "file range too large")?;
    file.get(start..end).ok_or("file range outside ELF")
}

fn field<const N: usize>(record: &[u8], offset: usize) -> Result<[u8; N]> {
    let end = offset.checked_add(N).ok_or("field range overflow")?;
    record
        .get(offset..end)
        .and_then(|field| field.try_into().ok())
        .ok_or("truncated ELF field")
}

impl Header {
    pub(crate) fn parse(file: &[u8]) -> Result<Self> {
        let header = file.get(..HEADER_SIZE).ok_or("truncated ELF header")?;
        if !header.starts_with(b"\x7fELF")
            || header[4..7] != [2, 1, 1]
            || u16::from_le_bytes(field(header, 16)?) != 2
            || u16::from_le_bytes(field(header, 18)?) != 62
            || u32::from_le_bytes(field(header, 20)?) != 1
            || u32::from_le_bytes(field(header, 48)?) != 0
        {
            return Err("expected little-endian x86_64 ELF64 ET_EXEC v1");
        }
        let program_offset = u64::from_le_bytes(field(header, 32)?);
        let program_count = u16::from_le_bytes(field(header, 56)?);
        if u16::from_le_bytes(field(header, 52)?) as usize != HEADER_SIZE
            || u16::from_le_bytes(field(header, 54)?) as usize != PROGRAM_SIZE
            || program_offset < HEADER_SIZE as u64
            || !(1..=128).contains(&program_count)
        {
            return Err("invalid ELF or program header layout");
        }
        bytes_at(file, program_offset, u64::from(program_count) * PROGRAM_SIZE as u64)?;
        Ok(Self {
            entry: u64::from_le_bytes(field(header, 24)?),
            program_offset,
            program_count,
            section_offset: u64::from_le_bytes(field(header, 40)?),
            section_size: u16::from_le_bytes(field(header, 58)?),
            section_count: u16::from_le_bytes(field(header, 60)?),
            section_names: u16::from_le_bytes(field(header, 62)?),
        })
    }

    fn validate_sections(&self, file: &[u8]) -> Result<()> {
        if self.section_offset == 0 {
            if self.section_count != 0
                || self.section_names != 0
                || !matches!(self.section_size, 0 | 64)
            {
                return Err("invalid absent section table");
            }
            return Ok(());
        }
        if self.section_offset < HEADER_SIZE as u64
            || self.section_size as usize != SECTION_SIZE
            || self.section_count == 0
            || self.section_names >= self.section_count
        {
            return Err("invalid or extended section table");
        }
        let sections = bytes_at(
            file,
            self.section_offset,
            u64::from(self.section_count) * SECTION_SIZE as u64,
        )?;
        for section in sections.chunks_exact(SECTION_SIZE) {
            let kind = u32::from_le_bytes(field(section, 4)?);
            let size = u64::from_le_bytes(field(section, 32)?);
            if size != 0 && matches!(kind, 4 | 6 | 9 | 11 | 19) {
                return Err("dynamic or relocation section is unsupported");
            }
            if !matches!(kind, 0 | 8) {
                bytes_at(file, u64::from_le_bytes(field(section, 24)?), size)?;
            }
        }
        Ok(())
    }

    pub(crate) fn validate<'a>(&self, file: &'a [u8]) -> Result<Image<'a>> {
        self.validate_sections(file)?;
        let programs = bytes_at(
            file,
            self.program_offset,
            u64::from(self.program_count) * PROGRAM_SIZE as u64,
        )?;
        let mut segments = [const { None }; MAX_SEGMENTS];
        let mut count = 0;
        let mut previous_end = KERNEL_BASE;
        let mut total_bytes = 0u64;
        let mut entry_in_code = false;

        for program in programs.chunks_exact(PROGRAM_SIZE) {
            let kind = u32::from_le_bytes(field(program, 0)?);
            let flags = u32::from_le_bytes(field(program, 4)?);
            match kind {
                0 | 4 | 6 => continue, // PT_NULL, PT_NOTE, PT_PHDR
                0x6474_e551 if flags & PF_X == 0 => continue, // PT_GNU_STACK
                1 => {}
                _ => return Err("unsupported program header (dynamic, TLS or other)"),
            }

            let offset = u64::from_le_bytes(field(program, 8)?);
            let virtual_address = u64::from_le_bytes(field(program, 16)?);
            // p_paddr is a hint only. AllocatePages selects the backing pages.
            let file_size = u64::from_le_bytes(field(program, 32)?);
            let memory_size = u64::from_le_bytes(field(program, 40)?);
            let alignment = u64::from_le_bytes(field(program, 48)?);
            if file_size > memory_size
                || flags & !7 != 0
                || flags & PF_R == 0
                || flags & (PF_X | PF_W) == (PF_X | PF_W)
            {
                return Err("invalid PT_LOAD size or permissions");
            }
            if memory_size == 0 {
                continue;
            }
            if alignment > PAGE
                || (alignment > 1
                    && (!alignment.is_power_of_two() || offset % alignment != virtual_address % alignment))
                || offset % PAGE != virtual_address % PAGE
            {
                return Err("unsupported PT_LOAD alignment");
            }
            let data = if file_size == 0 {
                &[]
            } else {
                bytes_at(file, offset, file_size)?
            };
            let end = virtual_address
                .checked_add(memory_size)
                .ok_or("PT_LOAD range overflow")?;
            if virtual_address < KERNEL_BASE || end > LOWER_CANONICAL_END {
                return Err("PT_LOAD outside the supported virtual address range");
            }
            let virtual_page = virtual_address & !(PAGE - 1);
            let page_end =
                end.checked_add(PAGE - 1).ok_or("PT_LOAD page range overflow")? & !(PAGE - 1);
            if (count == 0 && virtual_page != KERNEL_BASE) || virtual_page < previous_end {
                return Err("invalid kernel base or overlapping/unordered PT_LOAD pages");
            }
            previous_end = page_end;
            total_bytes = total_bytes
                .checked_add(page_end - virtual_page)
                .ok_or("image size overflow")?;
            if total_bytes > MAX_IMAGE_BYTES {
                return Err("kernel memory exceeds the loader limit");
            }
            // file_size <= memory_size and the full virtual range was checked.
            entry_in_code |= flags & PF_X != 0
                && (virtual_address..virtual_address + file_size).contains(&self.entry);
            let slot = segments.get_mut(count).ok_or("too many PT_LOAD segments")?;
            *slot = Some(Segment {
                bytes: data,
                virtual_page,
                page_end,
                page_offset: (virtual_address - virtual_page) as usize,
                flags,
            });
            count += 1;
        }
        if !entry_in_code {
            return Err("entry is outside file-backed executable PT_LOAD data");
        }
        Ok(Image { entry: self.entry, segments })
    }
}
