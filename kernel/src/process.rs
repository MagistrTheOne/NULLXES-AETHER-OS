//! BSP process ownership and deferred reaping under the kernel CR3.
use core::{arch::global_asm, cell::UnsafeCell, ptr};
use crate::{debug, elf, memory::{self, vmm::{Mapper, AddressSpace}}, scheduler};

struct Owned { space: AddressSpace, pid: u64, kind: u8, ai_gpu: Option<bool> }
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
    m.slots[id] = Some(Owned { space: app.space, pid, kind, ai_gpu:None });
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
    if !m.started { return Ok(()); }
    for id in 1..scheduler::MAX {
        let Some(info) = scheduler::exited_user(id) else { continue; };
        let owned = m.slots[id].take().ok_or("missing process ownership")?;
        if info.pid != owned.pid { return Err("PID ownership mismatch"); }
        let kind = owned.kind;
        crate::shared::owner_exit(owned.pid)?;
        crate::gpu::release(id,owned.pid);
        crate::io::release_ai_prompt(owned.pid);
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
            3 => { debug::write(b"AETHER DISK APP REAP PASS\n"); }
            _ => return Err("unexpected user process exit"),
        }
    }
    if !m.reported && m.workers == 2 && m.faults == 1 {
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


// A bounded supervisor-only staging buffer; never shared with an application.
const APP_MAX:usize=128*1024;
static mut APP_IMAGE:[u8;APP_MAX]=[0;APP_MAX];
pub(crate) fn spawn_disk(path:&[u8])->Result<u64,&'static str>{
    let _g=scheduler::IrqGuard::new();
    let m=unsafe{&mut *MANAGER.0.get()};
    if !m.reported{return Err("boot process validation not finished");}
    if !path.starts_with(b"/disk/"){return Err("exec requires /disk path");}
    let file=crate::diskfs::lookup(path)?;
    let len=file.size as usize;
    if file.dir||len<64||len>APP_MAX{return Err("invalid disk ELF size");}
    let buf=unsafe{&mut *ptr::addr_of_mut!(APP_IMAGE)};
    let result=(||->Result<u64,&'static str>{
        if crate::diskfs::read_at(file,0,&mut buf[..len])?!=len{return Err("short ELF disk read");}
        let pid=m.next_pid;
        m.next_pid=pid.checked_add(1).ok_or("PID exhausted")?;
        let mapper=m.mapper.as_mut().ok_or("process mapper offline")?;
        let app=elf::load_disk(mapper,&buf[..len])?;
        let id=match scheduler::spawn_user(pid,app.space.root(),app.entry,app.stack){
            Ok(id)=>id,Err(e)=>{mapper.destroy_space(app.space)?;return Err(e);}
        };
        assert!(m.slots[id].is_none());
        m.slots[id]=Some(Owned{space:app.space,pid,kind:3,ai_gpu:None});
        crate::security::grant_app(id);
        debug::write(b"AETHER DISK ELF PROCESS LAUNCHED\n");
        Ok(pid)
    })();
    buf[..len].fill(0);
    result
}
pub(crate) fn terminate(pid:u64)->Result<(),&'static str>{
    let _g=scheduler::IrqGuard::new();
    let m=unsafe{&*MANAGER.0.get()};
    if !m.reported{return Err("boot process validation not finished");}
    let id=scheduler::slot_for_pid(pid).ok_or("PID not found")?;
    if m.slots[id].as_ref().is_none_or(|p|p.kind!=3||p.pid!=pid){return Err("not a managed disk app");}
    scheduler::terminate_user(id)?;
    debug::write(b"AETHER APPLICATION TERMINATED BY PID\n");
    Ok(())
}

pub(crate) fn memory_call(id:usize,op:u64,a:[u64;6])->u64{
    let _g=scheduler::IrqGuard::new();
    let m=unsafe{&mut *MANAGER.0.get()};
    let Some(p)=m.slots[id].as_mut()else{return (-13i64)as u64;};
    if p.kind!=3||p.pid!=scheduler::user_pid(id){return (-13i64)as u64;}
    let Some(mapper)=m.mapper.as_mut()else{return (-19i64)as u64;};
    if (36..=41).contains(&op){return crate::shared::call(p.pid,&mut p.space,mapper,op,a).unwrap_or_else(|e|e as u64);}
    let result=match op{
        26=>p.space.mmap(mapper,a[0]),
        27=>p.space.munmap(mapper,a[0],a[1]),
        68=>{
            // map_file(path_ptr,path_len,offset,bytes); existing APP
            // capability + the same read-only /disk/apps scope as open().
            (||->Result<u64,i64>{
                if a[1]==0||a[1]>128{return Err(-22);}
                let mut path=[0u8;128];let n=a[1]as usize;
                if !crate::usercopy::read(a[0],&mut path[..n]){return Err(-14);}
                if !crate::security::file_path(id,&path[..n],0)||!path[..n].get(..11).is_some_and(|p|p.eq_ignore_ascii_case(b"/disk/apps/")){return Err(-13);}
                let f=crate::diskfs::lookup(&path[..n]).map_err(|_|-2i64)?;
                p.space.map_file(mapper,f,a[2],a[3])
            })()
        }
        _=>Err(-38),
    };
    match result{
        Ok(v)=>{debug::write(match op{26=>b"AETHER USER MMAP ONLINE\n" as &[u8],68=>b"AETHER USER READONLY FILE MAP ONLINE\n",_=>b"AETHER USER MUNMAP ONLINE\n"});v}
        Err(e)=>e as u64,
    }
}

pub(crate) fn spawn_ai(prompt:&[u8],gpu:bool)->Result<u64,&'static str>{
    let _g=scheduler::IrqGuard::new();
    if prompt.is_empty()||prompt.len()>88{return Err("AI prompt length");}
    let pid=spawn_disk(b"/disk/apps/KLAREN2.ELF")?;
    if crate::io::stage_ai_prompt(pid,gpu,prompt).is_err(){
        let _=terminate(pid);return Err("AI prompt staging failed");
    }
    Ok(pid)
}


pub(crate) fn spawn_ai_session(prompt:&[u8],gpu:bool)->Result<u64,&'static str>{
    spawn_ai_session_path(prompt,gpu,b"/disk/apps/KLAREN3.ELF")
}
pub(crate) fn spawn_ai_session_v4(prompt:&[u8],gpu:bool,moe:bool)->Result<u64,&'static str>{
    spawn_ai_session_path(prompt,gpu,if moe{b"/disk/apps/KLRMOE.ELF"}else{b"/disk/apps/KLAREN4.ELF"})
}
fn spawn_ai_session_path(prompt:&[u8],gpu:bool,path:&[u8])->Result<u64,&'static str>{
    let _g=scheduler::IrqGuard::new();
    if prompt.is_empty()||prompt.len()>88{return Err("AI prompt length");}
    let pid=spawn_disk(path)?;
    let id=scheduler::slot_for_pid(pid).ok_or("session slot missing")?;
    if crate::io::stage_ai_prompt(pid,gpu,prompt).is_err(){
        let _=terminate(pid);return Err("AI prompt staging failed");
    }
    let m=unsafe{&mut*MANAGER.0.get()};
    m.slots[id].as_mut().ok_or("session owner missing")?.ai_gpu=Some(gpu);
    debug::write(b"AETHER AI SESSION CREATED\n");Ok(pid)
}
pub(crate) fn send_ai_session(pid:u64,prompt:&[u8])->Result<(),&'static str>{
    let _g=scheduler::IrqGuard::new();
    if prompt.is_empty()||prompt.len()>88{return Err("AI prompt length");}
    let id=scheduler::slot_for_pid(pid).ok_or("session PID not found")?;
    let m=unsafe{&*MANAGER.0.get()};
    let p=m.slots[id].as_ref().filter(|p|p.pid==pid&&p.kind==3).ok_or("session owner missing")?;
    let gpu=p.ai_gpu.ok_or("not an AI session")?;
    crate::io::stage_ai_prompt(pid,gpu,prompt).map_err(|_|"AI request pending or RAMFS full")?;
    debug::write(b"AETHER AI SESSION REQUEST QUEUED\n");Ok(())
}
