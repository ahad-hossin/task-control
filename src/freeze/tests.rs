use std::os::windows::process::CommandExt;
use std::process::{Child, Command};
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WPARAM};
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentThreadId, ReleaseMutex, WaitForSingleObject, CREATE_NO_WINDOW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DispatchMessageW, FindWindowW, PeekMessageW, SendMessageTimeoutW, MSG,
    PM_REMOVE, SMTO_NORMAL, WINDOW_EX_STYLE, WM_APP, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

use super::*;
use crate::model::ProcKey;

fn thread(pid: u32, tid: u32, blocked: bool) -> Node {
    Node {
        kind: WctThreadType,
        blocked,
        pid,
        tid,
    }
}

fn object(kind: WCT_OBJECT_TYPE) -> Node {
    Node {
        kind,
        blocked: false,
        pid: 0,
        tid: 0,
    }
}

#[test]
fn chains_are_read_to_their_end() {
    let waits = |pid, how, circle| Read::Waits { pid, how, circle };
    assert_eq!(read(&[], false), Read::Unknown);
    assert_eq!(read(&[thread(1, 10, false)], false), Read::Busy);
    assert_eq!(read(&[thread(1, 10, true)], false), Read::Unknown);
    // The end is something without an owner.
    let socket = [thread(1, 10, true), object(WctSocketIoType)];
    assert_eq!(read(&socket, false), Read::Unknown);
    let other = [
        thread(1, 10, true),
        object(WctSendMessageType),
        thread(2, 20, false),
    ];
    assert_eq!(read(&other, false), waits(2, How::Window, false));
    let own = [
        thread(1, 10, true),
        object(WctCriticalSectionType),
        thread(1, 11, true),
        object(WctMutexType),
        thread(1, 12, false),
    ];
    assert_eq!(read(&own, false), waits(1, How::Lock, false));
    let circle = [
        thread(1, 10, true),
        object(WctMutexType),
        thread(2, 20, true),
        object(WctMutexType),
        thread(1, 10, true),
    ];
    assert_eq!(read(&circle, true), waits(2, How::Lock, true));
    // As many nodes as Windows gives.
    let long: Vec<Node> = (0..16)
        .map(|i| match i % 2 {
            0 => thread(i + 1, i + 100, true),
            _ => object(WctAlpcType),
        })
        .collect();
    assert_eq!(read(&long, false), waits(15, How::Call, false));
    let all = [
        Read::Busy,
        waits(1, How::Lock, false),
        waits(2, How::Com, false),
    ];
    assert_eq!(best(all.into_iter(), &[1]), all[2]);
    assert_eq!(best([].into_iter(), &[1]), Read::Unknown);
}

fn mutex(name: Option<&str>, mine: bool) -> HANDLE {
    let name = name.map(HSTRING::from);
    let name = name
        .as_ref()
        .map_or_else(Default::default, |n| windows::core::PCWSTR(n.as_ptr()));
    // SAFETY: the name outlives the call.
    unsafe { CreateMutexW(None, mine, name) }.unwrap()
}

/// Waits long enough to be looked at, and never for ever.
fn take(h: HANDLE) {
    // SAFETY: the handle is open.
    unsafe { WaitForSingleObject(h, 8000) };
}

/// Asks until the answer is `want`, for at most 6 s.
fn until(tid: u32, want: impl Fn(Read) -> bool) -> Read {
    let session = Session::open().unwrap();
    let from = Instant::now();
    loop {
        let (chain, circle) = session.chain(tid);
        let got = read(&chain, circle);
        if want(got) || from.elapsed() > Duration::from_secs(6) {
            return got;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn windows_tells_who_has_a_lock() {
    let held = mutex(None, true);
    let raw = held.0 as isize;
    let (tx, rx) = channel();
    let waiter = std::thread::spawn(move || {
        // SAFETY: a plain question.
        tx.send(unsafe { GetCurrentThreadId() }).unwrap();
        let held = HANDLE(raw as *mut _);
        take(held);
        // SAFETY: it is this thread's now.
        unsafe { ReleaseMutex(held) }.unwrap();
    });
    let got = until(rx.recv().unwrap(), |r| matches!(r, Read::Waits { .. }));
    let want = Read::Waits {
        pid: std::process::id(),
        how: How::Lock,
        circle: false,
    };
    assert_eq!(got, want);
    // SAFETY: this thread has it.
    unsafe { ReleaseMutex(held) }.unwrap();
    waiter.join().unwrap();
    // SAFETY: nobody uses it any more.
    unsafe { CloseHandle(held) }.unwrap();
}

#[test]
fn an_app_without_processes_is_gone_and_one_without_hung_windows_answers() {
    let shared = Shared::new(None);
    assert_eq!(look(&shared, 1), Answer::Gone);
    let key = ProcKey {
        pid: std::process::id(),
        start: 1,
    };
    lock(&shared.live).procs.insert(key, 1);
    assert_eq!(look(&shared, 1), Answer::Answers);
}

// --- Programs that hang, only on the hidden desktop or a build machine. ---

/// Ends what was started when the test is over, also when it fails.
struct Kid(Child);

impl Drop for Kid {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(what: &str, tag: &str) -> Kid {
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["freeze::tests::child", "--exact", "--ignored"])
        .env("TC_HANG", format!("{what}|{tag}"))
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()
        .unwrap();
    Kid(child)
}

fn window(name: &str) -> HWND {
    // SAFETY: a window of a class of Windows, with a name that outlives the call.
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            &HSTRING::from(name),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            0,
            0,
            200,
            100,
            None,
            None,
            None,
            None,
        )
    }
    .unwrap()
}

fn find(name: &str) -> HWND {
    loop {
        // SAFETY: the name outlives the call.
        if let Ok(w) = unsafe { FindWindowW(None, &HSTRING::from(name)) } {
            return w;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn pump() {
    let mut msg = MSG::default();
    // SAFETY: the message outlives the calls.
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&msg);
        }
    }
}

/// What the other programs of these tests do. Every one of them ends by itself.
#[test]
#[ignore = "started by the tests that need programs that hang"]
fn child() {
    let Ok(what) = std::env::var("TC_HANG") else {
        return;
    };
    let (what, tag) = what.split_once('|').unwrap();
    let still = Duration::from_secs(20);
    match what {
        // A window that takes no message.
        "deaf" => {
            window(&format!("deaf {tag}"));
            std::thread::sleep(still);
        }
        // A window whose program waits for the one above.
        "asker" => {
            window(&format!("asker {tag}"));
            let deaf = find(&format!("deaf {tag}"));
            pump();
            // SAFETY: a message without pointers, with a time limit.
            unsafe {
                SendMessageTimeoutW(
                    deaf,
                    WM_APP,
                    WPARAM(0),
                    LPARAM(0),
                    SMTO_NORMAL,
                    20_000,
                    None,
                )
            };
        }
        // Two programs that each have the lock the other wants, and a window each.
        "one" | "two" => {
            let other = if what == "one" { "two" } else { "one" };
            let mine = mutex(Some(&format!("tc-{what}-{tag}")), true);
            window(&format!("{what} {tag}"));
            find(&format!("{other} {tag}"));
            // Only now does the other one have it: who creates it first owns it.
            let theirs = mutex(Some(&format!("tc-{other}-{tag}")), false);
            pump();
            take(theirs);
            take(mine);
        }
        _ => {}
    }
}

/// The answer about the program `asker`, once Windows says that its window hangs.
fn about(asker: &Kid, others: &[(&Kid, u32)]) -> Answer {
    let shared: Arc<Shared> = Shared::new(None);
    let pid = asker.0.id();
    let mut live = lock(&shared.live);
    live.procs.insert(ProcKey { pid, start: 1 }, 1);
    for (kid, app) in others {
        let key = ProcKey {
            pid: kid.0.id(),
            start: 1,
        };
        live.procs.insert(key, *app);
    }
    drop(live);
    lock(&shared.alerts.hung).push(pid);
    // Windows says after 5 s that a window hangs.
    std::thread::sleep(Duration::from_secs(7));
    let from = Instant::now();
    let answer = look(&shared, 1);
    assert!(from.elapsed() < Duration::from_secs(5), "{answer:?}");
    answer
}

#[test]
#[ignore = "needs admin"]
fn admin_chain_names_the_other_program() {
    let tag = std::process::id().to_string() + "w";
    let deaf = start("deaf", &tag);
    let asker = start("asker", &tag);
    match about(&asker, &[(&deaf, 2)]) {
        Answer::Waits { on, how, circle } => {
            assert_eq!((on.pid, on.app), (deaf.0.id(), Some(2)));
            assert_eq!((how, circle), (How::Window, false));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
#[ignore = "needs admin"]
fn admin_chain_of_a_circle() {
    let tag = std::process::id().to_string() + "c";
    let one = start("one", &tag);
    let two = start("two", &tag);
    match about(&one, &[(&two, 2)]) {
        Answer::Waits { on, how, circle } => {
            assert_eq!((on.pid, how, circle), (two.0.id(), How::Lock, true));
        }
        other => panic!("{other:?}"),
    }
}
