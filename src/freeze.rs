//! What an app that does not respond is waiting for.
//!
//! Windows follows windows, mutexes, critical sections, COM and waits for processes and threads,
//! not events, semaphores or the newer locks. So "Unknown" is a common and normal answer.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::OnceLock;

use windows::core::{s, w, BOOL};
use windows::Win32::Foundation::{ERROR_MORE_DATA, HWND, LPARAM, TRUE};
use windows::Win32::System::Diagnostics::Debug::*;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, IsHungAppWindow,
};

use crate::recorder::{lock, Shared};

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Answer {
    Waits { on: Who, how: How, circle: bool },
    Busy,
    Unknown,
    Answers,
    Gone,
    Failed(String),
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Who {
    pub pid: u32,
    pub app: Option<u32>,
    pub name: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum How {
    Window,
    Lock,
    Call,
    Com,
    Process,
    Thread,
    Network,
    File,
}

/// One link of a wait chain: a thread, or what it waits for.
#[derive(Clone, Copy, Debug)]
struct Node {
    kind: WCT_OBJECT_TYPE,
    blocked: bool,
    /// 0 but for a thread.
    pid: u32,
    tid: u32,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Read {
    Waits { pid: u32, how: How, circle: bool },
    Busy,
    Unknown,
}

/// A chain begins with the thread that was asked about, and then takes turns: what it waits for,
/// the thread that has that, and so on. The last thread is what is waited for.
fn read(chain: &[Node], circle: bool) -> Read {
    let Some(first) = chain.first() else {
        return Read::Unknown;
    };
    if !first.blocked {
        return match first.kind == WctThreadType {
            true => Read::Busy,
            false => Read::Unknown,
        };
    }
    let threads = || {
        let all = chain.iter().enumerate().skip(1);
        all.filter(|(_, n)| n.kind == WctThreadType && n.pid != 0)
    };
    // A circle ends where it began: what is told is the last one that is somebody else.
    let other = threads().rfind(|(_, n)| n.pid != first.pid);
    let other = other.or_else(|| threads().rfind(|(_, n)| n.tid != first.tid));
    let end = if circle { other } else { threads().next_back() };
    let Some((at, last)) = end else {
        return Read::Unknown;
    };
    let how = match chain[at - 1].kind {
        k if k == WctSendMessageType => How::Window,
        k if k == WctMutexType || k == WctCriticalSectionType => How::Lock,
        k if k == WctAlpcType => How::Call,
        k if k == WctComType || k == WctComActivationType => How::Com,
        k if k == WctProcessWaitType => How::Process,
        k if k == WctSocketIoType => How::Network,
        k if k == WctSmbIoType => How::File,
        _ => How::Thread,
    };
    Read::Waits {
        pid: last.pid,
        how,
        circle,
    }
}

/// The threads of these processes that own a window that hangs. Sends no message.
fn hung_threads(pids: &[u32]) -> Vec<u32> {
    struct Found<'a> {
        pids: &'a [u32],
        threads: Vec<u32>,
    }
    unsafe extern "system" fn each(hwnd: HWND, list: LPARAM) -> BOOL {
        // SAFETY: `list` is the `Found` below, alive for the whole `EnumWindows` call.
        unsafe {
            let found = &mut *(list.0 as *mut Found);
            let mut pid = 0;
            let tid = GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if found.pids.contains(&pid) && IsHungAppWindow(hwnd).as_bool() {
                found.threads.push(tid);
            }
        }
        TRUE
    }
    let mut found = Found {
        pids,
        threads: Vec::new(),
    };
    // SAFETY: the callback runs only during this call, on this thread.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&raw mut found as isize)) };
    found.threads.sort_unstable();
    found.threads.dedup();
    found.threads
}

/// Lets Windows follow COM calls. Without the two functions it goes on without.
fn register_com() {
    static DONE: OnceLock<()> = OnceLock::new();
    DONE.get_or_init(|| {
        type Raw = unsafe extern "system" fn() -> isize;
        // SAFETY: ole32 stays loaded, and these are the types of the two functions, which Windows
        // documents for exactly this use.
        unsafe {
            let Ok(ole) = LoadLibraryW(w!("ole32.dll")) else {
                return;
            };
            let call = GetProcAddress(ole, s!("CoGetCallState"));
            let activation = GetProcAddress(ole, s!("CoGetActivationState"));
            if let (Some(call), Some(activation)) = (call, activation) {
                RegisterWaitChainCOMCallback(
                    std::mem::transmute::<Raw, PCOGETCALLSTATE>(call),
                    std::mem::transmute::<Raw, PCOGETACTIVATIONSTATE>(activation),
                );
            }
        }
    });
}

/// A session for wait chains, which is closed when it is dropped.
struct Session(*mut c_void);

impl Session {
    fn open() -> Option<Session> {
        register_com();
        // SAFETY: without a callback it is synchronous.
        let h =
            unsafe { OpenThreadWaitChainSession(OPEN_THREAD_WAIT_CHAIN_SESSION_FLAGS(0), None) };
        (!h.is_null()).then_some(Session(h))
    }

    /// The chain of a thread, and whether it is a circle. Empty where Windows does not tell.
    fn chain(&self, tid: u32) -> (Vec<Node>, bool) {
        let mut nodes = [WAITCHAIN_NODE_INFO::default(); WCT_MAX_NODE_COUNT as usize];
        let (mut count, mut circle) = (WCT_MAX_NODE_COUNT, BOOL(0));
        let flags = WAIT_CHAIN_THREAD_OPTIONS(
            WCT_OUT_OF_PROC_FLAG.0 | WCT_OUT_OF_PROC_CS_FLAG.0 | WCT_OUT_OF_PROC_COM_FLAG.0,
        );
        // SAFETY: the session is open, and there is room for `count` nodes.
        let got = unsafe {
            GetThreadWaitChain(
                self.0,
                None,
                flags,
                tid,
                &mut count,
                nodes.as_mut_ptr(),
                &mut circle,
            )
        };
        if got.is_err_and(|e| e.code() != ERROR_MORE_DATA.to_hresult()) {
            return (Vec::new(), false);
        }
        let node = |n: &WAITCHAIN_NODE_INFO| {
            let thread = n.ObjectType == WctThreadType;
            // SAFETY: a thread node has this arm of the union, and all its fields are numbers.
            let (pid, tid) = match thread {
                true => unsafe {
                    let t = n.Anonymous.ThreadObject;
                    (t.ProcessId, t.ThreadId)
                },
                false => (0, 0),
            };
            Node {
                kind: n.ObjectType,
                // For a thread that only its process is known of, there is no wait to see.
                blocked: n.ObjectStatus == WctStatusBlocked,
                pid,
                tid,
            }
        };
        // More than there is room for may be counted.
        let shown = nodes.iter().take(count as usize);
        (shown.map(node).collect(), circle.as_bool())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: it is open, and closed only here.
        unsafe { CloseThreadWaitChainSession(self.0) };
    }
}

/// The most telling of the chains: a circle, then another program, then itself, then busy.
fn best(all: impl Iterator<Item = Read>, own: &[u32]) -> Read {
    let rank = |r: &Read| match r {
        Read::Waits { circle: true, .. } => 4,
        Read::Waits { pid, .. } if !own.contains(pid) => 3,
        Read::Waits { .. } => 2,
        Read::Busy => 1,
        Read::Unknown => 0,
    };
    all.fold(
        Read::Unknown,
        |a, b| if rank(&b) > rank(&a) { b } else { a },
    )
}

fn ask(shared: &Shared, app: u32) -> Answer {
    let own: Vec<u32> = {
        let live = lock(&shared.live);
        let mine = live.procs.iter().filter(|p| *p.1 == app);
        mine.map(|p| p.0.pid).collect()
    };
    if own.is_empty() {
        return Answer::Gone;
    }
    let mut hung = lock(&shared.alerts.hung).clone();
    hung.retain(|pid| own.contains(pid));
    let threads = hung_threads(&hung);
    if threads.is_empty() {
        return Answer::Answers;
    }
    let Some(session) = Session::open() else {
        return Answer::Unknown;
    };
    // A few are enough: an app has one window that matters, seldom more.
    let chains = threads.iter().take(8).map(|tid| {
        let (chain, circle) = session.chain(*tid);
        read(&chain, circle)
    });
    match best(chains, &own) {
        Read::Busy => Answer::Busy,
        Read::Unknown => Answer::Unknown,
        Read::Waits { pid, how, circle } => {
            let on = who(shared, pid);
            Answer::Waits { on, how, circle }
        }
    }
}

fn who(shared: &Shared, pid: u32) -> Who {
    let app = {
        let live = lock(&shared.live);
        live.procs.iter().find(|p| p.0.pid == pid).map(|p| *p.1)
    };
    let name = app.and_then(|a| lock(&shared.apps).meta(a).map(|m| m.name.clone()));
    let name = name.filter(|n| !n.is_empty());
    Who {
        pid,
        app,
        name: name.unwrap_or_else(|| t!("another program").into()),
    }
}

/// Blocks: only through `Shared::work`.
pub fn look(shared: &Shared, app: u32) -> Answer {
    // A look that never returns keeps its thread. There is never a second one beside it.
    static OUT: AtomicBool = AtomicBool::new(false);
    if OUT.swap(true, SeqCst) {
        return Answer::Failed(t!("Windows has not answered the question before this one.").into());
    }
    let answer = ask(shared, app);
    OUT.store(false, SeqCst);
    answer
}

#[cfg(test)]
mod tests;
