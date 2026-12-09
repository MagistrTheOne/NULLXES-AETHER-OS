//! STAGE 03.3: conservative early physical-frame accounting.
//!
//! Only UEFI ConventionalMemory (type 7) below 16 GiB is allocatable.
//! Bootloader, kernel, page tables, stack, BootInfo, final memory map, ACPI,
//! runtime firmware, MMIO, and unknown memory types are NOT reclaimed.
//! Returned physical addresses must be mapped by a future VMM before use.
pub(crate) mod vmm;
pub(crate) mod heap;

use core::{cell::UnsafeCell, ptr};

use crate::{boot::protocol::AetherBootInfo, debug};

const PAGE_SIZE: u64 = 4096;
const MAX_PHYSICAL: u64 = 16 * 1024 * 1024 * 1024;
const FRAME_COUNT: usize = (MAX_PHYSICAL / PAGE_SIZE) as usize;
const BITMAP_WORDS: usize = FRAME_COUNT / 64;
const DMA32_FRAMES:usize=(0x1_0000_0000u64/PAGE_SIZE)as usize;
const MAX_MAP_BYTES: usize = 256 * 1024;
const MAX_DESCRIPTORS: usize = 16_384;
const UEFI_CONVENTIONAL: u32 = 7;
const VALID_FINAL_MAP: u64 = 1 << 0;
const VALID_PRELIMINARY_MAP: u64 = 1 << 3;
const VALID_FRAMEBUFFER: u64 = 1 << 2;

#[derive(Clone, Copy)]
struct Descriptor {
    kind: u32,
    start: u64,
    end: u64,
}

struct FrameState {
    eligible: [u64; BITMAP_WORDS],
    allocated: [u64; BITMAP_WORDS],
    next: usize,
    managed: u64,
    free: u64,
    high_managed:u64,
    high_free:u64,
    initialized: bool,
}

impl FrameState {
    const fn new() -> Self {
        Self {
            eligible: [0; BITMAP_WORDS],
            allocated: [0; BITMAP_WORDS],
            next: 1,
            managed: 0,
            free: 0,
            high_managed:0,
            high_free:0,
            initialized: false,
        }
    }

    fn eligible(&self, frame: usize) -> bool {
        self.eligible[frame / 64] & (1u64 << (frame % 64)) != 0
    }

    fn add(&mut self, frame: usize) {
        let mask = 1u64 << (frame % 64);
        let slot = &mut self.eligible[frame / 64];
        if *slot & mask == 0 {
            *slot |= mask;
            self.managed += 1;
            self.free += 1;
            if frame>=DMA32_FRAMES{self.high_managed+=1;self.high_free+=1;}
        }
    }

    fn exclude(&mut self, frame: usize) {
        let mask = 1u64 << (frame % 64);
        let slot = &mut self.eligible[frame / 64];
        if *slot & mask != 0 {
            *slot &= !mask;
            self.managed -= 1;
            self.free -= 1;
            if frame>=DMA32_FRAMES{self.high_managed-=1;self.high_free-=1;}
        }
    }
}

struct Global(UnsafeCell<FrameState>);
// SAFETY: STAGE 03.3 runs on the single bootstrap CPU with interrupts disabled.
// This is not an SMP-safe allocator; it must be replaced or synchronized before SMP.
unsafe impl Sync for Global {}

static PMM_LOCK:crate::smp::Lock=crate::smp::Lock::new();
static PMM: Global = Global(UnsafeCell::new(FrameState::new()));

fn parse_descriptor(info: &AetherBootInfo, index: usize) -> Option<Descriptor> {
    let stride = usize::try_from(info.memory_descriptor_stride).ok()?;
    let offset = index.checked_mul(stride)?;
    let base = usize::try_from(info.memory_map_address)
        .ok()?
        .checked_add(offset)?;
    // SAFETY: initialize() first validates the final memory map geometry.
    // The STAGE 03.2 loader maps its entire 256 KiB map buffer identically
    // and transfers its lifetime to the kernel after ExitBootServices.
    let raw = base as *const u8;
    let kind = unsafe { u32::from_le(ptr::read_unaligned(raw.cast::<u32>())) };
    let start = unsafe { u64::from_le(ptr::read_unaligned(raw.add(8).cast::<u64>())) };
    let pages = unsafe { u64::from_le(ptr::read_unaligned(raw.add(24).cast::<u64>())) };
    let end = start.checked_add(pages.checked_mul(PAGE_SIZE)?)?;
    if pages == 0
        || start & (PAGE_SIZE - 1) != 0
        || end <= start
        || end > (1u64 << 52)
    {
        return None;
    }
    Some(Descriptor { kind, start, end })
}

fn number(prefix: &[u8], mut value: u64) {
    let mut digits = [0u8; 20];
    let mut at = digits.len();
    loop {
        at -= 1;
        digits[at] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 { break; }
    }
    debug::write(prefix);
    debug::write(&digits[at..]);
    debug::write(b"\n");
}

/// Initialize once from the final loader-owned memory map.
///
/// # Safety
/// The caller must be the bootstrap processor at CPL0 with interrupts
/// disabled. The loader must have identity-mapped the final memory-map
/// buffer, kept it alive, and provided a validated 104-byte BootInfo v1.
/// Only memory classified ConventionalMemory is made available.
pub(crate) unsafe fn initialize(info: &AetherBootInfo) -> Result<(), &'static str> {
    debug::write(b"AETHER PMM INIT START\n");

    if info.validity & VALID_FINAL_MAP == 0 || info.validity & VALID_PRELIMINARY_MAP != 0 {
        return Err("final memory map not valid");
    }
    if info.memory_descriptor_version != 1 {
        return Err("unsupported descriptor version");
    }

    let count = usize::try_from(info.memory_descriptor_count)
        .map_err(|_| "memory descriptor count overflow")?;
    let stride = usize::try_from(info.memory_descriptor_stride)
        .map_err(|_| "memory descriptor stride overflow")?;
    if count == 0 || count > MAX_DESCRIPTORS || stride < 40 || stride % 8 != 0 {
        return Err("invalid memory map geometry");
    }
    let bytes = count.checked_mul(stride).ok_or("memory map size overflow")?;
    if bytes > MAX_MAP_BYTES {
        return Err("memory map exceeds transferred buffer");
    }
    let map_end = info.memory_map_address
        .checked_add(u64::try_from(bytes).map_err(|_| "map byte count overflow")?)
        .ok_or("memory map address overflow")?;
    if info.memory_map_address == 0
        || info.memory_map_address & (PAGE_SIZE - 1) != 0
        || map_end > (1u64 << 52)
    {
        return Err("invalid memory map address");
    }

    // Verify descriptors (including non-conventional types) and ensure that
    // no firmware-reported region overlaps another region.
    for i in 0..count {
        let a = parse_descriptor(info, i).ok_or("invalid memory descriptor")?;
        for j in 0..i {
            let b = parse_descriptor(info, j).ok_or("invalid memory descriptor")?;
            if a.start < b.end && b.start < a.end {
                return Err("overlapping memory descriptors");
            }
        }
    }
    debug::write(b"AETHER MEMORY MAP VALID\n");

    // SAFETY: only the bootstrap CPU accesses this static while IF=0.
    let state = unsafe { &mut *PMM.0.get() };
    if state.initialized {
        return Err("PMM already initialized");
    }

    // The loader tagged all live kernel, stack, page-table and boot-info
    // allocations LOADER_DATA. They remain excluded until explicit ownership
    // records are introduced. We deliberately leak rather than guess.
    for i in 0..count {
        let d = parse_descriptor(info, i).ok_or("memory descriptor changed")?;
        if d.kind != UEFI_CONVENTIONAL || d.start >= MAX_PHYSICAL {
            continue;
        }
        let first = (d.start / PAGE_SIZE).max(1) as usize;
        let last = (d.end.min(MAX_PHYSICAL) / PAGE_SIZE) as usize;
        for frame in first..last {
            state.add(frame);
        }
    }

    // Exclude the graphics buffer even in case of incorrect firmware typing.
    if info.validity & VALID_FRAMEBUFFER != 0 && info.framebuffer_size != 0 {
        let fb_end = info.framebuffer_address
            .checked_add(info.framebuffer_size)
            .ok_or("framebuffer range overflow")?;
        let first = (info.framebuffer_address / PAGE_SIZE)
            .min(FRAME_COUNT as u64) as usize;
        let last = fb_end
            .saturating_add(PAGE_SIZE - 1)
            .checked_div(PAGE_SIZE)
            .unwrap_or(FRAME_COUNT as u64)
            .min(FRAME_COUNT as u64) as usize;
        for frame in first..last {
            state.exclude(frame);
        }
    }

    if state.free == 0 {
        return Err("no safe conventional frames below 16 GiB");
    }
    state.initialized = true;
    debug::write(b"AETHER PROTECTED RANGES READY\n");
    debug::write(b"AETHER PMM ONLINE\n");
    number(b"AETHER PHYSICAL FRAMES FREE: ", state.free);
    number(b"AETHER PHYSICAL FRAMES RESERVED: ", FRAME_COUNT as u64 - state.managed);
    number(b"AETHER PHYSICAL FRAMES MANAGED: ", state.managed);
    number(b"AETHER PMM HIGH FRAMES MANAGED: ",state.high_managed);
    Ok(())
}

/// Return one physical 4 KiB frame, or None if unavailable.
/// This is a physical address, NOT a dereferenceable pointer.
pub(crate) fn allocate_frame() -> Option<u64> {
    let _lock=PMM_LOCK.lock();
    let state=unsafe{&mut*PMM.0.get()};
    if !state.initialized||state.free==0{return None;}
    allocate_zone(state,0,DMA32_FRAMES/64).or_else(||allocate_zone(state,DMA32_FRAMES/64,BITMAP_WORDS))
}
/// Private and shared user pages can reside above the DMA32 aperture.
/// Their physical addresses are never dereferenced without a mapping.
pub(crate) fn allocate_user_frame()->Option<u64>{
    let _lock=PMM_LOCK.lock();let state=unsafe{&mut*PMM.0.get()};
    if !state.initialized||state.free==0{return None;}
    allocate_zone(state,DMA32_FRAMES/64,BITMAP_WORDS).or_else(||allocate_zone(state,0,DMA32_FRAMES/64))
}
fn allocate_zone(state:&mut FrameState,first:usize,end:usize)->Option<u64>{
    if first==DMA32_FRAMES/64&&state.high_free==0||first==0&&state.free==state.high_free{return None;}
    let start=if (first..end).contains(&(state.next/64)){state.next/64}else{first};
    for off in 0..end-first{
        let i=first+(start-first+off)%(end-first);
        let mut available=state.eligible[i]&!state.allocated[i];
        if i==0{available&=!1;}
        if available==0{continue;}
        let bit=available.trailing_zeros()as usize;let frame=i*64+bit;
        state.allocated[i]|=1u64<<bit;state.free-=1;
        if frame>=DMA32_FRAMES{state.high_free-=1;}
        state.next=(frame+1)%FRAME_COUNT;return Some(frame as u64*PAGE_SIZE);
    }None
}

/// Only frames allocated by allocate_frame() may be returned.
#[allow(dead_code)]
pub(crate) fn free_frame(address: u64) -> Result<(), &'static str> {
    let _lock = PMM_LOCK.lock();
    if address == 0 || address >= MAX_PHYSICAL || address & (PAGE_SIZE - 1) != 0 {
        return Err("invalid physical frame");
    }
    // SAFETY: early single-CPU operation, with interrupts disabled.
    let state = unsafe { &mut *PMM.0.get() };
    if !state.initialized {
        return Err("PMM not initialized");
    }
    let frame = (address / PAGE_SIZE) as usize;
    if !state.eligible(frame) {
        return Err("frame not owned by PMM");
    }
    let slot = frame / 64;
    let mask = 1u64 << (frame % 64);
    if state.allocated[slot] & mask == 0 {
        return Err("frame not allocated or double free");
    }
    state.allocated[slot] &= !mask;
    state.free += 1;
    if frame>=DMA32_FRAMES{state.high_free+=1;}
    Ok(())
}

/// Snapshot free-frame accounting on BSP.
pub(crate) fn free_count() -> u64 {
    let _lock = PMM_LOCK.lock();
    unsafe { (*PMM.0.get()).free }
}

/// Counts within the bounded allocator address window, including its holes.
pub(crate) fn desktop_counts() -> Option<(u64,u64,u64)> {
    let _lock = PMM_LOCK.lock();
    // The PMM lock excludes mutations until all three counters have been copied.
    let state = unsafe { &*PMM.0.get() };
    state.initialized.then_some((state.managed,state.free,FRAME_COUNT as u64-state.managed))
}

pub(crate) fn high_counts()->(u64,u64){
    let _g=PMM_LOCK.lock();let s=unsafe{&*PMM.0.get()};
    (s.high_managed,s.high_free)
}
