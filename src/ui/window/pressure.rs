//! How long the window takes while other programs use up the processors. Everything runs on two of
//! them, so the rest of the PC notices nothing.

use std::sync::mpsc::Sender;
use std::thread::sleep;

use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, SetPriorityClass, SetThreadPriority, HIGH_PRIORITY_CLASS,
    NORMAL_PRIORITY_CLASS, THREAD_PRIORITY_NORMAL, THREAD_PRIORITY_TIME_CRITICAL,
};

use super::*;
use crate::sample::go_first;
use crate::steady::tests::{two_processors, Load};
use crate::steady::Cause;
use crate::ui::gallery::desk;
use crate::ui::gfx::testutil::pump;

/// Posts what `next` says, at a time that no load delays, and tells when it was.
fn poster(hwnd: isize, msgs: &'static [(u32, isize)]) -> (Sender<()>, Receiver<Instant>) {
    let (go, asked) = channel::<()>();
    let (tx, at) = channel();
    std::thread::spawn(move || {
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) };
        while asked.recv().is_ok() {
            sleep(Duration::from_millis(60));
            let _ = tx.send(Instant::now());
            for (msg, l) in msgs {
                let hwnd = Some(HWND(hwnd as _));
                let _ = unsafe { PostMessageW(hwnd, *msg, WPARAM(1), LPARAM(*l)) };
            }
        }
    });
    (go, at)
}

/// Runs the message loop until a paint that comes after `last` was handled.
fn answered(last: u32) {
    let mut msg = MSG::default();
    let mut seen = false;
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        unsafe { DispatchMessageW(&msg) };
        seen |= msg.message == last;
        if seen && msg.message == WM_PAINT {
            return;
        }
    }
}

fn told(what: &str, mut ms: Vec<f64>) {
    ms.sort_by(f64::total_cmp);
    let (mid, most) = (ms[ms.len() / 2], ms[ms.len() - 1]);
    println!(
        "  {what}: {mid:.0} ms median, {most:.0} most, {} times",
        ms.len()
    );
}

/// `ours`: as the program is now; else with the priorities it had before.
fn measure(load: Option<bool>, ours: bool) {
    let until = Instant::now() + Duration::from_secs(9);
    let shared = desk(true);
    unsafe {
        if ours {
            go_first();
        } else {
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_NORMAL).unwrap();
        }
        let class = match ours && load.is_some() {
            true => HIGH_PRIORITY_CLASS,
            false => NORMAL_PRIORITY_CLASS,
        };
        SetPriorityClass(GetCurrentProcess(), class).unwrap();
    }
    shared
        .steady
        .set((ours && load.is_some()).then_some(Cause::Cpu));
    let _load = load.map(Load::start);
    println!(
        "load {load:?} (true: high priority), as {}",
        if ours { "now" } else { "before" }
    );

    // The hotkey: a message to this thread, as the controller window gets it.
    let helper = unsafe {
        CreateWindowExW(
            WS_EX_NOACTIVATE,
            w!("STATIC"),
            None,
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        )
    }
    .unwrap();
    let (go, at) = poster(helper.0 as isize, &[(WM_HOTKEY, 0)]);
    let mut ms = Vec::new();
    let mut hwnd = HWND::default();
    while ms.len() < 6 && (ms.is_empty() || Instant::now() < until) {
        Window::close(hwnd);
        go.send(()).unwrap();
        let mut msg = MSG::default();
        while msg.message != WM_HOTKEY {
            let _ = unsafe { GetMessageW(&mut msg, None, 0, 0) };
            unsafe { DispatchMessageW(&msg) };
        }
        hwnd = open_with(shared.clone(), Make::all(), None, false).unwrap();
        ms.push(at.recv().unwrap().elapsed().as_secs_f64() * 1000.0);
    }
    println!("  the first window: {:.0} ms", ms.remove(0));
    if !ms.is_empty() {
        told("hotkey to window", ms);
    }

    // A tab, whose place is the same in every picture.
    let (go, at) = poster(
        hwnd.0 as isize,
        &[
            (WM_LBUTTONDOWN, 125 << 16 | 200),
            (WM_LBUTTONUP, 125 << 16 | 200),
        ],
    );
    let until = Instant::now() + Duration::from_secs(5);
    let mut ms = Vec::new();
    while ms.len() < 25 && (ms.is_empty() || Instant::now() < until) {
        go.send(()).unwrap();
        answered(WM_LBUTTONUP);
        ms.push(at.recv().unwrap().elapsed().as_secs_f64() * 1000.0);
    }
    told("click to frame", ms);
    Window::close(hwnd);
    let _ = unsafe { DestroyWindow(helper) };
}

/// One load for each run, chosen by `TC_LOAD` (none, normal, high), so that none takes a minute.
#[test]
#[ignore = "opens windows and loads two processors for half a minute"]
fn pressure_times() {
    two_processors();
    let load = match std::env::var("TC_LOAD").as_deref() {
        Ok("normal") => Some(false),
        Ok("high") => Some(true),
        _ => None,
    };
    // Under the high one the way it was before takes most of the time, so each goes alone.
    for ours in [false, true] {
        if std::env::var("TC_ONLY").is_ok_and(|v| (v == "now") != ours) {
            continue;
        }
        measure(load, ours);
    }
}

/// With the memory of the PC nearly full: the window still opens, answers and says so. Only on
/// GitHub's machine, which is thrown away.
#[test]
#[ignore = "fills the memory of the whole PC, so it runs on GitHub only"]
fn admin_pressure_window_with_full_memory() {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    if std::env::var_os("GITHUB_ACTIONS").is_none() {
        println!("skipped");
        return;
    }
    let free = || {
        let mut m = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        unsafe { GlobalMemoryStatusEx(&mut m) }.unwrap();
        m.ullAvailPhys >> 20
    };
    go_first();
    crate::steady::memory::keep(true);
    let mut eaten: Vec<Vec<u8>> = Vec::new();
    while free() > 200 && eaten.len() < 1000 {
        eaten.push(vec![1; 64 << 20]);
    }
    println!("{} MB taken, {} MB free", eaten.len() * 64, free());
    let shared = desk(true);
    shared.steady.set(Some(Cause::Memory));
    let begun = Instant::now();
    let hwnd = open_with(shared, Make::all(), None, false).unwrap();
    println!("window after {:?}", begun.elapsed());
    // Mostly the disk of GitHub's PC, from which it all has to come back: 2 to 5 s.
    assert!(begun.elapsed() < Duration::from_secs(12));
    let end = crate::ui::overload::END;
    assert!(with_ui(hwnd, |ui| ui.get(end).is_some()).unwrap());
    Window::close(hwnd);
    crate::steady::memory::keep(false);
}

/// Which libraries the first window loads, and what they take when nothing uses them.
#[test]
#[ignore = "opens a window"]
fn what_the_first_window_loads() {
    use crate::ui::gfx::testutil::{mb, memory};
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::LoadLibraryW;
    use windows::Win32::System::ProcessStatus::{K32EnumProcessModules, K32GetModuleBaseNameW};
    let all = || {
        let mut m = [HMODULE::default(); 512];
        let mut n = 0;
        let size = size_of_val(&m) as u32;
        let me = unsafe { GetCurrentProcess() };
        unsafe { K32EnumProcessModules(me, m.as_mut_ptr(), size, &mut n) }.unwrap();
        let name = |m: &HMODULE| {
            let mut buf = [0u16; 260];
            let n = unsafe { K32GetModuleBaseNameW(me, Some(*m), &mut buf) } as usize;
            String::from_utf16_lossy(&buf[..n]).to_lowercase()
        };
        m[..n as usize / 8].iter().map(name).collect::<Vec<_>>()
    };
    let shared = desk(true);
    let before = all();
    if let Ok(names) = std::env::var("TC_LOAD_FIRST") {
        let m = memory();
        for name in names.split(',') {
            let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
            let _ = unsafe { LoadLibraryW(windows::core::PCWSTR(name.as_ptr())) };
        }
        let n = memory();
        println!("private +{:.2} MB", mb(n.private - m.private));
    }
    let begun = Instant::now();
    let hwnd = open_with(shared, Make::all(), None, false).unwrap();
    println!("open {:?}", begun.elapsed());
    pump();
    let new: Vec<_> = all().into_iter().filter(|n| !before.contains(n)).collect();
    println!("{}", new.join(","));
    Window::close(hwnd);
}

#[test]
#[ignore = "opens a window"]
fn glass_goes_with_an_overload_and_comes_back_after_the_compositor() {
    let shared = desk(true);
    let hwnd = open_with(shared.clone(), Make::all(), None, false).unwrap();
    pump();
    let glass = || {
        let win = state(hwnd).unwrap();
        let win = win.borrow();
        assert!(win.gfx.is_some() && win.lost == 0);
        win.ground.as_ref().map(|g| g.layer.0)
    };
    let post = |msg| {
        let _ = unsafe { PostMessageW(Some(hwnd), msg, WPARAM(0), LPARAM(0)) };
        pump();
    };
    let first = glass();
    println!("glass: {}", first.is_some());
    post(WM_DWMCOMPOSITIONCHANGED);
    assert_eq!(glass().is_some(), first.is_some());
    assert!(first.is_none() || glass() != first, "it is a new one");
    shared.steady.set(Some(Cause::Cpu));
    post(WM_SETTINGS);
    assert_eq!(glass(), None);
    let end = crate::ui::overload::END;
    assert!(with_ui(hwnd, |ui| ui.get(end).is_some()).unwrap());
    shared.steady.set(None);
    post(WM_SETTINGS);
    assert_eq!(glass().is_some(), first.is_some());
    assert!(with_ui(hwnd, |ui| ui.get(end).is_none()).unwrap());
    Window::close(hwnd);
}
