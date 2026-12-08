//! BSP process ownership and deferred reaping under the kernel CR3.
use core::{arch::global_asm, cell::UnsafeCell, ptr};
use crate::{debug, elf, memory::{self, vmm::{Mapper, AddressSpace}}, scheduler};

struct Owned { space: AddressSpace, pid: u64, kind: u8 }
struct Manager {
    mapper: Option<Mapper>, slots: [Option<Owned>; scheduler::MAX],
    next_pid: u64, started: bool, reported: bool, workers: u8, faults: u8,
    baseline_frames: u64, baseline_tables: usize,
}
struct Global(UnsafeCell<Manager>);
// Boot and idle only, IF=0. IRQ handlers do not touch this owner.
unsafe impl Sync for Global {}
static MANAGER: Global = Global(UnsafeCell::new(Manager {
    mapper: None, slots: [const { None }; scheduler::MAX], next_pid: 1,
    started: false, reported: false, workers: 0, faults: 0,
    baseline_frames: 0, baseline_tables: 0,
}));
global_asm!(include_str!("../apps/boot_apps.S"));
unsafe extern "C" {
    static aether_worker_start: u8;
    static aether_worker_end: u8;
    static aether_fault_start: u8;
    static aether_fault_end: u8;
}
fn image(start: *const u8, end: *const u8) -> &'static [u8] {
    unsafe { core::slice::from_raw_parts(start, end as usize - start as usize) }
}
pub(crate) fn initialize(mapper: Mapper) {
    let m = unsafe { &mut *MANAGER.0.get() };
    assert!(m.mapper.is_none());
    m.mapper = Some(mapper);
}
fn spawn(m: &mut Manager, path: &[u8], kind: u8) -> Result<u64, &'static str> {
    let pid = m.next_pid;
    m.next_pid = pid.checked_add(1).ok_or("PID exhausted")?;
    let mapper = m.mapper.as_mut().ok_or("process mapper offline")?;
    let app = elf::load(mapper, crate::io::rom_image(path).ok_or("ELF path not found")?)?;
    let id = match scheduler::spawn_user(pid, app.space.root(), app.entry, app.stack) {
        Ok(id) => id,
        Err(e) => { mapper.destroy_space(app.space)?; return Err(e); }
    };
    assert!(m.slots[id].is_none());
    m.slots[id] = Some(Owned { space: app.space, pid, kind });
    crate::security::grant(id, kind == 1);
    if kind == 1 { crate::io::attach_boot_pipe(id, pid == 1)?; }
    Ok(pid)
}
pub(crate) fn launch_boot_apps() -> Result<(), &'static str> {
    let m = unsafe { &mut *MANAGER.0.get() };
    if m.started { return Err("boot apps already started"); }
    m.baseline_frames = memory::free_count();
    m.baseline_tables = m.mapper.as_ref().ok_or("mapper absent")?.arena_used();
    let worker = image(ptr::addr_of!(aether_worker_start), ptr::addr_of!(aether_worker_end));
    let fault = image(ptr::addr_of!(aether_fault_start), ptr::addr_of!(aether_fault_end));
    crate::io::install_boot_images(worker, fault)?;
    spawn(m, b"/bin/worker", 1)?;
    spawn(m, b"/bin/worker", 1)?;
    spawn(m, b"/bin/fault", 2)?;
    debug::write(b"AETHER ELF VFS EXEC PASS\n");
    m.started = true;
    debug::write(b"AETHER ELF64 APPLICATION LOADER ONLINE\n");
    debug::write(b"AETHER USER PROCESS SCHEDULER ONLINE\n");
    Ok(())
}
pub(crate) fn poll() -> Result<(), &'static str> {
    let m = unsafe { &mut *MANAGER.0.get() };
    if !m.started || m.reported { return Ok(()); }
    for id in 1..scheduler::MAX {
        let Some(info) = scheduler::exited_user(id) else { continue; };
        let owned = m.slots[id].take().ok_or("missing process ownership")?;
        if info.pid != owned.pid { return Err("PID ownership mismatch"); }
        let kind = owned.kind;
        m.mapper.as_mut().ok_or("mapper absent")?.destroy_space(owned.space)?;
        scheduler::release_user_slot(id);
        match kind {
            1 if info.code == 0 && info.fault == 0 && info.preemptions > 0 => {
                m.workers += 1;
                debug::write(b"AETHER USER ELF WORKER EXIT PASS\n");
            }
            2 if info.fault == 7 && info.code == 134 => {
                m.faults += 1;
                debug::write(b"AETHER USER EXCEPTION ISOLATED PASS\n");
            }
            _ => return Err("unexpected user process exit"),
        }
    }
    if m.workers == 2 && m.faults == 1 {
        if memory::free_count() != m.baseline_frames ||
            m.mapper.as_ref().ok_or("mapper absent")?.arena_used() != m.baseline_tables {
            return Err("process resource leak");
        }
        crate::io::finish_boot_exchange()?;
        debug::write(b"AETHER X87 SSE PROCESS CONTEXT PASS\n");
        if crate::xstate::features() & 4 != 0 {
            debug::write(b"AETHER AVX PROCESS CONTEXT PASS\n");
        }
        debug::write(b"AETHER ELF BSS AND PRIVATE DATA PASS\n");
        debug::write(b"AETHER USER PREEMPTION SYSCALL SLEEP PASS\n");
        debug::write(b"AETHER USER PROCESS REAP PASS\n");
        debug::write(b"AETHER USER PROCESS SCHEDULING PASS\n");
        m.reported = true;
    }
    Ok(())
}
