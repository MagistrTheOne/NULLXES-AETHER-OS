//! Single-BSP preemptive scheduler; kernel is integer-only, user xstate is eager-switched.
//! All scheduler mutations run with IF=0. No references survive IRET.
use core::{arch::asm, cell::UnsafeCell, ptr, sync::atomic::{AtomicU64, Ordering}};
use crate::{context::{self, Frame}, cpu, debug, timer, process, user, memory::vmm};

pub(crate) const MAX: usize = 8;
const IDLE: usize = 0;
const STACK_ALLOC_BYTES:usize=64*1024;
const STACK_BYTES:usize=STACK_ALLOC_BYTES-4096;
const QUANTUM: u64 = 5;
const CANARY: u64 = 0xa37e_5afe_cafe_1041;
type Entry = fn();
#[derive(Clone, Copy, PartialEq, Eq)]
enum State { Free, Ready, Running, Sleeping, Blocked, Exited }
struct Task { state: State, frame: usize, entry: Option<Entry>, ticks: u64, slice: u64, preemptions: u64, deadline: u64, wait_key: usize, root: u64, pid: u64, exit_code: u32, fault: u8 }
impl Task {
    const fn empty() -> Self {
        Self { state: State::Free, frame: 0, entry: None, ticks: 0, slice: 0, preemptions: 0, deadline: 0, wait_key: 0, root: 0, pid: 0, exit_code: 0, fault: 0 }
    }
}
#[repr(C, align(4096))]
struct Stack([u8; STACK_ALLOC_BYTES]);
struct Core { tasks: [Task; MAX], current: usize, online: bool, kernel_root: u64 }
struct Shared<T>(UnsafeCell<T>);
// SAFETY: BSP only, scheduler accesses serialized by IF=0.
unsafe impl<T> Sync for Shared<T> {}
static CORE: Shared<Core> = Shared(UnsafeCell::new(Core {
    tasks: [const { Task::empty() }; MAX], current: IDLE, online: false, kernel_root: 0,
}));
static STACKS: Shared<[Stack; MAX]> =
    Shared(UnsafeCell::new([const { Stack([0; STACK_ALLOC_BYTES]) }; MAX]));
static PROGRESS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static PREEMPTIONS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

// Nestable interrupt mask guard; restores only IF, not stale arithmetic flags.
// Must not be held across yield/exit; this is BSP-local, not an SMP lock.
pub(crate) struct IrqGuard { enabled: bool }
impl IrqGuard {
    pub(crate) fn new() -> Self {
        let enabled = cpu::instructions::read_rflags() & 0x200 != 0;
        unsafe { cpu::instructions::cli() };
        Self { enabled }
    }
}
impl Drop for IrqGuard {
    fn drop(&mut self) {
        if self.enabled { unsafe { cpu::instructions::sti() }; }
    }
}
pub(crate) fn fail(reason: &[u8]) -> ! {
    unsafe { cpu::instructions::cli() };
    debug::write(b"AETHER PREEMPTION FAILED: ");
    debug::write(reason);
    debug::write(b"\n");
    unsafe { cpu::halt_forever() }
}
fn guard_base(id:usize)->usize{
    unsafe{ptr::addr_of_mut!((*STACKS.0.get())[id].0)as usize}
}
fn base(id:usize)->usize{guard_base(id)+4096}
pub(crate) fn protect_stacks(mapper:&mut vmm::Mapper)->Result<(),&'static str>{
    for id in 0..MAX{mapper.protect_stack_guard(guard_base(id)as u64)?;}
    debug::write(b"AETHER KERNEL STACK GUARDS ONLINE\n");Ok(())
}
fn check(id: usize, frame: usize) {
    let lo = base(id);
    if frame < lo + 8 || frame > lo + STACK_BYTES - core::mem::size_of::<Frame>() || frame & 7 != 0 {
        fail(b"invalid interrupt frame");
    }
    if unsafe { ptr::read_volatile(lo as *const u64) } != CANARY { fail(b"stack canary"); }
}
fn spawn_at(id: usize, entry: Entry) {
    let _guard = IrqGuard::new();
    let core = CORE.0.get();
    unsafe {
        if !matches!((*core).tasks[id].state, State::Free | State::Exited) { fail(b"occupied slot"); }
        let lo = base(id);
        let top = lo + STACK_BYTES;
        ptr::write_volatile(lo as *mut u64, CANARY);
        let rsp = top - 8;
        (rsp as *mut usize).write(unexpected_return as *const () as usize);
        let frame = (top - 16 - core::mem::size_of::<Frame>()) as *mut Frame;
        ptr::write_bytes(frame, 0, 1);
        let cs: u16;
        let ss: u16;
        asm!("mov {0:x}, cs", out(reg) cs, options(nomem, nostack, preserves_flags));
        asm!("mov {0:x}, ss", out(reg) ss, options(nomem, nostack, preserves_flags));
        (*frame).rip = trampoline as *const () as u64;
        (*frame).cs = cs as u64;
        (*frame).ss = ss as u64;
        (*frame).rsp = rsp as u64;
        (*frame).rflags = 0x202;
        crate::xstate::reset(id);
        (*core).tasks[id] = Task { state: State::Ready, frame: frame as usize,
            entry: Some(entry), ticks: 0, slice: 0, preemptions: 0, deadline: 0, wait_key: 0, root: 0, pid: 0, exit_code: 0, fault: 0 };
    }
}
pub(crate) fn spawn(entry: Entry) -> Result<usize, &'static str> {
    let _guard = IrqGuard::new();
    let core = CORE.0.get();
    let id = (1..MAX).find(|&i| unsafe {
        matches!((*core).tasks[i].state, State::Free | State::Exited) && (*core).tasks[i].pid == 0 && (*core).current != i
    }).ok_or("no free task slots")?;
    spawn_at(id, entry);
    Ok(id)
}
extern "sysv64" fn unexpected_return() -> ! { fail(b"trampoline returned") }
extern "sysv64" fn trampoline() -> ! {
    let entry = {
        let _guard = IrqGuard::new();
        let core = CORE.0.get();
        unsafe { (*core).tasks[(*core).current].entry }.unwrap_or_else(|| fail(b"missing entry"))
    };
    entry();
    exit()
}
fn exit() -> ! {
    unsafe { cpu::instructions::cli() };
    let core = CORE.0.get();
    unsafe {
        let id = (*core).current;
        if id == IDLE { fail(b"idle exited"); }
        (*core).tasks[id].state = State::Exited;
        asm!("int 0x30");
    }
    fail(b"exited task resumed")
}

// Wrap-safe deadline comparison. Durations must be less than 2^63 ticks.
fn due(now: u64, deadline: u64) -> bool { now.wrapping_sub(deadline) < (1u64 << 63) }

fn require_thread() -> usize {
    let id = unsafe { (*CORE.0.get()).current };
    if id == IDLE || unsafe { (*CORE.0.get()).tasks[id].state != State::Running } {
        fail(b"blocking operation outside running thread");
    }
    id
}

pub(crate) fn current_id() -> usize {
    let _guard = IrqGuard::new();
    require_thread()
}

/// Thread-only API. Caller must have IF enabled and hold no IRQ guard.
pub(crate) fn sleep(ticks: u64) {
    if ticks == 0 { return; }
    if ticks >= 1u64 << 63 { fail(b"sleep duration overflow"); }
    if cpu::instructions::read_rflags() & 0x200 == 0 { fail(b"sleep with IF clear"); }
    let _guard = IrqGuard::new();
    let id = require_thread();
    let core = CORE.0.get();
    unsafe {
        (*core).tasks[id].deadline = timer::ticks().wrapping_add(ticks);
        (*core).tasks[id].state = State::Sleeping;
        asm!("int 0x30");
    }
}

/// Atomic check-and-park support. Only synchronization primitives call this
/// while owning their local IRQ guard; no references may survive the switch.
pub(crate) fn park(key: usize) {
    if key == 0 || cpu::instructions::read_rflags() & 0x200 != 0 {
        fail(b"invalid park contract");
    }
    let id = require_thread();
    let core = CORE.0.get();
    unsafe {
        (*core).tasks[id].wait_key = key;
        (*core).tasks[id].state = State::Blocked;
        asm!("int 0x30");
    }
}

/// Wake one waiter, scanning from the running slot in round-robin order.
/// Must be called with IF clear so predicate changes and wake are atomic.
pub(crate) fn wake_one(key: usize) -> bool {
    if key == 0 || cpu::instructions::read_rflags() & 0x200 != 0 { fail(b"invalid wake"); }
    let core = CORE.0.get();
    unsafe {
        for offset in 1..=MAX {
            let id = ((*core).current + offset) % MAX;
            if (*core).tasks[id].state == State::Blocked && (*core).tasks[id].wait_key == key {
                (*core).tasks[id].wait_key = 0;
                (*core).tasks[id].state = State::Ready;
                return true;
            }
        }
    }
    false
}

/// Called only by IRQ0 with IF=0, after saving all GPRs.
pub(crate) fn on_tick(frame: *mut Frame) -> *mut Frame { schedule(frame, true) }
#[unsafe(no_mangle)]
extern "sysv64" fn aether_reschedule(frame: *mut Frame) -> *mut Frame { schedule(frame, false) }

fn schedule(frame: *mut Frame, tick: bool) -> *mut Frame {
    if cpu::instructions::read_rflags() & 0x200 != 0 { fail(b"IF set in scheduler"); }
    let core = CORE.0.get();
    unsafe {
        if !(*core).online { return frame; }
        let old = (*core).current;
        check(old, frame as usize);
        (*core).tasks[old].frame = frame as usize;
        if tick {
            let now = timer::ticks();
            for id in 1..MAX {
                if (*core).tasks[id].state == State::Sleeping && due(now, (*core).tasks[id].deadline) {
                    (*core).tasks[id].state = State::Ready;
                }
            }
            (*core).tasks[old].ticks += 1;
            (*core).tasks[old].slice += 1;
            if old != IDLE && (*core).tasks[old].slice < QUANTUM { return frame; }
        }
        // Give the deferred GPU service a scheduling opportunity at a
        // quantum boundary even if an application busy-polls its job.
        // Never submit a device command inside the timer interrupt.
        let next = if old != IDLE && (*core).tasks[IDLE].state == State::Ready
            && (crate::gpu::tensor_pending()||crate::gpu::present_pending()) {
            IDLE
        } else {
            (1..=MAX).map(|n| (old + n) % MAX)
                .find(|&i| i != IDLE && (*core).tasks[i].state == State::Ready)
                .unwrap_or_else(|| if old != IDLE && (*core).tasks[old].state == State::Running { old } else { IDLE })
        };
        (*core).tasks[old].slice = 0;
        if next == old { return frame; }
        // Kernel and interrupt handlers are compiled soft-float. Save the
        // outgoing hardware state before switching ownership, not lazily.
        crate::xstate::switch(old, next);
        if (*core).tasks[old].state == State::Running {
            (*core).tasks[old].state = State::Ready;
            if tick && old != IDLE {
                (*core).tasks[old].preemptions += 1;
                if old == 1 || old == 2 {
                    PREEMPTIONS[old - 1].fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        if (*core).tasks[next].state != State::Ready { fail(b"invalid next state"); }
        (*core).tasks[next].state = State::Running;
        (*core).tasks[next].slice = 0;
        (*core).current = next;
        let saved = (*core).tasks[next].frame;
        check(next, saved);
        let root = if (*core).tasks[next].root == 0 { (*core).kernel_root } else { (*core).tasks[next].root };
        user::set_rsp0((base(next) + STACK_BYTES) as u64);
        if cpu::instructions::read_cr3() != root { vmm::load_root(root); }
        saved as *mut Frame
    }
}

fn worker<const N: usize>() {
    let local = 0xabc0_0000_u64 + N as u64;
    let address = ptr::addr_of!(local) as usize;
    if address < base(N + 1) || address >= base(N + 1) + STACK_BYTES { fail(b"wrong stack"); }
    // Each busy probe waits for the peer to advance. Neither task yields.
    for round in 1..=20 {
        PROGRESS[N].store(round, Ordering::Relaxed);
        if unsafe { context::aether_busy_probe(&PROGRESS[1-N], round) } != 1 {
            fail(b"GPR corruption");
        }
        if unsafe { ptr::read_volatile(ptr::addr_of!(local)) } != 0xabc0_0000 + N as u64 {
            fail(b"stack local corruption");
        }
    }
    if PREEMPTIONS[N].load(Ordering::Relaxed) == 0 { fail(b"no timer preemption"); }
    if N == 0 { debug::write(b"AETHER CPU TASK 0 NO-YIELD PASS\n"); }
    else { debug::write(b"AETHER CPU TASK 1 NO-YIELD PASS\n"); }
}

static EVENT: crate::sync::Semaphore = crate::sync::Semaphore::new(0, 1);
static ACK: crate::sync::Semaphore = crate::sync::Semaphore::new(0, 1);
static LOCK: crate::sync::Mutex<u64> = crate::sync::Mutex::new(0);
static PHASE: AtomicU64 = AtomicU64::new(0);

fn sync_waiter() {
    let before = timer::ticks();
    EVENT.acquire();
    if timer::ticks().wrapping_sub(before) < 10 { fail(b"early semaphore wake"); }
    debug::write(b"AETHER SEMAPHORE BLOCK WAKE PASS\n");
    PHASE.store(1, Ordering::Release);
    {
        let mut value = LOCK.lock();
        if *value != 41 { fail(b"mutex protected value"); }
        *value += 1;
    }
    debug::write(b"AETHER MUTEX CONTENTION PASS\n");
    if ACK.release().is_err() { fail(b"ack release"); }
}
fn sync_signaler() {
    let before = timer::ticks();
    {
        let mut value = LOCK.lock();
        *value = 41;
        sleep(12);
        if timer::ticks().wrapping_sub(before) < 12 { fail(b"early sleep wake"); }
        debug::write(b"AETHER TIMER SLEEP WAKE PASS\n");
        if EVENT.release().is_err() { fail(b"event release"); }
        sleep(10);
        if PHASE.load(Ordering::Acquire) != 1 { fail(b"waiter did not run"); }
        // The waiter must be blocked on the held mutex, not spinning.
        let _irq = IrqGuard::new();
        if unsafe { (*CORE.0.get()).tasks[1].state != State::Blocked } { fail(b"mutex waiter not blocked"); }
    }
    ACK.acquire();
    if *LOCK.lock() != 42 { fail(b"mutex final value"); }
    // Overflow must not modify a full semaphore.
    if EVENT.release().is_err() || EVENT.release().is_ok() { fail(b"semaphore overflow"); }
    EVENT.acquire();
    debug::write(b"AETHER SYNCHRONIZATION INTEGRITY PASS\n");
}

fn idle() {
    let mut verified = false;
    let mut sync_started = false;
    let mut sync_verified = false;
    loop {
        {
            let _guard = IrqGuard::new();
            let core = CORE.0.get();
            if !verified && unsafe {
                (*core).tasks[1].state == State::Exited && (*core).tasks[2].state == State::Exited
            } {
                debug::write(b"AETHER PREEMPTIVE TASK EXIT PASS\n");
                debug::write(b"AETHER PREEMPTIVE MULTITASKING PASS\n");
                verified = true;
                if spawn(sync_waiter) != Ok(1) || spawn(sync_signaler) != Ok(2) { fail(b"sync spawn"); }
                sync_started = true;
                debug::write(b"AETHER BLOCKING SCHEDULER ONLINE\n");
            } else if sync_started && !sync_verified && unsafe {
                (*core).tasks[1].state == State::Exited && (*core).tasks[2].state == State::Exited
            } {
                debug::write(b"AETHER BLOCKING SYNCHRONIZATION PASS\n");
                sync_verified = true;
                process::launch_boot_apps().unwrap_or_else(|e| fail(e.as_bytes()));
            }
            if sync_verified { process::poll().unwrap_or_else(|e| fail(e.as_bytes())); }
        }
        crate::work::poll();
        crate::gpu::tensor_poll();
        crate::compositor::poll();
        crate::graphics::poll_present();
        crate::net::poll();
        unsafe { cpu::instructions::hlt() };
    }
}
pub(crate) fn run() -> ! {
    if cpu::instructions::read_rflags() & 0x200 != 0 { fail(b"boot IF set"); }
    // Nested critical sections must not enable IF prematurely.
    {
        let outer = IrqGuard::new();
        { let _inner = IrqGuard::new(); }
        if cpu::instructions::read_rflags() & 0x200 != 0 { fail(b"nested IRQ guard"); }
        drop(outer);
    }
    spawn_at(IDLE, idle);
    if spawn(worker::<0>) != Ok(1) || spawn(worker::<1>) != Ok(2) { fail(b"spawn"); }
    let core = CORE.0.get();
    unsafe {
        (*core).kernel_root = cpu::instructions::read_cr3();
        user::set_rsp0((base(IDLE) + STACK_BYTES) as u64);
        (*core).current = IDLE;
        (*core).tasks[IDLE].state = State::Running;
        (*core).online = true;
        debug::write(b"AETHER PREEMPTIVE SCHEDULER ONLINE\n");
        debug::write(b"AETHER QUANTUM 5 TICKS\n");
        debug::write(b"AETHER IDLE TASK READY\n");
        crate::xstate::enter(IDLE);
        context::aether_enter_frame((*core).tasks[IDLE].frame as *const Frame)
    }
}


/// Publish a user context, with ownership retained by the process manager.
pub(crate) fn spawn_user(pid: u64, root: u64, rip: u64, rsp: u64) -> Result<usize, &'static str> {
    if cpu::instructions::read_rflags() & 0x200 != 0 || pid == 0 || root == 0 {
        return Err("invalid user spawn contract");
    }
    let core = CORE.0.get();
    unsafe {
        if !(*core).online || cpu::instructions::read_cr3() != (*core).kernel_root {
            return Err("user spawn requires kernel context");
        }
        let id = (1..MAX).find(|&i| (*core).tasks[i].pid == 0 &&
            matches!((*core).tasks[i].state, State::Free | State::Exited) &&
            (*core).current != i).ok_or("no user process slot")?;
        let lo = base(id);
        let top = lo + STACK_BYTES;
        ptr::write_volatile(lo as *mut u64, CANARY);
        let frame = (top - core::mem::size_of::<Frame>()) as *mut Frame;
        ptr::write_bytes(frame, 0, 1);
        (*frame).rip = rip;
        (*frame).rsp = rsp;
        (*frame).cs = user::USER_CS;
        (*frame).ss = user::USER_SS;
        (*frame).rflags = 0x202;
        crate::xstate::reset(id);
        (*core).tasks[id] = Task {
            state: State::Ready, frame: frame as usize, entry: None,
            ticks: 0, slice: 0, preemptions: 0, deadline: 0, wait_key: 0,
            root, pid, exit_code: 0, fault: 0,
        };
        Ok(id)
    }
}
pub(crate) struct ExitInfo { pub pid: u64, pub code: u32, pub fault: u8, pub preemptions: u64 }
pub(crate) fn exited_user(id: usize) -> Option<ExitInfo> {
    let core = CORE.0.get();
    unsafe {
        let t = &(*core).tasks[id];
        if t.pid == 0 || t.state != State::Exited || (*core).current == id { return None; }
        Some(ExitInfo { pid: t.pid, code: t.exit_code, fault: t.fault, preemptions: t.preemptions })
    }
}
pub(crate) fn release_user_slot(id: usize) {
    if exited_user(id).is_none() { fail(b"reap live process"); }
    crate::xstate::reset(id);
    unsafe { (*CORE.0.get()).tasks[id] = Task::empty(); }
}
/// Runtime exception and syscall entry, IF=0.
#[unsafe(no_mangle)]
extern "sysv64" fn aether_runtime_trap(frame: *mut Frame, vector: u64, _error: u64) -> *mut Frame {
    let core = CORE.0.get();
    unsafe {
        let id = (*core).current;
        if !(*core).online || (*frame).cs & 3 != 3 || (*core).tasks[id].pid == 0 {
            fail(b"kernel exception or invalid runtime gate");
        }
        check(id, frame as usize);
        if cpu::instructions::read_cr3() != (*core).tasks[id].root { fail(b"wrong process CR3"); }
        if vector != 128 {
            crate::security::fault(id, vector);
            crate::security::revoke(id);
            crate::gui::release(id);crate::net::release(id);crate::work::release(id);
            crate::io::close_process(id);
            (*core).tasks[id].fault = vector as u8 + 1;
            (*core).tasks[id].exit_code = 128 + vector as u32;
            (*core).tasks[id].state = State::Exited;
            return schedule(frame, false);
        }
        let number = (*frame).rax;
        let args = [(*frame).rdi, (*frame).rsi, (*frame).rdx, (*frame).r10, (*frame).r8, (*frame).r9];
        if !crate::security::authorize(id, number) {
            (*frame).rax = (-13i64) as u64;
            return frame;
        }
        match number {
            5 => (*frame).rax = (*core).tasks[id].pid,
            6 => (*frame).rax = timer::ticks(),
            7 => { (*frame).rax = 0; return schedule(frame, false); }
            8 => {
                if args[0] >= 1u64 << 63 { (*frame).rax = (-22i64) as u64; }
                else if args[0] != 0 {
                    (*frame).rax = 0;
                    (*core).tasks[id].deadline = timer::ticks().wrapping_add(args[0]);
                    (*core).tasks[id].state = State::Sleeping;
                    return schedule(frame, false);
                } else { (*frame).rax = 0; }
            }
            15 => (*frame).rax = crate::xstate::features(),
            26|27|36..=41|68 => (*frame).rax = process::memory_call(id,number,args),
            42..=51 => (*frame).rax = crate::gpu::dispatch(id,number,args),
            52..=67 => (*frame).rax = crate::gpu::tensor_dispatch(id,number,args),
            28..=31 => (*frame).rax = crate::net::socket_call(id,number,args),
            32..=35 => (*frame).rax = crate::work::dispatch(id,number,args),
            9..=14 | 16..=25 => match if (20..=24).contains(&number) {crate::gui::dispatch(id,number,args)} else {crate::io::dispatch(id,number,args)} {
                crate::io::Action::Return(value) => (*frame).rax = value,
                crate::io::Action::Block(key) => {
                    // INT imm8 is precisely two bytes; preserve arguments and ID.
                    let Some(retry) = (*frame).rip.checked_sub(2) else { fail(b"bad syscall RIP"); };
                    let mut opcode=[0u8;2];
                    if !crate::usercopy::read(retry,&mut opcode)||opcode!=[0xcd,0x80]{
                        crate::security::fault(id,13);
                        crate::security::revoke(id);crate::gui::release(id);crate::net::release(id);crate::work::release(id);crate::io::close_process(id);
                        (*core).tasks[id].fault=14;(*core).tasks[id].exit_code=141;
                        (*core).tasks[id].state=State::Exited;return schedule(frame,false);
                    }
                    (*frame).rip = retry;
                    (*core).tasks[id].wait_key = key;
                    (*core).tasks[id].state = State::Blocked;
                    return schedule(frame, false);
                }
            },
            _ => match crate::syscall::dispatch(number, args) {
                crate::syscall::Outcome::Return(value) => (*frame).rax = value,
                crate::syscall::Outcome::Exit(code) => {
                    crate::security::revoke(id);
                    crate::gui::release(id);crate::net::release(id);crate::work::release(id);
                    crate::io::close_process(id);
                    (*core).tasks[id].exit_code = code;
                    (*core).tasks[id].state = State::Exited;
                    return schedule(frame, false);
                }
            }
        }
        frame
    }
}


/// Resolve only a live user PID; slots cannot be reused before reaping.
pub(crate) fn slot_for_pid(pid: u64) -> Option<usize> {
    if pid == 0 { return None; }
    let core = CORE.0.get();
    (1..MAX).find(|&id| unsafe {
        (*core).tasks[id].pid == pid &&
        !matches!((*core).tasks[id].state, State::Free | State::Exited)
    })
}
pub(crate) fn user_pid(id: usize) -> u64 {
    unsafe { (*CORE.0.get()).tasks[id].pid }
}
pub(crate) fn wake_all(key: usize) {
    while wake_one(key) {}
}


#[derive(Clone,Copy)]
pub(crate) struct ProcessInfo{pub pid:u64,pub state:u8,pub ticks:u64}
pub(crate) fn snapshot(out:&mut[ProcessInfo;MAX])->usize{
    let _g=IrqGuard::new();let core=CORE.0.get();let mut n=0;
    for id in 1..MAX{
        let t=unsafe{&(*core).tasks[id]};if t.pid==0{continue;}
        let state=match t.state{State::Free=>0,State::Ready=>1,State::Running=>2,State::Sleeping=>3,State::Blocked=>4,State::Exited=>5};
        out[n]=ProcessInfo{pid:t.pid,state,ticks:t.ticks};n+=1;
    }n
}
pub(crate) fn terminate_user(id:usize)->Result<(),&'static str>{
    let _g=IrqGuard::new();let core=CORE.0.get();
    unsafe{
        if id==0||id>=MAX||(*core).current!=IDLE||(*core).tasks[id].pid==0||
            matches!((*core).tasks[id].state,State::Free|State::Exited){return Err("process not terminable");}
        crate::security::revoke(id);crate::gui::release(id);crate::net::release(id);crate::work::release(id);crate::io::close_process(id);
        (*core).tasks[id].exit_code=143;(*core).tasks[id].fault=0;(*core).tasks[id].wait_key=0;
        (*core).tasks[id].state=State::Exited;
    }Ok(())
}
