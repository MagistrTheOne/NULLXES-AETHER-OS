//! BSP cooperative stackful kernel threads. No IRQ-side scheduling.
//! Fixed reusable slots with dedicated static stacks; no allocator dependency.
use core::{cell::UnsafeCell, ptr, arch::asm};
use crate::{context::{self, Context}, cpu, debug, timer};

const MAX_TASKS: usize = 8;
const STACK_BYTES: usize = 32 * 1024;
const CANARY: u64 = 0xa37e_5afe_cafe_1040;
type Entry = fn();

#[derive(Clone, Copy, PartialEq, Eq)]
enum State { Free, Ready, Running, Exited }
struct Task { context: Context, state: State, entry: Option<Entry>, switches: u64 }
impl Task {
    const fn empty() -> Self {
        Self { context: Context::empty(), state: State::Free, entry: None, switches: 0 }
    }
}
#[repr(C, align(4096))]
struct Stack([u8; STACK_BYTES]);
struct Core {
    dispatcher: Context,
    tasks: [Task; MAX_TASKS],
    current: usize,
    cursor: usize,
}
struct Shared<T>(UnsafeCell<T>);
// SAFETY: only BSP accesses scheduler state, never from an IRQ.
unsafe impl<T> Sync for Shared<T> {}
static CORE: Shared<Core> = Shared(UnsafeCell::new(Core {
    dispatcher: Context::empty(), tasks: [const { Task::empty() }; MAX_TASKS],
    current: MAX_TASKS, cursor: 0,
}));
static STACKS: Shared<[Stack; MAX_TASKS]> =
    Shared(UnsafeCell::new([const { Stack([0; STACK_BYTES]) }; MAX_TASKS]));

fn fail(reason: &[u8]) -> ! {
    debug::write(b"AETHER SCHEDULER FAILED: ");
    debug::write(reason);
    debug::write(b"\n");
    unsafe { cpu::halt_forever() }
}
fn stack_base(id: usize) -> *mut u8 {
    unsafe { ptr::addr_of_mut!((*STACKS.0.get())[id]).cast::<u8>() }
}
fn check_stack(id: usize) {
    if unsafe { ptr::read_volatile(stack_base(id).cast::<u64>()) } != CANARY {
        fail(b"stack canary corrupted");
    }
}
fn require_if_clear() {
    if cpu::instructions::read_rflags() & (1 << 9) != 0 { fail(b"IF must be clear"); }
}
/// Spawn a kernel thread. Must be called by the BSP dispatcher with IF clear.
pub(crate) fn spawn(entry: Entry) -> Result<usize, &'static str> {
    require_if_clear();
    let core = CORE.0.get();
    unsafe {
        if (*core).current != MAX_TASKS { return Err("spawn outside dispatcher"); }
        let id = (0..MAX_TASKS).find(|&i| matches!((*core).tasks[i].state, State::Free | State::Exited))
            .ok_or("no free task slots")?;
        let base = stack_base(id);
        ptr::write_volatile(base.cast::<u64>(), CANARY);
        // Top is 16-byte aligned; synthetic return address makes trampoline
        // entry RSP % 16 == 8, as required by SysV.
        let frame = base.add(STACK_BYTES - 64).cast::<usize>();
        for i in 0..6 { frame.add(i).write(0); }
        frame.add(6).write(task_trampoline as *const () as usize);
        frame.add(7).write(unexpected_return as *const () as usize);
        (*core).tasks[id] = Task {
            context: Context { rsp: frame as usize }, state: State::Ready,
            entry: Some(entry), switches: 0,
        };
        Ok(id)
    }
}
extern "sysv64" fn unexpected_return() -> ! { fail(b"trampoline returned") }

extern "sysv64" fn task_trampoline() -> ! {
    require_if_clear();
    let core = CORE.0.get();
    let id = unsafe { (*core).current };
    if id >= MAX_TASKS { fail(b"invalid current task"); }
    let entry = unsafe { (*core).tasks[id].entry }.unwrap_or_else(|| fail(b"missing entry"));
    unsafe { cpu::instructions::sti() };
    entry();
    unsafe { cpu::instructions::cli() };
    suspend(State::Exited);
    fail(b"exited task resumed")
}

fn suspend(state: State) {
    require_if_clear();
    let core = CORE.0.get();
    unsafe {
        let id = (*core).current;
        if id >= MAX_TASKS || (*core).tasks[id].state != State::Running {
            fail(b"invalid suspend");
        }
        check_stack(id);
        (*core).tasks[id].state = state;
        (*core).current = MAX_TASKS;
        // No Rust reference to scheduler state survives a switch.
        context::aether_switch(ptr::addr_of_mut!((*core).tasks[id].context),
                               ptr::addr_of!((*core).dispatcher));
        if (*core).current != id || (*core).tasks[id].state != State::Running {
            fail(b"invalid resume");
        }
        check_stack(id);
    }
}
/// Yield at a normal SysV call boundary, restoring the caller's IF on resume.
#[unsafe(no_mangle)]
extern "sysv64" fn aether_task_yield() {
    let enabled = cpu::instructions::read_rflags() & (1 << 9) != 0;
    unsafe { cpu::instructions::cli() };
    suspend(State::Ready);
    if enabled { unsafe { cpu::instructions::sti() }; }
}
pub(crate) fn yield_now() { aether_task_yield(); }

fn dispatch_one() -> bool {
    require_if_clear();
    let core = CORE.0.get();
    unsafe {
        if (*core).current != MAX_TASKS { fail(b"dispatcher reentry"); }
        for offset in 0..MAX_TASKS {
            let id = ((*core).cursor + offset) % MAX_TASKS;
            if (*core).tasks[id].state != State::Ready { continue; }
            check_stack(id);
            let rsp = (*core).tasks[id].context.rsp;
            let base = stack_base(id) as usize;
            if rsp < base + 8 || rsp > base + STACK_BYTES - 56 || rsp & 7 != 0 {
                fail(b"invalid saved stack pointer");
            }
            (*core).cursor = (id + 1) % MAX_TASKS;
            (*core).current = id;
            (*core).tasks[id].state = State::Running;
            (*core).tasks[id].switches += 1;
            context::aether_switch(ptr::addr_of_mut!((*core).dispatcher),
                                   ptr::addr_of!((*core).tasks[id].context));
            if (*core).current != MAX_TASKS || (*core).tasks[id].state == State::Running {
                fail(b"task failed to suspend");
            }
            check_stack(id);
            return true;
        }
    }
    false
}

fn worker<const ID: usize>() {
    let local = 0xace0_0000_u64 + ID as u64;
    let address = ptr::addr_of!(local) as usize;
    let base = stack_base(ID) as usize;
    if address < base || address >= base + STACK_BYTES { fail(b"wrong task stack"); }
    if ID == 0 { debug::write(b"AETHER TASK 0 STACK PASS\n"); }
    else { debug::write(b"AETHER TASK 1 STACK PASS\n"); }
    for _ in 0..100 {
        if unsafe { context::aether_context_probe() } != 1 { fail(b"register restore"); }
        if unsafe { ptr::read_volatile(ptr::addr_of!(local)) } != 0xace0_0000 + ID as u64 {
            fail(b"stack local restore");
        }
        if cpu::instructions::read_rflags() & (1 << 9) == 0 { fail(b"IF restore"); }
    }
    if ID == 0 { debug::write(b"AETHER TASK 0 CONTEXT 100 PASS\n"); }
    else { debug::write(b"AETHER TASK 1 CONTEXT 100 PASS\n"); }
}
fn reuse_worker() { yield_now(); debug::write(b"AETHER TASK SLOT REUSE PASS\n"); }

/// Enter the permanent BSP dispatcher after timer initialization, IF clear.
pub(crate) fn run() -> ! {
    require_if_clear();
    if spawn(worker::<0>) != Ok(0) || spawn(worker::<1>) != Ok(1) { fail(b"spawn"); }
    debug::write(b"AETHER STACKFUL SCHEDULER ONLINE\n");
    let mut observed = timer::ticks();
    let mut verified = false;
    let mut reuse_started = false;
    loop {
        let now = timer::ticks();
        if now != observed {
            observed = now;
            let _ = dispatch_one();
            let core = CORE.0.get();
            if !reuse_started && unsafe {
                (*core).tasks[0].state == State::Exited &&
                (*core).tasks[1].state == State::Exited
            } {
                debug::write(b"AETHER TASK EXIT PASS\n");
                if spawn(reuse_worker) != Ok(0) { fail(b"slot reuse"); }
                reuse_started = true;
            } else if reuse_started && !verified && unsafe { (*core).tasks[0].state == State::Exited } {
                debug::write(b"AETHER CONTEXT SWITCH VALIDATION PASS\n");
                verified = true;
            }
        }
        // STI interrupt shadow makes idle transition atomic with respect to IRQ0.
        unsafe { asm!("sti", "hlt", "cli", options(nostack)); }
    }
}
