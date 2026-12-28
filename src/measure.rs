//! What this program costs, thread by thread, told by itself: `--measure`. An elevated copy cannot
//! be watched from a normal one.

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThreadId, GetThreadDescription, GetThreadId,
};
use windows::Win32::System::WindowsProgramming::QueryThreadCycleTime;

use crate::recorder::Shared;

/// Frames the window has drawn.
pub(crate) static FRAMES: AtomicU32 = AtomicU32::new(0);

#[link(name = "ntdll")]
extern "system" {
    fn NtGetNextThread(
        process: HANDLE,
        thread: HANDLE,
        access: u32,
        attributes: u32,
        flags: u32,
        next: *mut HANDLE,
    ) -> i32;
}

/// Thread ID to its name and the cycles it has used so far.
type Threads = BTreeMap<u32, (String, u64)>;

fn threads(main: u32) -> Threads {
    const QUERY_LIMITED_INFORMATION: u32 = 0x800;
    let mut all = Threads::new();
    let mut thread = HANDLE::default();
    loop {
        let mut next = HANDLE::default();
        // SAFETY: `next` outlives the call. Each handle is closed below, after it was passed on.
        let status = unsafe {
            NtGetNextThread(
                GetCurrentProcess(),
                thread,
                QUERY_LIMITED_INFORMATION,
                0,
                0,
                &mut next,
            )
        };
        if !thread.is_invalid() {
            // SAFETY: our handle, not used again.
            let _ = unsafe { CloseHandle(thread) };
        }
        if status < 0 {
            return all;
        }
        thread = next;
        let (mut cycles, mut name) = (0, String::new());
        // SAFETY: `thread` is open; the string is freed once, and `cycles` outlives the call.
        unsafe {
            let id = GetThreadId(thread);
            if let Ok(text) = GetThreadDescription(thread) {
                name = text.to_string().unwrap_or_default();
                LocalFree(Some(HLOCAL(text.0.cast())));
            }
            if id == main {
                name = "window".into();
            } else if name.is_empty() {
                name = "unnamed".into();
            }
            if QueryThreadCycleTime(thread, &mut cycles).is_ok() {
                all.insert(id, (name, cycles));
            }
        }
    }
}

/// Private bytes and private working set.
fn memory() -> (usize, usize) {
    let mut c = PROCESS_MEMORY_COUNTERS_EX2::default();
    let size = size_of_val(&c) as u32;
    let to = (&raw mut c).cast::<PROCESS_MEMORY_COUNTERS>();
    // SAFETY: `c` outlives the call and `size` is its size.
    let _ = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), to, size) };
    (c.PrivateUsage, c.PrivateWorkingSetSize)
}

fn cycles_now() -> u64 {
    // SAFETY: the counter Windows counts thread cycles with, on every x64 PC it runs on.
    unsafe { std::arch::x86_64::_rdtsc() }
}

/// The CPU time of one period.
pub(crate) struct Meter {
    main: u32,
    at: Instant,
    cycles: u64,
    frames: u32,
    before: Threads,
}

impl Meter {
    /// `main` is the window's thread, which has no name of its own.
    pub(crate) fn new(main: u32) -> Meter {
        Meter {
            main,
            at: Instant::now(),
            cycles: cycles_now(),
            frames: FRAMES.load(Relaxed),
            before: threads(main),
        }
    }

    /// One line about the time since the last call, or since `new`.
    pub(crate) fn line(&mut self) -> String {
        let (now, cycles, frames) = (threads(self.main), cycles_now(), FRAMES.load(Relaxed));
        let secs = self.at.elapsed().as_secs_f64();
        // Cycles of one millisecond, by the same counter.
        let ms = (cycles - self.cycles) as f64 / (secs * 1000.0);
        let mut by_name = BTreeMap::<&str, f64>::new();
        // A thread that ended inside the period is not counted.
        for (id, (name, used)) in &now {
            let was = self.before.get(id).map_or(0, |t| t.1);
            *by_name.entry(name).or_default() += used.saturating_sub(was) as f64 / ms / secs;
        }
        let total: f64 = by_name.values().sum();
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        let (private, private_ws) = memory();
        let mut line = format!(
            // lang: no
            "{total:.1} ms/s = {:.2}% of the PC, {:.1} MB private, {:.1} MB private working set, {:.1} frames/s;",
            total / 10.0 / cores as f64,
            private as f64 / 1048576.0,
            private_ws as f64 / 1048576.0,
            f64::from(frames.wrapping_sub(self.frames)) / secs,
        );
        for (name, ms) in &by_name {
            line += &format!(" {name} {ms:.1},");
        }
        line.pop();
        (self.at, self.cycles, self.frames, self.before) = (Instant::now(), cycles, frames, now);
        line
    }
}

const PERIOD: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 });

/// Appends a line to `path` every 10 s for 5 minutes, from a thread of its own. Call it from the
/// thread that will run the window.
pub(crate) fn log(shared: Arc<Shared>, path: std::path::PathBuf) {
    // SAFETY: plain call.
    let main = unsafe { GetCurrentThreadId() };
    let run = move || {
        let mut meter = Meter::new(main);
        for n in 1..=30 {
            // The folder is ours only until then.
            if shared.wait_stop(PERIOD) {
                return;
            }
            let line = meter.line();
            let file = std::fs::File::options()
                .create(true)
                .append(true)
                .open(&path);
            let _ = file.and_then(|mut f| writeln!(f, "{:>3} s: {line}", n * PERIOD.as_secs()));
        }
    };
    let _ = std::thread::Builder::new()
        .name("measure".into())
        .spawn(run);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The next copy in this process has a thread of its own, and perhaps another folder.
    #[test]
    fn the_log_ends_with_the_recorder() {
        let dir = crate::recorder::test_dir("measure");
        let shared = Shared::new(Some(dir.clone()));
        let path = dir.join("measure.log");
        log(shared.clone(), path.clone());
        let begun = Instant::now();
        while !path.exists() {
            assert!(begun.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(20));
        }
        shared.end();
        std::thread::sleep(PERIOD / 4); // a line that was just being written
        std::fs::remove_file(&path).unwrap();
        std::thread::sleep(PERIOD * 2);
        assert!(!path.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn names_the_busy_thread() {
        let mut meter = Meter::new(0);
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let busy = std::thread::Builder::new()
            .name("busy".into())
            .spawn(move || while rx.try_recv().is_err() {})
            .unwrap();
        std::thread::sleep(Duration::from_millis(200));
        let line = meter.line();
        tx.send(()).unwrap();
        busy.join().unwrap();
        let ms = line
            .split(" busy ")
            .nth(1)
            .and_then(|s| s.split(',').next());
        let ms: f64 = ms.expect(&line).parse().unwrap();
        assert!(ms > 100.0, "{line}");
    }
}
