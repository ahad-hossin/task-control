//! Keeps the way to "End" open while the PC is overloaded.
//!
//! A thread of its own looks once a second, at the highest priority a program can have, for about
//! 20 microseconds. It
//!
//! - measures whether programs still get on: see `Seen::trouble`. That is not the same as a PC that
//!   is busy: a game or a compiler may use every processor without anybody waiting,
//! - switches the emergency mode on and off, with a delay so that it does not flicker. What gets
//!   simpler asks `State::overloaded`, and what the user may want in full asks `State::waits`,
//! - gives the whole process the priority class "high" in that mode, and before it as soon as our
//!   own threads come late. Threads in background mode stay at the bottom whatever the class is,
//! - keeps our memory in place while the PC runs out of it: see `memory`,
//! - asks the window thread for a sign of life, and says in the log where it hangs: see `hang`.
//!
//! **Priorities.** Always: the window thread, the sampler and the thread that ends programs are at
//! "highest" in the normal class (10 of 31), so that programs of normal priority (8) cannot hold
//! them up. They work for milliseconds at a time. Everything else is normal or background. Not the
//! class "high" all the time: it would lift the database and the rule work above the user's game
//! too. Under a load it is right: a program of class "high" (13) can only be beaten by it, and
//! a thread of normal priority that holds a lock must not wait behind the load.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;

use windows::core::{w, Owned};
use windows::Win32::Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS, FILETIME, HANDLE};
use windows::Win32::System::LibraryLoader::{LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{
    GetActiveProcessorCount, GetCurrentProcess, GetCurrentThread, GetPriorityClass, GetSystemTimes,
    SetPriorityClass, SetThreadPriority, ALL_PROCESSOR_GROUPS, HIGH_PRIORITY_CLASS,
    PROCESS_CREATION_FLAGS, THREAD_PRIORITY_TIME_CRITICAL,
};

use crate::recorder::Shared;
use crate::ui::WM_SETTINGS;

pub mod hang;
pub mod memory;

const MB: u64 = 1 << 20;
const EVERY: Duration = Duration::from_secs(1);
/// Seconds of trouble in a row before the emergency mode, and of calm before it ends.
const ENTER: u32 = 5;
const LEAVE: u32 = 15;

/// What the PC has too little of.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cause {
    Cpu = 1,
    Memory,
    Disk,
}

/// The setting "1": what is known about apps goes on in full while the PC is overloaded.
pub const FULL: &str = "overload_full";

/// Part of `Shared`.
#[derive(Default)]
pub struct State {
    cause: AtomicU8,
    /// `FULL`.
    pub full: AtomicBool,
    /// The sampler counts the threads that wait for a processor.
    pub want_ready: AtomicBool,
    ready: AtomicU32,
    /// Response time of the slowest disk that is busy all the time.
    disk_us: AtomicU64,
    ticks: AtomicU32,
    /// The last sign of life of the window thread.
    pub pulse: AtomicU32,
}

impl State {
    /// `None` unless the PC is overloaded.
    pub fn cause(&self) -> Option<Cause> {
        match self.cause.load(Relaxed) {
            1 => Some(Cause::Cpu),
            2 => Some(Cause::Memory),
            3 => Some(Cause::Disk),
            _ => None,
        }
    }

    pub fn overloaded(&self) -> bool {
        self.cause.load(Relaxed) != 0
    }

    /// The names, icons and signatures of apps, and the writing to the disk, have to wait.
    pub fn waits(&self) -> bool {
        self.overloaded() && !self.full.load(Relaxed)
    }

    pub(crate) fn set(&self, cause: Option<Cause>) {
        self.cause.store(cause.map_or(0, |c| c as u8), Relaxed);
    }

    /// From the sampler, at each tick. `disk_us` is `None` while no disk is busy all the time.
    pub fn sampled(&self, ready: u32, disk_us: Option<u64>) {
        self.ready.store(ready, Relaxed);
        self.disk_us.store(disk_us.unwrap_or(0), Relaxed);
        self.ticks.fetch_add(1, Relaxed);
    }
}

/// What one second looked like.
#[derive(Clone, Copy, Debug)]
struct Seen {
    /// Use of all processors, 0 to 1.
    cpu: f64,
    /// Threads per processor that could run and have to wait.
    ready: f64,
    /// Our own threads came late, although they are ahead of the others.
    late: bool,
    memory: Memory,
    disk_us: u64,
}

#[derive(Clone, Copy, Debug)]
struct Memory {
    total: u64,
    free: u64,
    /// What Windows can still promise to programs. At 0 they fail.
    commit: u64,
}

impl Memory {
    fn now() -> Option<Memory> {
        let mut m = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: the struct knows its size.
        unsafe { GlobalMemoryStatusEx(&mut m) }.ok()?;
        Some(Memory {
            total: m.ullTotalPhys,
            free: m.ullAvailPhys,
            commit: m.ullAvailPageFile,
        })
    }

    /// Less than `times` the amount at which Windows has nothing left to give.
    fn below(&self, times: u64) -> bool {
        self.free.min(self.commit) < (self.total / 25).min(512 * MB) * times
    }
}

impl Seen {
    /// What is wrong. To end what is on (`on`), it has to be clearly better than to begin it.
    fn trouble(&self, on: bool) -> Option<Cause> {
        let (cpu, ready, memory, disk) = match on {
            false => (0.95, 4.0, 1, 500_000),
            true => (0.90, 2.0, 2, 250_000),
        };
        // First, because then the disk and the processors are busy with moving memory too.
        if self.memory.below(memory) {
            Some(Cause::Memory)
        } else if self.cpu >= cpu && (self.ready >= ready || self.late) {
            Some(Cause::Cpu)
        } else if self.disk_us >= disk {
            Some(Cause::Disk)
        } else {
            None
        }
    }
}

/// Turns seconds of trouble into the emergency mode.
#[derive(Default)]
struct Gauge {
    on: Option<Cause>,
    /// Seconds in a row that speak for a change.
    count: u32,
}

impl Gauge {
    fn step(&mut self, seen: &Seen) -> Option<Cause> {
        let now = seen.trouble(self.on.is_some());
        let limit = if now.is_some() { ENTER } else { LEAVE };
        if now == self.on {
            self.count = 0;
        } else {
            self.count += 1;
            if self.count >= limit {
                (self.on, self.count) = (now, 0);
            }
        }
        self.on
    }
}

/// Runs until it is dropped.
pub struct Watch(#[allow(dead_code)] Sender<()>);

/// Starts the thread. Call it on the window thread, once `Shared::ui_hwnd` is set.
pub fn watch(shared: &Arc<Shared>) -> Option<Watch> {
    let mut ui = HANDLE::default();
    // SAFETY: turns the pseudo handle of this thread into one that others can use, owned below.
    let ui = unsafe {
        let me = GetCurrentProcess();
        DuplicateHandle(
            me,
            GetCurrentThread(),
            me,
            &mut ui,
            0,
            false,
            DUPLICATE_SAME_ACCESS,
        )
        .ok()?;
        Owned::new(ui)
    };
    let (tx, stop) = channel();
    let mut round = Round {
        shared: shared.clone(),
        gauge: Gauge::default(),
        hang: hang::Pulse::new(ui),
        times: None,
        ticks: (0, 0),
        spare: 0,
        ahead: 0,
        class: None,
    };
    std::thread::Builder::new()
        .name("steady".into())
        .spawn(move || round.run(&stop))
        .ok()?;
    Some(Watch(tx))
}

/// Loads what the first window without glass would have to read from the disk, except for what other
/// programs always have in memory. About 0.1 MB.
fn load_first() {
    for name in [
        w!("uxtheme.dll"),
        w!("msctf.dll"),
        w!("textshaping.dll"),
        w!("kernel.appcore.dll"),
    ] {
        // SAFETY: only from the system folder. They stay until the end of the program.
        let _ = unsafe { LoadLibraryExW(name, None, LOAD_LIBRARY_SEARCH_SYSTEM32) };
    }
}

struct Round {
    shared: Arc<Shared>,
    gauge: Gauge,
    hang: hang::Pulse,
    /// Idle time and all time of the processors.
    times: Option<(u64, u64)>,
    /// The count of the sampler, and for how many rounds it has been that.
    ticks: (u32, u32),
    /// Rounds for which our memory still stays in place.
    spare: u32,
    /// Rounds for which we still go ahead of everybody.
    ahead: u32,
    /// The priority class to go back to.
    class: Option<PROCESS_CREATION_FLAGS>,
}

impl Round {
    fn run(&mut self, stop: &Receiver<()>) {
        // SAFETY: plain call on the current thread. Failing leaves the priority as it is.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) };
        load_first();
        while stop.recv_timeout(EVERY) == Err(RecvTimeoutError::Timeout) {
            self.once();
        }
        memory::keep(false);
        self.switch(None);
        self.go_ahead(false);
    }

    fn once(&mut self) {
        let cpu = self.cpu();
        let missed = self.hang.round(&self.shared, cpu);
        let state = &self.shared.steady;
        state.want_ready.store(cpu >= 0.90, Relaxed);
        let ticks = state.ticks.load(Relaxed);
        self.ticks = match ticks == self.ticks.0 {
            true => (ticks, self.ticks.1 + 1),
            false => (ticks, 0),
        };
        let Some(memory) = Memory::now() else {
            return;
        };
        // SAFETY: plain call.
        let cores = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) }.max(1);
        let seen = Seen {
            cpu,
            ready: f64::from(state.ready.load(Relaxed)) / f64::from(cores),
            late: missed > 0 || self.ticks.1 > 2,
            memory,
            disk_us: state.disk_us.load(Relaxed),
        };
        // Early, while there is still something to be had.
        if memory.below(3) {
            self.spare = LEAVE;
        } else {
            self.spare = self.spare.saturating_sub(1);
        }
        memory::keep(self.spare > 0);
        let cause = self.gauge.step(&seen);
        // Being late is enough for this: who presses the shortcut now should not wait until it is
        // sure that the PC is overloaded.
        if cause.is_some() || seen.late && cpu >= 0.95 {
            self.ahead = LEAVE;
        } else {
            self.ahead = self.ahead.saturating_sub(1);
        }
        self.go_ahead(self.ahead > 0);
        self.switch(cause);
    }

    fn cpu(&mut self) -> f64 {
        let mut t = [FILETIME::default(); 3];
        let [idle, kernel, user] = &mut t;
        // SAFETY: three pointers to locals.
        if unsafe { GetSystemTimes(Some(idle), Some(kernel), Some(user)) }.is_err() {
            return 0.0;
        }
        let [idle, kernel, user] =
            t.map(|t| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime));
        // The time of the kernel has the idle time in it.
        let now = (idle, kernel + user);
        let Some(last) = self.times.replace(now) else {
            return 0.0;
        };
        let (idle, all) = (now.0.wrapping_sub(last.0), now.1.wrapping_sub(last.1));
        1.0 - idle as f64 / all.max(1) as f64
    }

    fn switch(&mut self, cause: Option<Cause>) {
        if self.shared.steady.cause() != cause {
            self.shared.steady.set(cause);
            self.shared.post(WM_SETTINGS); // the window looks different now
        }
    }

    /// Lifts the whole process above programs of the class "high", or puts it back.
    fn go_ahead(&mut self, on: bool) {
        // SAFETY: plain calls on our own process.
        unsafe {
            let me = GetCurrentProcess();
            match self.class {
                None if on => {
                    self.class = Some(PROCESS_CREATION_FLAGS(GetPriorityClass(me)));
                    let _ = SetPriorityClass(me, HIGH_PRIORITY_CLASS);
                }
                Some(before) if !on => {
                    let _ = SetPriorityClass(me, before);
                    self.class = None;
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
