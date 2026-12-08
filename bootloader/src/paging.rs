//! Four-level supervisor-only mappings. Page tables never borrow firmware tables.

use crate::{elf::PAGE, kernel_loader::Pages};
use uefi::{Status, boot::MemoryType};

const ARENA_PAGES: usize = 384;
const MAX_REGIONS: usize = 32;
const LOWER_CANONICAL_END: u64 = 1 << 47;
const PRESENT: u64 = 1;
const RW: u64 = 1 << 1;
const NX: u64 = 1 << 63;
const ADDRESS_MASK: u64 = 0x000f_ffff_ffff_f000;

#[derive(Clone, Copy)]
struct Region {
    virt: u64,
    phys: u64,
    bytes: u64,
}

pub(crate) struct Tables {
    arena: Pages,
    used: usize,
    physical_limit: u64,
    regions: [Option<Region>; MAX_REGIONS],
}

impl Tables {
    pub(crate) fn new(physical_limit: u64) -> uefi::Result<Self> {
        let arena = Pages::allocate(ARENA_PAGES, MemoryType::LOADER_DATA)?;
        Ok(Self {
            arena,
            used: 1, // The zeroed first page is the PML4.
            physical_limit,
            regions: [None; MAX_REGIONS],
        })
    }

    pub(crate) fn root(&self) -> u64 {
        self.arena.address()
    }

    pub(crate) fn map_arena(&mut self) -> uefi::Result {
        self.map(self.root(), self.root(), self.arena.bytes as u64, true, false, 0)
    }

    pub(crate) fn map(
        &mut self,
        virt: u64,
        phys: u64,
        bytes: u64,
        writable: bool,
        executable: bool,
        cache_bits: u64,
    ) -> uefi::Result {
        let vend = virt.checked_add(bytes).ok_or(Status::BAD_BUFFER_SIZE)?;
        let pend = phys.checked_add(bytes).ok_or(Status::BAD_BUFFER_SIZE)?;
        if bytes == 0
            || (virt | phys | bytes) & (PAGE - 1) != 0
            || virt == 0
            || vend > LOWER_CANONICAL_END
            || pend > self.physical_limit
            || writable && executable
            || cache_bits & !0x98 != 0
        {
            return Err(Status::UNSUPPORTED.into());
        }
        for region in self.regions.iter().flatten() {
            if (virt < region.virt + region.bytes && region.virt < vend)
                || (phys < region.phys + region.bytes && region.phys < pend)
            {
                return Err(Status::ACCESS_DENIED.into());
            }
        }
        let slot = self.regions.iter_mut().find(|region| region.is_none())
            .ok_or(Status::OUT_OF_RESOURCES)?;
        *slot = Some(Region { virt, phys, bytes });
        let flags = PRESENT | (if writable { RW } else { 0 })
            | (if executable { 0 } else { NX }) | cache_bits;
        for offset in (0..bytes).step_by(PAGE as usize) {
            self.map_page(virt + offset, phys + offset, flags)?;
        }
        Ok(())
    }

    pub(crate) fn require_guard(&self, addr: u64) -> uefi::Result {
        if addr & (PAGE - 1) != 0 || addr.checked_add(PAGE).is_none_or(|end| end > LOWER_CANONICAL_END) {
            return Err(Status::UNSUPPORTED.into());
        }
        if self.regions.iter().flatten().any(|region| {
            addr < region.virt + region.bytes && region.virt < addr + PAGE
        }) {
            return Err(Status::ACCESS_DENIED.into());
        }
        Ok(())
    }

    fn map_page(&mut self, virt: u64, phys: u64, flags: u64) -> uefi::Result {
        let base = self.root();
        let mut table = 0;
        for shift in [39, 30, 21] {
            let offset = table * PAGE as usize + ((virt >> shift) as usize & 511) * 8;
            let bytes = self.arena.bytes_mut();
            let entry = u64::from_le_bytes(
                bytes[offset..offset + 8].try_into().map_err(|_| Status::COMPROMISED_DATA)?,
            );
            if entry == 0 {
                if self.used == ARENA_PAGES {
                    return Err(Status::OUT_OF_RESOURCES.into());
                }
                table = self.used;
                self.used += 1;
                let address = base + table as u64 * PAGE;
                bytes[offset..offset + 8].copy_from_slice(&(address | PRESENT | RW).to_le_bytes());
            } else {
                // Every nonzero intermediate is installed by this builder.
                table = ((entry & ADDRESS_MASK) - base) as usize / PAGE as usize;
            }
        }
        let offset = table * PAGE as usize + ((virt >> 12) as usize & 511) * 8;
        let slot = &mut self.arena.bytes_mut()[offset..offset + 8];
        if slot.iter().any(|&byte| byte != 0) {
            return Err(Status::ACCESS_DENIED.into());
        }
        slot.copy_from_slice(&(phys | flags).to_le_bytes());
        Ok(())
    }
}
