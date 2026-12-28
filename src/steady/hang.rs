//! Notices when the window thread does not answer, and writes to the log where it hangs.

use std::fmt::Write as _;
use std::sync::atomic::Ordering::Relaxed;

use windows::core::Owned;
use windows::Win32::Foundation::{FILETIME, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::System::Diagnostics::Debug::{
    GetThreadContext, ReadProcessMemory, RtlLookupFunctionEntry, RtlVirtualUnwind, CONTEXT,
    CONTEXT_FULL_AMD64, UNW_FLAG_NHANDLER,
};
use windows::Win32::System::Memory::{VirtualQuery, MEMORY_BASIC_INFORMATION};
use windows::Win32::System::ProcessStatus::K32GetMappedFileNameW;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetThreadTimes, ResumeThread, SuspendThread,
};
use windows::Win32::System::IO::CancelSynchronousIo;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::app;
use crate::recorder::Shared;
use crate::ui::WM_PULSE;

/// Rounds without an answer, which are seconds, until there is a line in the log.
const TELL: u32 = 3;
/// Until what it waits for on a disk is given up. That comes back as an error, which every read has
/// to deal with anyway.
const CANCEL: u32 = 6;
/// Until the program starts again, if the thread has not run at all since `CANCEL`.
const RESTART: u32 = 30;

pub struct Pulse {
    ui: Owned<HANDLE>,
    asked: u32,
    /// Rounds since then.
    missed: u32,
    /// Processor time the thread had used at `CANCEL`.
    used: u64,
}

// SAFETY: a thread handle is a number valid in every thread of the process.
unsafe impl Send for Pulse {}

#[derive(PartialEq, Debug)]
enum Do {
    Nothing,
    Tell,
    Cancel,
    Restart,
}

/// What to do in the round `missed`. `ran`: the thread has used processor time since `CANCEL`. Then
/// it is slow and not stuck, and a new start would make everything worse.
fn next(missed: u32, ran: bool) -> Do {
    match missed {
        TELL => Do::Tell,
        CANCEL => Do::Cancel,
        RESTART if !ran => Do::Restart,
        _ => Do::Nothing,
    }
}

impl Pulse {
    pub fn new(ui: Owned<HANDLE>) -> Pulse {
        Pulse {
            ui,
            asked: 0,
            missed: 0,
            used: 0,
        }
    }

    /// Once a second. Returns how many rounds the window thread has not answered. Counted in rounds
    /// and not by the clock, so a sleep of the PC is no hang.
    pub fn round(&mut self, shared: &Shared, cpu: f64) -> u32 {
        let hwnd = shared.ui_hwnd.load(Relaxed);
        let answered = shared.steady.pulse.load(Relaxed);
        if hwnd == 0 || answered == self.asked {
            self.missed = 0;
            self.asked = answered.wrapping_add(1);
            let n = WPARAM(self.asked as usize);
            let hwnd = Some(HWND(hwnd as _)).filter(|h| !h.is_invalid());
            // SAFETY: posting to a window that is gone fails and does nothing else.
            let sent = hwnd
                .is_some_and(|h| unsafe { PostMessageW(Some(h), WM_PULSE, n, LPARAM(0)) }.is_ok());
            if !sent {
                self.asked = answered;
            }
            return 0;
        }
        self.missed += 1;
        match next(self.missed, self.used() != self.used) {
            Do::Nothing => {}
            Do::Tell => {
                let mut line = format!("no answer for {TELL} s, processors {:.0}%:", cpu * 100.0); // lang: no
                for at in stack(*self.ui) {
                    let _ = write!(line, " {}", place(at));
                }
                app::log_hang(&line);
            }
            Do::Cancel => {
                self.used = self.used();
                // SAFETY: plain call. Without such a wait it fails and changes nothing.
                let _ = unsafe { CancelSynchronousIo(*self.ui) };
            }
            Do::Restart => app::leave_hang(),
        }
        self.missed
    }

    fn used(&self) -> u64 {
        let mut t = [FILETIME::default(); 4];
        let [a, b, kernel, user] = &mut t;
        // SAFETY: four pointers to locals.
        let _ = unsafe { GetThreadTimes(*self.ui, a, b, kernel, user) };
        let ticks = |f: FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
        ticks(t[2]) + ticks(t[3])
    }
}

/// Most of a stack that is looked at, and room behind it for a frame that goes past its end.
const COPY: usize = 256 << 10;
const ROOM: usize = 64 << 10;
const FRAMES: usize = 24;

#[repr(C, align(16))]
struct Aligned(CONTEXT);

/// Return addresses of another thread of ours, the innermost first.
///
/// The thread is stopped only while its stack is copied, and nothing is called meanwhile that could
/// need a lock it holds: only system calls. The copy is what is walked then.
fn stack(thread: HANDLE) -> Vec<usize> {
    let mut out = Vec::with_capacity(FRAMES);
    let mut copy = vec![0u64; (COPY + ROOM) / 8];
    let mut ctx = Aligned(CONTEXT {
        ContextFlags: CONTEXT_FULL_AMD64,
        ..Default::default()
    });
    let c = &mut ctx.0;
    let mut len = 0;
    // SAFETY: the pointers are to locals; the stack is read through Windows and only as far as it
    // goes. The thread runs again whatever happens in between.
    unsafe {
        if SuspendThread(thread) == u32::MAX {
            return out;
        }
        if GetThreadContext(thread, c).is_ok() {
            let mut r = MEMORY_BASIC_INFORMATION::default();
            if VirtualQuery(Some(c.Rsp as _), &mut r, size_of_val(&r)) != 0 {
                let all = (r.BaseAddress as usize + r.RegionSize).saturating_sub(c.Rsp as usize);
                let n = all.min(COPY);
                let into = copy.as_mut_ptr().cast();
                if ReadProcessMemory(GetCurrentProcess(), c.Rsp as _, into, n, None).is_ok() {
                    len = n as u64;
                }
            }
        }
        ResumeThread(thread);
    }
    // Everything that points into the stack is moved to the same place in the copy.
    let (from, to) = (c.Rsp, copy.as_ptr() as u64);
    let shift = |c: &mut CONTEXT| {
        for reg in [
            &mut c.Rsp, &mut c.Rbp, &mut c.Rbx, &mut c.Rsi, &mut c.Rdi, &mut c.R12, &mut c.R13,
            &mut c.R14, &mut c.R15,
        ] {
            if (from..from + len).contains(reg) {
                *reg = *reg - from + to;
            }
        }
    };
    shift(c);
    while out.len() < FRAMES && c.Rip != 0 && (to..to + len).contains(&c.Rsp) {
        out.push(c.Rip as usize);
        let mut base = 0;
        // SAFETY: the stack pointer lies in the copy, with `ROOM` behind it, and code is only read.
        unsafe {
            let entry = RtlLookupFunctionEntry(c.Rip, &mut base, None);
            if entry.is_null() {
                c.Rip = *(c.Rsp as *const u64);
                c.Rsp += 8;
            } else {
                let (mut data, mut frame) = (std::ptr::null_mut(), 0);
                RtlVirtualUnwind(
                    UNW_FLAG_NHANDLER,
                    base,
                    c.Rip,
                    entry,
                    c,
                    &mut data,
                    &mut frame,
                    None,
                );
            }
        }
        shift(c);
    }
    out
}

/// `win32u.dll+1534`: an offset, since programs lie elsewhere in memory after each start. Asks the
/// kernel, not the loader, whose lock may be what the thread hangs on.
fn place(at: usize) -> String {
    let mut r = MEMORY_BASIC_INFORMATION::default();
    let mut name = [0u16; 512];
    // SAFETY: the pointers are to locals of the sizes that are passed.
    let n = unsafe {
        VirtualQuery(Some(at as _), &mut r, size_of_val(&r));
        K32GetMappedFileNameW(GetCurrentProcess(), at as _, &mut name)
    } as usize;
    let name = String::from_utf16_lossy(&name[..n.min(name.len())]);
    let file = name.rsplit('\\').next().unwrap_or_default();
    format!("{file}+{:x}", at - r.AllocationBase as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn a_hang_is_told_then_helped_then_ended() {
        let all: Vec<_> = (1..60).map(|n| (n, next(n, false))).collect();
        let did: Vec<_> = all.iter().filter(|d| d.1 != Do::Nothing).collect();
        assert_eq!(
            did,
            [
                &(TELL, Do::Tell),
                &(CANCEL, Do::Cancel),
                &(RESTART, Do::Restart)
            ]
        );
        // Slow is not stuck.
        assert_eq!(next(RESTART, true), Do::Nothing);
    }

    #[inline(never)]
    fn waits_here(rx: &std::sync::mpsc::Receiver<()>) {
        let _ = std::hint::black_box(rx.recv());
    }

    #[test]
    fn the_stack_of_a_waiting_thread_is_found() {
        use std::os::windows::io::AsRawHandle;
        let (tx, rx) = channel();
        let thread = std::thread::spawn(move || waits_here(&rx));
        std::thread::sleep(Duration::from_millis(100));
        let places: Vec<_> = stack(HANDLE(thread.as_raw_handle()))
            .into_iter()
            .map(place)
            .collect();
        assert!(places[0].starts_with("ntdll.dll+"), "{places:?}");
        // It goes on to where every thread begins.
        let has = |name: &str| places.iter().any(|p| p.to_lowercase().starts_with(name));
        assert!(has("taskcontrol") && has("kernel32.dll+"), "{places:?}");
        tx.send(()).unwrap();
        thread.join().unwrap(); // it runs again
    }

    #[test]
    fn an_answer_ends_the_count() {
        let shared: Arc<Shared> = Shared::new(None);
        let mut p = Pulse::new(Owned::default());
        assert_eq!(p.round(&shared, 0.0), 0, "no window, no question");
        shared.ui_hwnd.store(1, Relaxed); // no such window, so the question is not counted
        assert_eq!(p.round(&shared, 0.0), 0);
        p.asked = 7;
        assert_eq!([p.round(&shared, 0.0), p.round(&shared, 0.0)], [1, 2]);
        shared.steady.pulse.store(7, Relaxed);
        assert_eq!(p.round(&shared, 0.0), 0);
    }
}
