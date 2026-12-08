//! STAGE 03.7: non-destructive BSP runtime diagnostics.
//! Executes only after PMM, VMM, heap mapping, and IDT initialization.
use core::{alloc::Layout, ptr};
use crate::{debug, memory::{self, vmm::{Mapper, HEAP_START, HEAP_PAGES}, heap}};

fn ensure(condition: bool, reason: &'static str) -> Result<(), &'static str> {
    if condition { Ok(()) } else { Err(reason) }
}

pub(crate) fn validate(mapper: &mut Mapper) -> Result<(), &'static str> {
    debug::write(b"AETHER RUNTIME VALIDATION START\n");

    // Exercise PMM ownership and double-free rejection on a temporary frame.
    let frame = memory::allocate_frame().ok_or("PMM allocation failed")?;
    ensure(frame != 0 && frame & 4095 == 0, "PMM alignment invalid")?;
    memory::free_frame(frame)?;
    ensure(memory::free_frame(frame).is_err(), "PMM accepted double free")?;
    ensure(memory::free_frame(0).is_err(), "PMM accepted null frame")?;
    debug::write(b"AETHER PMM ALLOC/FREE PASS\n");

    // The last heap page is not used by this early probe. Temporarily
    // remove it, check ownership, and restore exactly the same frame.
    let va = HEAP_START + (HEAP_PAGES as u64 - 1) * 4096;
    ensure(mapper.map_page(va, frame).is_err(), "VMM accepted duplicate map")?;
    let original = mapper.unmap_heap_page(va)?;
    ensure(original != 0 && original & 4095 == 0, "VMM returned invalid frame")?;
    ensure(mapper.unmap_heap_page(va).is_err(), "VMM accepted duplicate unmap")?;
    mapper.map_page(va, original)?;
    // SAFETY: the last heap page is mapped RW/NX and not yet allocated.
    unsafe {
        let p = va as *mut u64;
        ptr::write_volatile(p, 0xA37E_03A7_55AA_F00D);
        ensure(ptr::read_volatile(p) == 0xA37E_03A7_55AA_F00D,
            "VMM mapped readback mismatch")?;
    }
    debug::write(b"AETHER VMM MAP/UNMAP PASS\n");

    // Exercise the actual global allocator without relying on alloc crate.
    let layout = Layout::from_size_align(128, 64).map_err(|_| "invalid heap layout")?;
    // SAFETY: the 1 MiB heap has already been mapped and BSP is exclusive.
    let block = unsafe { heap::allocate_probe(layout) };
    ensure(!block.is_null(), "heap allocation returned null")?;
    ensure((block as usize) & 63 == 0, "heap alignment invalid")?;
    // SAFETY: allocation owns 128 writable bytes.
    unsafe {
        for i in 0..128 { ptr::write_volatile(block.add(i), i as u8 ^ 0xA5); }
        for i in 0..128 {
            ensure(ptr::read_volatile(block.add(i)) == (i as u8 ^ 0xA5),
                "heap readback mismatch")?;
        }
    }
    debug::write(b"AETHER HEAP ALLOC/READBACK PASS\n");
    debug::write(b"AETHER RUNTIME VALIDATION PASS\n");
    Ok(())
}
