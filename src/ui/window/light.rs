//! What drawing costs: threads and where they come from, CPU time, memory. Run it by hand, in a
//! release build:
//! `cargo test --release --lib light_cost -- --ignored --nocapture`

use std::collections::BTreeMap;
use std::ffi::c_void;

use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
    GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
};
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};

use windows::core::PCWSTR;

use super::*;
use crate::model::A_CPU;
use crate::ui::gfx::testutil::{mb, median, memory, pump};
use crate::ui::list::tests::{busy, second};

#[derive(Clone, Copy, Default)]
struct Use {
    ms: f64,
    switches: u32,
    from: usize,
}

/// Every thread of this process: its CPU time, switches and Win32 start address.
fn threads() -> BTreeMap<usize, Use> {
    #[link(name = "ntdll")]
    extern "system" {
        fn NtQuerySystemInformation(class: u32, out: *mut c_void, len: u32, need: *mut u32) -> i32;
        fn NtQueryInformationThread(
            thread: isize,
            class: u32,
            out: *mut c_void,
            len: u32,
            need: *mut u32,
        ) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenThread(access: u32, inherit: i32, id: u32) -> isize;
        fn CloseHandle(handle: isize) -> i32;
    }
    let mut buf = vec![0u64; 1 << 20];
    let mut out = BTreeMap::new();
    // SAFETY: the buffer is larger than any answer, and is read where Windows says things are.
    unsafe {
        let len = (buf.len() * 8) as u32;
        let got = NtQuerySystemInformation(5, buf.as_mut_ptr().cast(), len, &mut 0);
        assert_eq!(got, 0);
        let mut at = buf.as_ptr().cast::<u8>();
        loop {
            let u32_at = |p: *const u8, o: usize| p.add(o).cast::<u32>().read_unaligned();
            let u64_at = |p: *const u8, o: usize| p.add(o).cast::<u64>().read_unaligned();
            if u64_at(at, 80) == u64::from(GetCurrentProcessId()) {
                for i in 0..u32_at(at, 4) as usize {
                    let t = at.add(256 + 80 * i);
                    let id = u64_at(t, 48) as usize;
                    let mut from = 0usize;
                    let handle = OpenThread(0x40, 0, id as u32);
                    let to = (&raw mut from).cast();
                    NtQueryInformationThread(handle, 9, to, 8, &mut 0);
                    CloseHandle(handle);
                    let used = Use {
                        ms: (u64_at(t, 0) + u64_at(t, 8)) as f64 / 1e4,
                        switches: u32_at(t, 64),
                        from,
                    };
                    out.insert(id, used);
                }
                return out;
            }
            at = at.add(u32_at(at, 0) as usize);
        }
    }
}

/// `library+offset` of an address.
fn place(at: usize) -> String {
    let mut module = HMODULE::default();
    let mut name = [0u16; 260];
    // SAFETY: plain calls with pointers to locals.
    unsafe {
        let flags =
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        if GetModuleHandleExW(flags, PCWSTR(at as *const u16), &mut module).is_err() {
            return format!("{at:#x}");
        }
        let n = GetModuleFileNameW(Some(module), &mut name) as usize;
        let name = String::from_utf16_lossy(&name[..n]);
        let name = name.rsplit('\\').next().unwrap_or_default().to_string();
        format!("{name}+{:#x}", at - module.0 as usize)
    }
}

/// Runs `f` and says what it cost, by thread start.
fn phase(what: &str, f: impl FnOnce()) {
    let (before, start) = (threads(), Instant::now());
    f();
    let (secs, after) = (start.elapsed().as_secs_f64(), threads());
    // SAFETY: plain call.
    let me = unsafe { GetCurrentThreadId() } as usize;
    let mut by: BTreeMap<String, (u32, f64, u32)> = BTreeMap::new();
    let mut all = 0.0;
    for (id, t) in &after {
        let old = before.get(id).copied().unwrap_or_default();
        let name = match *id == me {
            true => "WINDOW".into(),
            false => place(t.from),
        };
        let sum = by.entry(name).or_default();
        sum.0 += 1;
        sum.1 += t.ms - old.ms;
        sum.2 += t.switches - old.switches;
        all += t.ms - old.ms;
    }
    let m = memory();
    println!(
        "{what}: {secs:.1} s, CPU {all:.0} ms = {:.1}% of a core, {} threads, {:.1} MB private, {:.1} MB private set",
        all / secs / 10.0,
        after.len(),
        mb(m.private),
        mb(m.private_ws)
    );
    for (name, (n, ms, switches)) in by {
        if n > 1 || ms > 0.0 {
            println!(
                "    {n:2} x {name}: {ms:.0} ms, {:.0} switches/s",
                f64::from(switches) / secs
            );
        }
    }
}

fn send(hwnd: HWND, msg: u32, wp: usize, lp: isize) {
    // SAFETY: plain call to a window of this thread.
    unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wp)), Some(LPARAM(lp))) };
}

fn wait(ms: u64) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(ms) {
        pump();
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// `n` messages, 4 ms apart, as from a quick mouse.
fn moves(hwnd: HWND, n: usize, at: impl Fn(usize) -> (f32, f32)) {
    for i in 0..n {
        let (x, y) = at(i);
        // Else Windows would say at once that the pointer, which is elsewhere, has left.
        state(hwnd)
            .unwrap()
            .borrow_mut()
            .pointer
            .get_or_insert((0.0, 0.0));
        send(hwnd, WM_MOUSEMOVE, 0, (y as isize) << 16 | x as isize);
        wait(4);
    }
}

#[test]
#[ignore = "measures"]
fn light_gfx() {
    phase("nothing yet", || {});
    let mut g = None;
    phase("target made", || {
        g = Some(Gfx::offscreen_clear(908, 781, 96.0).unwrap());
    });
    let mut g = g.unwrap();
    phase("one empty frame", || {
        g.begin(Color(0));
        g.end();
    });
    phase("300 small frames", || {
        for i in 0..300 {
            g.begin(Color(0));
            g.rrect(
                rect(i as f32, 10.0, 80.0, 20.0),
                5.0,
                Some(Color(0xFF80_8080)),
                None,
            );
            g.end();
        }
    });
    drop(g);
    std::thread::sleep(Duration::from_secs(2));
    phase("dropped 2 s ago", || {});
}

#[test]
#[ignore = "opens windows and takes a minute"]
fn light_cost() {
    // SAFETY: plain call for this thread.
    unsafe {
        windows::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        )
    };
    phase("before the window", || {});
    let monitor = busy(130);
    let shared = monitor.shared.clone();
    phase("data made", || {});
    let make = Make {
        panel: Box::new(super::layers::panel),
        ..Make::only(Box::new(monitor))
    };
    let hwnd = open_with(shared.clone(), make, None, false).expect("window");
    let t = std::cell::Cell::new(lock(&shared.live).ring.back().unwrap().t);
    let now = lock(&shared.live).now.clone();
    let rest = |secs: usize| {
        for i in 0..secs {
            t.set(t.get() + 1);
            let mut apps = now.clone();
            for (k, e) in apps.iter_mut().enumerate() {
                e.v[A_CPU] = e.v[A_CPU] * (90 + ((i + k) % 20) as u64) / 100;
            }
            second(&shared, t.get(), true, &apps);
            let cores = (0..24).map(|c| ((c * 397 + i * 2111) % 10_000) as u16);
            lock(&shared.live).details.cores = cores.collect();
            send(hwnd, WM_TICK, 0, 0);
            wait(1000);
        }
    };
    phase("window opened", || wait(1500));
    for (name, how) in [("default", SW_SHOWNOACTIVATE), ("maximized", SW_MAXIMIZE)] {
        // SAFETY: plain call to a window of this thread.
        let _ = unsafe { ShowWindow(hwnd, how) };
        wait(500);
        let rc = state(hwnd).unwrap();
        let size = rc.borrow().size;
        println!("--- {name} {size:?}, glass {}", rc.borrow().clear);
        let (w, h) = size;
        phase("rest", || rest(5));
        phase("pointer over the list", || {
            moves(hwnd, 500, |i| (w / 2.0, h * 0.55 + (i % 250) as f32))
        });
        phase("pointer over the graph", || {
            moves(hwnd, 500, |i| (120.0 + (i % 400) as f32, 260.0))
        });
        phase("scrolling", || {
            for i in 0..40 {
                let delta = if i / 10 % 2 == 0 { -120i16 } else { 120 };
                let mut at = POINT {
                    x: (w / 2.0) as i32,
                    y: (h * 0.8) as i32,
                };
                // SAFETY: `at` outlives the call.
                let _ = unsafe { ClientToScreen(hwnd, &mut at) };
                let at = (at.y as isize) << 16 | at.x as isize & 0xFFFF;
                send(hwnd, WM_MOUSEWHEEL, (delta as u16 as usize) << 16, at);
                wait(60);
            }
        });
        phase("panel in and out, 4 times", || {
            for _ in 0..4 {
                rc.borrow_mut().open_panel(Panel::App(1));
                // SAFETY: plain call.
                let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                wait(400);
                rc.borrow_mut().close_panel(true);
                // SAFETY: plain call.
                let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                wait(400);
            }
        });
        rc.borrow_mut().open_panel(Panel::App(1));
        // SAFETY: plain call.
        let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
        wait(1000);
        phase("rest with a panel open", || rest(5));
        rc.borrow_mut().close_panel(true);
        // SAFETY: plain call.
        let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
        wait(1000);
        // Frame times, without the compositor.
        let mut win = rc.borrow_mut();
        motion::set_on(true);
        let zoomed = win.zoomed();
        let mut g = win.gfx.take().expect("painted");
        let mut frames =
            |win: &mut Window, what: &str, n: usize, set: &dyn Fn(&mut Window, usize)| {
                let mut ms = Vec::new();
                for i in 0..n {
                    set(win, i);
                    let start = Instant::now();
                    win.draw(&mut g, size, zoomed);
                    assert!(!g.end());
                    ms.push(start.elapsed().as_secs_f64() * 1000.0);
                    std::thread::sleep(Duration::from_millis(6));
                }
                let most = ms.iter().copied().fold(0.0, f64::max);
                println!(
                    "  frame, {what}: {:.2} ms median, {most:.2} worst",
                    median(ms)
                );
            };
        frames(&mut win, "list row under the pointer", 100, &|w, i| {
            w.mouse_move(size.0 / 2.0, size.1 * 0.55 + (i * 4 % 250) as f32)
        });
        frames(&mut win, "graph under the pointer", 100, &|w, i| {
            w.mouse_move(120.0 + i as f32 * 3.0, 260.0)
        });
        win.mouse_leave();
        frames(&mut win, "scrolling", 100, &|w, i| {
            let delta = if i / 50 % 2 == 0 { -0.3 } else { 0.3 };
            let (x, y) = (size.0 / 2.0, size.1 * 0.8);
            w.dirty |= w.send(Spot::Page, &Event::Wheel { x, y, delta });
        });
        win.open_panel(Panel::App(1));
        frames(&mut win, "panel sliding", 40, &|w, _| w.dirty = true);
        win.gfx = Some(g);
        win.close_panel(true);
        win.dirty = true;
        drop(win);
        wait(400);
    }
    phase("at rest for 6 s", || rest(6));
    send(hwnd, WM_WIDGET, 0x101, 0); // `CORES` of `monitor.rs`
    phase("per core", || rest(20));
    send(hwnd, WM_WIDGET, 0x101, 0);
    phase("not per core, for 6 s", || rest(6));
    // SAFETY: plain call to a window of this thread.
    let _ = unsafe { ShowWindow(hwnd, SW_SHOWMINNOACTIVE) };
    wait(500);
    phase("minimized", || rest(5));
    Window::close(hwnd);
    phase("closed", || wait(300));
    phase("closed for 5 s", || wait(5000));
}
