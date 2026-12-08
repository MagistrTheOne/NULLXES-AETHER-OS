//! STAGE 03.9: deterministic cooperative kernel task dispatcher.
//! BSP only. Tasks are short, nonblocking callbacks; no context switching yet.
use crate::{debug, timer};

type TaskFn = fn(&mut Task);
pub(crate) struct Task {
    runs: u64,
    last_tick: u64,
    action: TaskFn,
}
impl Task {
    const fn new(action: TaskFn) -> Self { Self { runs: 0, last_tick: 0, action } }
    fn run(&mut self, tick: u64) {
        self.runs += 1;
        self.last_tick = tick;
        (self.action)(self);
    }
}
fn heartbeat(task: &mut Task) {
    if task.runs == 1 { debug::write(b"AETHER TASK HEARTBEAT FIRST RUN\n"); }
    if task.runs == 100 { debug::write(b"AETHER TASK HEARTBEAT 100 RUNS PASS\n"); }
}
fn housekeeping(task: &mut Task) {
    if task.runs == 1 { debug::write(b"AETHER TASK HOUSEKEEPING FIRST RUN\n"); }
    if task.runs == 100 { debug::write(b"AETHER TASK HOUSEKEEPING 100 RUNS PASS\n"); }
}
pub(crate) struct Scheduler {
    tasks: [Task; 2],
    observed_tick: u64,
}
impl Scheduler {
    pub(crate) fn new() -> Self {
        debug::write(b"AETHER COOPERATIVE SCHEDULER ONLINE\n");
        Self {
            tasks: [Task::new(heartbeat), Task::new(housekeeping)],
            observed_tick: timer::ticks(),
        }
    }
    /// Each task is dispatched once per newly observed timer tick.
    /// Missed ticks are coalesced to prevent unbounded catch-up loops.
    pub(crate) fn dispatch(&mut self) {
        let tick = timer::ticks();
        if tick == self.observed_tick { return; }
        self.observed_tick = tick;
        for task in &mut self.tasks { task.run(tick); }
    }
}
