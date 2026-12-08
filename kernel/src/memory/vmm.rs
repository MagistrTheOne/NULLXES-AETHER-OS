//! STAGE 03.4: bounded x86_64 four-level virtual memory manager.
//! The STAGE 03.2 loader identity-maps its 384-page page-table arena.
//! This BSP-only mapper reuses that arena and never reclaims its pages.
use core::{arch::asm, ptr};
use crate::{cpu::instructions::read_cr3, memory};

const PAGE: u64 = 4096;
const ARENA: usize = 384;
const P: u64 = 1;
const RW: u64 = 2;
const HUGE: u64 = 1 << 7;
const NX: u64 = 1 << 63;
const ADDR: u64 = 0x000f_ffff_ffff_f000;
pub(crate) const HEAP_START: u64 = 0x4000_0000;
pub(crate) const HEAP_PAGES: usize = 256;

pub(crate) struct Mapper { root: u64, used: [bool; ARENA] }

fn slot(va: u64, shift: u32) -> usize { ((va >> shift) & 511) as usize }

impl Mapper {
    fn inside(&self, pa: u64) -> bool {
        pa >= self.root && pa < self.root + ARENA as u64 * PAGE && pa & (PAGE - 1) == 0
    }
    // SAFETY: caller guarantees the table belongs to the identity-mapped arena.
    unsafe fn read(table: u64, i: usize) -> u64 {
        unsafe { ptr::read_volatile((table as *const u64).add(i)) }
    }
    // SAFETY: caller guarantees exclusive ownership of a mapped table.
    unsafe fn write(table: u64, i: usize, value: u64) {
        unsafe { ptr::write_volatile((table as *mut u64).add(i), value) }
    }
    // SAFETY: called on BSP, with loader-owned identity-mapped page tables.
    pub(crate) unsafe fn initialize() -> Result<Self, &'static str> {
        let root = unsafe { read_cr3() } & ADDR;
        if root == 0 || root.checked_add(ARENA as u64 * PAGE).is_none() {
            return Err("invalid CR3 arena");
        }
        let mut mapper = Self { root, used: [false; ARENA] };
        unsafe { mapper.mark(root, 4)? };
        Ok(mapper)
    }
    unsafe fn mark(&mut self, table: u64, level: u8) -> Result<(), &'static str> {
        if !self.inside(table) { return Err("foreign page table"); }
        let n = ((table - self.root) / PAGE) as usize;
        if self.used[n] { return Ok(()); }
        self.used[n] = true;
        if level == 1 { return Ok(()); }
        for i in 0..512 {
            let value = unsafe { Self::read(table, i) };
            if value & P == 0 { continue; }
            if value & HUGE != 0 { return Err("huge page unsupported"); }
            unsafe { self.mark(value & ADDR, level - 1)? };
        }
        Ok(())
    }
    fn new_table(&mut self) -> Result<u64, &'static str> {
        let n = (1..ARENA).find(|&n| !self.used[n]).ok_or("table arena exhausted")?;
        self.used[n] = true;
        let pa = self.root + n as u64 * PAGE;
        // SAFETY: the loader identity-maps the entire arena, including unused pages.
        unsafe { ptr::write_bytes(pa as *mut u8, 0, PAGE as usize) };
        Ok(pa)
    }
    pub(crate) fn map_page(&mut self, va: u64, pa: u64) -> Result<(), &'static str> {
        if va < PAGE || va >= (1u64 << 47) || va & (PAGE - 1) != 0
            || pa == 0 || pa >= (1u64 << 52) || pa & (PAGE - 1) != 0 {
            return Err("invalid mapping");
        }
        let mut table = self.root;
        for shift in [39, 30, 21] {
            let i = slot(va, shift);
            let mut value = unsafe { Self::read(table, i) };
            if value & P == 0 {
                let child = self.new_table()?;
                value = child | P | RW;
                unsafe { Self::write(table, i, value) };
            } else if value & HUGE != 0 { return Err("huge page conflict"); }
            table = value & ADDR;
            if !self.inside(table) { return Err("foreign page table"); }
        }
        let i = slot(va, 12);
        if unsafe { Self::read(table, i) } & P != 0 { return Err("already mapped"); }
        unsafe {
            Self::write(table, i, pa | P | RW | NX);
            asm!("invlpg [{}]", in(reg) va, options(nostack, preserves_flags));
        }
        Ok(())
    }
    // Only unmap addresses owned by the VMM heap, not loader mappings.
    #[allow(dead_code)]
    pub(crate) fn unmap_heap_page(&mut self, va: u64) -> Result<u64, &'static str> {
        if va < HEAP_START || va >= HEAP_START + HEAP_PAGES as u64 * PAGE
            || va & (PAGE - 1) != 0 { return Err("not a heap page"); }
        let mut table = self.root;
        for shift in [39, 30, 21] {
            let value = unsafe { Self::read(table, slot(va, shift)) };
            if value & P == 0 || value & HUGE != 0 { return Err("not mapped"); }
            table = value & ADDR;
            if !self.inside(table) { return Err("foreign page table"); }
        }
        let i = slot(va, 12);
        let value = unsafe { Self::read(table, i) };
        if value & P == 0 { return Err("not mapped"); }
        unsafe {
            Self::write(table, i, 0);
            asm!("invlpg [{}]", in(reg) va, options(nostack, preserves_flags));
        }
        Ok(value & ADDR)
    }

    // Dedicated user region in an otherwise unused PML4 slot. Never promote
    // existing supervisor paths. All user leaves are W^X.
    pub(crate) fn map_user_page(&mut self, va: u64) -> Result<(), &'static str> {
        if va < crate::user::USER_BASE || va >= crate::user::USER_BASE + 0x20_0000
            || va & (PAGE - 1) != 0 { return Err("invalid user VA"); }
        let mut table = self.root;
        for shift in [39, 30, 21] {
            let i = slot(va, shift);
            let mut value = unsafe { Self::read(table, i) };
            if value & P == 0 {
                value = self.new_table()? | P | RW | 4;
                unsafe { Self::write(table, i, value) };
            } else if value & (HUGE | 4) != 4 { return Err("supervisor path conflict"); }
            table = value & ADDR;
            if !self.inside(table) { return Err("foreign user table"); }
        }
        let i = slot(va, 12);
        if unsafe { Self::read(table, i) } & P != 0 { return Err("user VA occupied"); }
        let pa = memory::allocate_frame().ok_or("user frame exhausted")?;
        unsafe {
            Self::write(table, i, pa | P | RW | 4 | NX);
            asm!("invlpg [{}]", in(reg) va, options(nostack, preserves_flags));
            ptr::write_bytes(va as *mut u8, 0, PAGE as usize);
        }
        Ok(())
    }
    pub(crate) fn seal_user_code(&mut self, va: u64) -> Result<(), &'static str> {
        if va != crate::user::USER_BASE { return Err("not user code"); }
        let mut table = self.root;
        for shift in [39, 30, 21] {
            let value = unsafe { Self::read(table, slot(va, shift)) };
            if value & (P | 4 | HUGE) != P | 4 { return Err("invalid user path"); }
            table = value & ADDR;
            if !self.inside(table) { return Err("foreign user table"); }
        }
        let i = slot(va, 12);
        let value = unsafe { Self::read(table, i) };
        if value & (P | RW | 4 | NX) != P | RW | 4 | NX { return Err("invalid code staging"); }
        unsafe {
            Self::write(table, i, (value & ADDR) | P | 4);
            asm!("invlpg [{}]", in(reg) va, options(nostack, preserves_flags));
        }
        Ok(())
    }

    pub(crate) fn map_heap(&mut self) -> Result<(), &'static str> {
        for i in 0..HEAP_PAGES {
            let pa = memory::allocate_frame().ok_or("out of physical frames")?;
            if let Err(reason) = self.map_page(HEAP_START + i as u64 * PAGE, pa) {
                let _ = memory::free_frame(pa);
                return Err(reason);
            }
        }
        Ok(())
    }
}


/// Validate every page of a bounded user range against the active page tables.
/// Only the reserved user region is accepted. All levels must be present and
/// user-accessible, and writable for copyout. No huge pages. BSP/IF=0 only,
/// with no concurrent page-table mutations or SMAP in this bootstrap.
pub(crate) fn user_access(address: u64, length: u64, writable: bool) -> bool {
    if length == 0 { return true; }
    let Some(end) = address.checked_add(length - 1) else { return false; };
    let base = crate::user::USER_BASE;
    if address < base || end >= base + 0x20_0000 { return false; }
    let root = unsafe { read_cr3() } & ADDR;
    let need = P | 4 | if writable { RW } else { 0 };
    let mut va = address & !(PAGE - 1);
    loop {
        let mut table = root;
        for shift in [39, 30, 21, 12] {
            if table < root || table >= root + ARENA as u64 * PAGE { return false; }
            let entry = unsafe { Mapper::read(table, slot(va, shift)) };
            if entry & need != need || (shift != 12 && entry & HUGE != 0) { return false; }
            table = entry & ADDR;
        }
        if va >= end & !(PAGE - 1) { return true; }
        va += PAGE;
    }
}
