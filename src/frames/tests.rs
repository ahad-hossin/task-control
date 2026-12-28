use std::collections::HashMap;
use std::time::{Duration, Instant};

use windows::core::{w, Interface, PWSTR};
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter, IDXGIDevice, IDXGIFactory2, IDXGISwapChain1, DXGI_PRESENT, DXGI_PRESENT_TEST,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::System::Diagnostics::Etw::{
    CloseTrace, ControlTraceW, OpenTraceW, ProcessTrace, StartTraceW, EVENT_TRACE_CONTROL_STOP,
    EVENT_TRACE_FILE_MODE_SEQUENTIAL, EVENT_TRACE_LOGFILEW, EVENT_TRACE_PRIVATE_IN_PROC,
    EVENT_TRACE_PRIVATE_LOGGER_MODE, EVENT_TRACE_PROPERTIES, PROCESS_TRACE_MODE_EVENT_RECORD,
    PROCESS_TRACE_MODE_RAW_TIMESTAMP, WNODE_FLAG_TRACED_GUID,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
};

use super::*;
use crate::model::{Entry, Row};
use crate::recorder::test_dir;

/// A small window that shows pictures of the software renderer, as on a PC without a graphics card.
struct Pictures {
    hwnd: HWND,
    chain: IDXGISwapChain1,
    _device: ID3D11Device,
}

impl Pictures {
    fn new() -> Pictures {
        unsafe {
            let style = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            let hwnd = CreateWindowExW(
                style,
                w!("Static"),
                w!("frames"),
                WS_POPUP | WS_VISIBLE,
                0,
                0,
                64,
                64,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let mut device = None;
            D3D11CreateDevice(
                None::<&IDXGIAdapter>,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
            .unwrap();
            let device: ID3D11Device = device.unwrap();
            let dxgi: IDXGIDevice = device.cast().unwrap();
            let factory: IDXGIFactory2 = dxgi.GetAdapter().unwrap().GetParent().unwrap();
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: 64,
                Height: 64,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                ..Default::default()
            };
            let chain = factory.CreateSwapChainForHwnd(&device, hwnd, &desc, None, None);
            Pictures {
                hwnd,
                chain: chain.unwrap(),
                _device: device,
            }
        }
    }

    /// Shows `n` pictures, one every 10 ms.
    fn show(&self, n: u32) {
        let begin = Instant::now();
        for i in 0..n {
            unsafe { self.chain.Present(0, DXGI_PRESENT(0)) }.unwrap();
            let next = begin + Duration::from_millis(10) * (i + 1);
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
        }
    }
}

impl Drop for Pictures {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

/// Without administrator rights a program may trace itself, into a file. So this shows with the
/// real DirectX of this PC that our numbers and offsets are right, and that a frame is one event.
#[test]
#[ignore = "opens a window: only through hidden.ps1"]
fn pc_own_frames_are_read() {
    #[repr(C)]
    struct Props {
        p: EVENT_TRACE_PROPERTIES,
        name: [u16; 128],
        file: [u16; 512],
    }
    let pictures = Pictures::new();
    let path = test_dir("frames").join("own.etl");
    let wide = crate::single::wide(&path);
    let name = w!("TaskControl-Own");
    let new = || {
        let mut p = Props {
            p: EVENT_TRACE_PROPERTIES::default(),
            name: [0; 128],
            file: [0; 512],
        };
        p.p.Wnode.BufferSize = size_of::<Props>() as u32;
        p.p.Wnode.Guid = DXGI;
        p.p.Wnode.ClientContext = 1;
        p.p.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        p.p.LogFileMode = EVENT_TRACE_FILE_MODE_SEQUENTIAL
            | EVENT_TRACE_PRIVATE_LOGGER_MODE
            | EVENT_TRACE_PRIVATE_IN_PROC;
        p.p.MaximumFileSize = 4;
        p.p.LoggerNameOffset = std::mem::offset_of!(Props, name) as u32;
        p.p.LogFileNameOffset = std::mem::offset_of!(Props, file) as u32;
        p.file[..wide.len()].copy_from_slice(&wide);
        p
    };
    let mut session = CONTROLTRACE_HANDLE::default();
    let mut p = new();
    unsafe { StartTraceW(&mut session, name, &mut p.p) }
        .ok()
        .unwrap();
    let (_, keyword, ids) = WANTED[0];
    enable(session, &DXGI, keyword, ids, &[std::process::id()]).unwrap();
    let begin = super::now()[1];
    pictures.show(50);
    let [counter, wall] = super::now();
    unsafe { pictures.chain.Present(0, DXGI_PRESENT_TEST) }.unwrap();
    let mut p = new();
    unsafe { ControlTraceW(session, name, &mut p.p, EVENT_TRACE_CONTROL_STOP) }
        .ok()
        .unwrap();

    let mut shared = etw::Shared::<Frames>::new();
    shared.extra.pids = vec![std::process::id()];
    let mut log = EVENT_TRACE_LOGFILEW {
        LogFileName: PWSTR(wide.as_ptr().cast_mut()),
        Context: (&raw const shared).cast_mut().cast(),
        ..Default::default()
    };
    log.Anonymous1.ProcessTraceMode =
        PROCESS_TRACE_MODE_EVENT_RECORD | PROCESS_TRACE_MODE_RAW_TIMESTAMP;
    log.Anonymous2.EventRecordCallback = Some(etw::on_event::<Frames>);
    let trace = unsafe { OpenTraceW(&mut log) };
    unsafe { ProcessTrace(&[trace], None, None) }.ok().unwrap();
    let _ = unsafe { CloseTrace(trace) };
    let frames = lock(&shared.extra.chains).drain(&mut None);
    assert_eq!(frames.len(), 49, "the test present is no frame");
    // They were shown when the wall clock says so.
    let mut clock = Clock::default();
    clock.set([shared.extra.time(counter), wall]);
    let shown: Vec<_> = frames.iter().map(|f| clock.wall(f.0) - begin).collect();
    println!("shown after {shown:?} ms of {}", wall - begin);
    assert!((8..60).contains(&shown[0]) && (0..60).contains(&(wall - begin - shown[48])));
    let sec = sec(1, frames.iter().map(|f| f.1).collect()).unwrap();
    println!("{sec:?}");
    assert!((9_000..20_000).contains(&(sec.us / sec.frames)), "{sec:?}");
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

// ----- Made-up events -----

/// An event as Windows hands it over.
struct Made {
    pid: u32,
    of: (GUID, u16),
    /// 100 ns.
    t: i64,
    data: Vec<u8>,
    narrow: bool,
}

/// Swap chain, flags and interval, as a 64-bit program has them.
fn wide_data(chain: u64, flags: u32) -> Vec<u8> {
    let mut v = chain.to_le_bytes().to_vec();
    v.extend(flags.to_le_bytes());
    v.extend(1u32.to_le_bytes());
    v
}

fn narrow_data(chain: u32, flags: u32) -> Vec<u8> {
    let mut v = chain.to_le_bytes().to_vec();
    v.extend(flags.to_le_bytes());
    v.extend(1u32.to_le_bytes());
    v
}

fn dxgi(chain: u64, t: i64) -> Made {
    Made {
        pid: 7,
        of: (DXGI, 42),
        t,
        data: wide_data(chain, 0),
        narrow: false,
    }
}

fn kernel(t: i64) -> Made {
    Made {
        of: (KERNEL, 184),
        data: vec![0; 48],
        ..dxgi(0, t)
    }
}

fn hear(shared: &etw::Shared<Frames>, all: impl IntoIterator<Item = Made>) {
    for mut m in all {
        let mut rec = EVENT_RECORD::default();
        rec.EventHeader.ProcessId = m.pid;
        rec.EventHeader.ProviderId = m.of.0;
        rec.EventHeader.EventDescriptor.Id = m.of.1;
        rec.EventHeader.TimeStamp = m.t;
        rec.EventHeader.Flags = if m.narrow {
            EVENT_HEADER_FLAG_32_BIT_HEADER as u16
        } else {
            0
        };
        rec.UserData = m.data.as_mut_ptr().cast();
        rec.UserDataLength = m.data.len() as u16;
        rec.UserContext = std::ptr::from_ref(shared).cast_mut().cast();
        unsafe { etw::on_event::<Frames>(&mut rec) };
    }
}

fn game() -> etw::Shared<Frames> {
    let mut s = etw::Shared::<Frames>::new();
    // As on most PCs, so that the numbers here are what they say.
    (s.extra.pids, s.extra.freq) = (vec![7], 10_000_000);
    s
}

fn drained(s: &etw::Shared<Frames>) -> Vec<u32> {
    let frames = lock(&s.extra.chains).drain(&mut None);
    frames.iter().map(|f| f.1).collect()
}

const MS: i64 = 10_000;

#[test]
fn events_of_64_and_32_bit_programs() {
    let mut h = EVENT_HEADER {
        ProviderId: DXGI,
        ..Default::default()
    };
    h.EventDescriptor.Id = 42;
    let chain = 0x7FF6_1234_5678_9ABC;
    assert_eq!(parse(&h, &wide_data(chain, 0)), Some((Api::Dxgi, chain)));
    // Another bit than that of a test.
    assert_eq!(
        parse(&h, &wide_data(chain, 0x200)),
        Some((Api::Dxgi, chain))
    );
    assert_eq!(parse(&h, &wide_data(chain, 1)), None);
    assert_eq!(parse(&h, &wide_data(chain, 0x201)), None);
    for len in 0..12 {
        assert_eq!(parse(&h, &wide_data(chain, 0)[..len]), None, "{len}");
    }
    h.EventDescriptor.Id = 55;
    assert_eq!(parse(&h, &wide_data(5, 0)), Some((Api::Dxgi, 5)));
    h.EventDescriptor.Id = 43; // the end of a frame
    assert_eq!(parse(&h, &wide_data(5, 0)), None);

    h.EventDescriptor.Id = 42;
    h.Flags = EVENT_HEADER_FLAG_32_BIT_HEADER as u16;
    assert_eq!(
        parse(&h, &narrow_data(0x89AB_CDEF, 0)),
        Some((Api::Dxgi, 0x89AB_CDEF))
    );
    assert_eq!(parse(&h, &narrow_data(5, 1)), None);
    assert_eq!(parse(&h, &narrow_data(5, 0)[..7]), None);

    // Direct3D 9 has other flags, and none of them is a test.
    (h.ProviderId, h.EventDescriptor.Id) = (D3D9, 1);
    assert_eq!(parse(&h, &narrow_data(5, 1)), Some((Api::D3d9, 5)));
    // Of the kernel only the header counts.
    (h.ProviderId, h.EventDescriptor.Id) = (KERNEL, 184);
    assert_eq!(parse(&h, &[]), Some((Api::Kernel, 0)));
    h.EventDescriptor.Id = 42;
    assert_eq!(parse(&h, &wide_data(5, 0)), None);
}

#[test]
fn a_frame_takes_until_the_next_one() {
    let s = game();
    hear(&s, (0..61).map(|i| dxgi(1, i * 16 * MS)));
    assert_eq!(drained(&s), vec![16_000; 60]);
    // Into the next second without a gap, and not twice.
    hear(&s, [dxgi(1, 61 * 16 * MS)]);
    assert_eq!(drained(&s), [16_000]);
    assert_eq!(drained(&s), []);
    // A clock that goes back is no frame, nor is the same moment twice.
    hear(
        &s,
        [
            dxgi(1, 60 * 16 * MS),
            dxgi(1, 61 * 16 * MS),
            dxgi(1, 62 * 16 * MS),
        ],
    );
    assert_eq!(drained(&s), [16_000]);
}

#[test]
fn a_frame_has_the_time_of_its_end() {
    let s = game();
    hear(&s, [0, 16, 40, 5000, 5010].map(|t| dxgi(1, t * MS)));
    let frames = lock(&s.extra.chains).drain(&mut None);
    // The gap is none, and what follows does not hide it.
    let want = [(16, 16_000), (40, 24_000), (5010, 10_000)];
    assert_eq!(frames, want.map(|(end, us)| (end * MS, us)));
    // A counter with other steps, after half a year.
    let mut heard = Heard::default();
    let half_a_year = 15_768_000;
    heard.freq = 3_579_545;
    assert_eq!(
        heard.time(half_a_year * 3_579_545 + 3_579_545 / 2) / MS,
        half_a_year * 1000 + 499
    );
}

/// Eight hours with a wall clock that runs 80 us in a second faster, reads that come at any moment, and
/// a clock that is set in between.
#[test]
fn the_time_of_a_frame_is_right_after_hours() {
    let mut clock = Clock::default();
    let begin = 1_790_000_000_000;
    let (mut steps, mut last, mut set) = (0, None, 0);
    for t in 0..8 * 3600 {
        if t == 5 * 3600 {
            set = -7_200_000;
        }
        let wall = |us: i64| begin + set + (us + us * 80 / 1_000_000) / 1000;
        let now = t * 1_000_000 + t * 7919 % 9000;
        clock.set([now * 10, wall(now)]);
        steps += u32::from(last.is_some_and(|l| l != clock.0));
        last = Some(clock.0);
        for frame in [now - 990_000, now - 400_000, now] {
            let off = clock.wall(frame * 10) - wall(frame);
            assert!(off.abs() <= DRIFT + 1, "{off} ms after {t} s");
        }
    }
    // Hardly ever, as each of these looks like a gap between two frames. One is the clock that was set.
    assert!((20..=25).contains(&steps), "{steps}");
}

#[test]
fn loading_is_no_frame() {
    let s = game();
    hear(
        &s,
        [
            dxgi(1, 0),
            dxgi(1, 2000 * MS),
            dxgi(1, 4001 * MS),
            dxgi(1, 4011 * MS),
        ],
    );
    assert_eq!(drained(&s), [2_000_000, 10_000]);
}

#[test]
fn only_the_frames_of_the_game_count() {
    let s = game();
    let other = |t| Made {
        pid: 8,
        ..dxgi(1, t)
    };
    hear(&s, [other(0), other(MS), dxgi(1, 0), other(2 * MS)]);
    assert_eq!(drained(&s), []);
}

#[test]
fn the_busiest_chain_counts_and_does_not_change_by_chance() {
    let s = game();
    let mut busiest = None;
    let mut drain = |s: &etw::Shared<Frames>| lock(&s.extra.chains).drain(&mut busiest);
    // An overlay with 10 frames beside a game with 100.
    let overlay = (0..11).map(|i| dxgi(2, i * 100 * MS));
    hear(&s, overlay.chain((0..101).map(|i| dxgi(1, i * 10 * MS))));
    let us = |frames: Vec<Frame>| frames.iter().map(|f| f.1).collect::<Vec<_>>();
    assert_eq!(us(drain(&s)), vec![10_000; 100]);
    // Both have as many: it stays with the game.
    let both = (1..11).flat_map(|i| [dxgi(1, (1000 + i * 9) * MS), dxgi(2, (1000 + i * 10) * MS)]);
    hear(&s, both);
    assert_eq!(us(drain(&s)), vec![9_000; 10]);
}

#[test]
fn one_frame_told_by_both_counts_once() {
    let s = game();
    hear(
        &s,
        (0..101).flat_map(|i| [dxgi(1, i * 10 * MS), kernel(i * 10 * MS + 500)]),
    );
    assert_eq!(drained(&s), vec![10_000; 100]);
    // Also in a moment in which only the kernel is heard, but not for longer than that.
    hear(&s, (0..=100).map(|i| kernel(1000 * MS + i * 20 * MS)));
    assert_eq!(drained(&s), []);
    hear(&s, (0..=100).map(|i| kernel(3010 * MS + i * 20 * MS)));
    assert_eq!(drained(&s), vec![20_000; 100]);
}

#[test]
fn what_nobody_drains_does_not_grow_for_ever() {
    let mut c = Chains::default();
    for i in 0..200 {
        c.add((7, Api::Dxgi, i), i as i64);
    }
    assert_eq!(c.0.len(), MOST_CHAINS);
    for i in 0..MOST_FRAMES as i64 + 100 {
        c.add((7, Api::Dxgi, 0), 1000 + i * 10);
    }
    assert_eq!(c.0[0].frames.len(), MOST_FRAMES);
    // Chains that have gone leave room for new ones.
    c.add((7, Api::Dxgi, 0), 100 * LONGEST);
    c.drain(&mut None);
    assert_eq!(c.0.len(), 1);
}

#[test]
fn the_slowest_one_percent() {
    assert_eq!(sec(3, vec![]), None);
    let one = Sec {
        app: 3,
        frames: 1,
        us: 5000,
        slow_us: 5000,
    };
    assert_eq!(sec(3, vec![5000]), Some(one));
    // Of 60 frames one is the slowest 1%, of 240 there are two.
    let mut us = vec![16_000; 59];
    us.push(50_000);
    let s = sec(3, us).unwrap();
    assert_eq!(
        (s.frames, s.us, s.slow_us),
        (60, 59 * 16_000 + 50_000, 50_000)
    );
    let mut us = vec![4_000; 237];
    us.extend([30_000, 10_000, 8_000]);
    let s = sec(3, us).unwrap();
    assert_eq!((s.frames, s.slow_us), (240, 20_000));
}

// ----- What a game is -----

fn front(app: u32, sure: Option<bool>, likely: bool) -> Option<Front> {
    let key = ProcKey {
        pid: app * 4,
        start: 1,
    };
    Some(Front {
        game: Game { key, app },
        sure,
        likely: Some(likely),
    })
}

/// The second in which the rule takes app 1 for a game, whose use of the graphics card is `gpu`.
fn taken(full: bool, gpu: impl Fn(usize) -> Option<u64>) -> Option<usize> {
    let mut r = Rule::default();
    (1..=600).find(|&i| {
        let mut f = front(1, None, false).unwrap();
        f.likely = likely(None, full, gpu(i));
        r.tick(Some(f), false).is_some()
    })
}

#[test]
fn a_game_is_what_fills_the_screen_for_most_of_ten_seconds() {
    assert_eq!(taken(true, |_| Some(6000)), Some(5));
    assert_eq!(taken(false, |_| Some(6000)), None);
    // One that is limited is below it now and then, and a graphics card that does not answer in
    // time says nothing: neither may begin it again.
    assert_eq!(
        taken(true, |i| Some(if i % 4 == 0 { 0 } else { 1800 })),
        Some(6)
    );
    assert_eq!(taken(true, |i| (i % 4 != 0).then_some(6000)), Some(6));
    assert_eq!(taken(true, |i| (i % 2 != 0).then_some(6000)), Some(9));
    assert_eq!(taken(true, |_| None), None);
    // A film, slides and an editor are mostly below it.
    assert_eq!(
        taken(true, |i| Some(if i % 3 == 0 { 2000 } else { 700 })),
        None
    );
    assert_eq!(
        taken(true, |i| Some(if i % 60 < 4 { 5000 } else { 0 })),
        None
    );
}

#[test]
fn a_game_goes_on_until_the_user_is_away_for_long() {
    let mut r = Rule::default();
    let app = |g: Option<Game>| g.map(|g| g.app);
    // Another window for a moment, such as that of its launcher.
    for _ in 0..4 {
        assert_eq!(r.tick(front(1, None, true), false), None);
    }
    assert_eq!(r.tick(front(2, None, false), false), None);
    assert_eq!(app(r.tick(front(1, None, true), false)), Some(1));
    // In a menu it does not work much, and it goes on.
    assert_eq!(app(r.tick(front(1, None, false), false)), Some(1));
    // Ten seconds in which the user is elsewhere, but not eleven.
    for _ in 0..AWAY {
        assert_eq!(app(r.tick(front(2, None, false), false)), Some(1));
    }
    assert_eq!(app(r.tick(front(1, None, false), false)), Some(1));
    for _ in 0..AWAY {
        assert_eq!(app(r.tick(None, false)), Some(1));
    }
    assert_eq!(r.tick(None, false), None);
}

#[test]
fn a_hint_needs_the_screen_or_the_graphics_card() {
    let steam = Some(Why::Steam);
    for (why, full, gpu, want) in [
        (steam, true, Some(0), Some(true)),
        (steam, true, None, Some(true)),
        (steam, false, Some(BUSY), Some(true)),
        (steam, false, Some(BUSY - 1), Some(false)),
        (steam, false, None, None),
        (None, true, Some(BUSY), Some(true)),
        (None, true, Some(BUSY - 1), Some(false)),
        (None, true, None, None),
        (None, false, None, Some(false)),
    ] {
        assert_eq!(likely(why, full, gpu), want, "{why:?} {full} {gpu:?}");
    }
}

#[test]
fn an_unreadable_use_is_not_zero() {
    let mut live = Now::default();
    let mut e = Entry {
        id: 1,
        ..Entry::default()
    };
    e.v[A_GPU] = 300;
    live.now = vec![e];
    live.sys_now.v[S_GPU] = Some(7000);
    assert_eq!((gpu_use(&live, 1), gpu_use(&live, 2)), (Some(300), Some(0)));
    // Its protection keeps us from asking: then the whole graphics card counts.
    live.unknown.gpu_apps.insert(1);
    assert_eq!(
        (gpu_use(&live, 1), gpu_use(&live, 2)),
        (Some(7000), Some(0))
    );
    live.sys_now.v[S_GPU] = None;
    assert_eq!(gpu_use(&live, 1), None);
    live.unknown.gpu = true;
    assert_eq!(gpu_use(&live, 2), None);
}

/// From the window in front to the play, with a window that does not fill the screen.
#[test]
fn a_known_game_is_one_at_once_and_in_a_window() {
    let s = Shared::new(None);
    let (tx, jobs) = std::sync::mpsc::channel();
    s.control.set(tx).unwrap();
    let game = r"D:\A\a.exe";
    let ids = [game, r"C:\Helium\chrome.exe"].map(|p| lock(&s.apps).intern(p));
    let key = |i: u32| ProcKey {
        pid: 4 + 4 * i,
        start: 1,
    };
    let procs = HashMap::from([(key(0), ids[0]), (key(1), ids[1])]);
    let mut w = Watch::default();
    // One second with this process in front.
    let mut tick = |i: u32| {
        let front = look(&s, &procs, (0, key(i).pid)).unwrap();
        w.ask(&s, &front);
        w.choose(&s, Some(front), |_, _| false).map(|g| g.app)
    };
    let asked = || jobs.try_iter().count();
    // A browser is none, and nobody is asked.
    assert_eq!((tick(1), asked()), (None, 0));
    // Asked once, and not again each second.
    assert_eq!((tick(0), tick(0), asked()), (None, None, 1));
    known::answer(&s, ids[0], Some(Why::Steam));
    assert_eq!((tick(0), asked()), (None, 0));
    known::answer(&s, ids[0], Some(Why::Windows));
    assert_eq!((tick(0), asked()), (Some(ids[0]), 0));

    // The user has the last word, both ways.
    let sure = |i: u32| look(&s, &procs, (0, key(i).pid)).unwrap().sure;
    mark(&s, game, false);
    assert_eq!(sure(0), Some(false));
    known::answer(&s, ids[1], Some(Why::Windows));
    assert_eq!(sure(1), Some(false));
    mark(&s, r"C:\Helium\chrome.exe", true);
    assert_eq!(sure(1), Some(true));
}

#[test]
fn what_the_user_says_wins() {
    let mut r = Rule::default();
    let app = |g: Option<Game>| g.map(|g| g.app);
    assert_eq!(app(r.tick(front(1, Some(true), false), false)), Some(1));
    // It has ended, or is no game any more, and another marked one is in front.
    assert_eq!(app(r.tick(front(2, Some(true), false), true)), Some(2));
    assert_eq!(r.tick(front(2, Some(false), true), true), None);
    for _ in 0..20 {
        assert_eq!(r.tick(front(2, Some(false), true), false), None);
    }
}

#[test]
fn marks_are_kept_by_path() {
    let s = Shared::new(None);
    let (a, b) = (r"C:\Games\A\a.exe", r"D:\b.exe");
    assert_eq!(marked(&s, a), None);
    mark(&s, a, true);
    mark(&s, b, false);
    assert_eq!((marked(&s, a), marked(&s, b)), (Some(true), Some(false)));
    assert_eq!(marked(&s, &a.to_uppercase()), Some(true));
    mark(&s, &a.to_lowercase(), false);
    assert_eq!((marked(&s, a), marked(&s, b)), (Some(false), Some(false)));
    assert_eq!(lock(&s.settings)[SETTING].lines().count(), 2);
    // Lines of a later version, or damaged ones, mean nothing.
    for bad in ["", "\n\n", "a.exe", "?C:\\x.exe", "+", "\u{e9}"] {
        assert_eq!(mark_in(bad, r"C:\x.exe"), None);
    }
}

#[test]
fn browsers_players_and_windows_itself_are_no_games() {
    let meta = |path: &str| AppMeta {
        path: path.into(),
        ..AppMeta::default()
    };
    for path in [
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"D:\VLC\VLC.exe",
        r"C:\Windows\System32\Ribbons.scr",
        r"D:\S\steamapps\common\wallpaper_engine\wallpaper64.exe",
        "System",
    ] {
        assert!(!may_be_game(&meta(path)), "{path}");
    }
    let explorer = AppMeta {
        sign: crate::facts::Sign::Valid,
        signer: "Microsoft Windows".into(),
        ..meta(&format!(r"{}\explorer.exe", apps::windows_dir()))
    };
    assert!(!may_be_game(&explorer));
    for path in [
        r"D:\Steam\steamapps\common\Game\game.exe",
        r"D:\Java\bin\javaw.exe",
        r"D:\noend",
    ] {
        assert!(may_be_game(&meta(path)), "{path}");
    }
}

#[test]
fn a_maximized_window_does_not_fill_the_screen() {
    let r = |left, top, right, bottom| RECT {
        left,
        top,
        right,
        bottom,
    };
    let screen = r(0, 0, 1920, 1080);
    assert!(fills(screen, screen, false, false));
    assert!(fills(screen, screen, true, true)); // a Store game says that it is maximized
    assert!(fills(r(-1, -1, 1921, 1081), screen, false, false));
    // So that Windows takes it for a window; and so that the taskbar can come back.
    assert!(fills(r(0, 0, 1920, 1079), screen, false, false));
    assert!(!fills(r(0, 0, 1920, 1079), screen, false, true));
    assert!(!fills(r(-8, -8, 1928, 1088), screen, true, true));
    assert!(!fills(r(0, 0, 1920, 1040), screen, false, false));
    assert!(!fills(r(1920, 0, 3840, 1080), screen, false, false));
    assert!(!covers(0));
}

/// Runs in the sampler each second, so it has to be cheap, and starts nothing by itself.
#[test]
fn without_a_game_nothing_runs() {
    let s = Shared::new(None);
    let mut w = Watch::default();
    let procs = HashMap::from([(ProcKey { pid: 4, start: 1 }, 1)]);
    for _ in 0..20 {
        assert_eq!(w.tick(&s, &procs), None);
        assert!(w.trace.is_none());
    }
    assert_eq!(*lock(&s.frames), Live::Off);
}

#[test]
#[ignore = "speed measurement"]
fn bench_second_without_a_game() {
    let s = Shared::new(None);
    let mut w = Watch::default();
    let procs = (0..400).map(|i| {
        (
            ProcKey {
                pid: i * 4,
                start: 1,
            },
            i,
        )
    });
    let procs: HashMap<_, _> = procs.collect();
    let begin = Instant::now();
    for _ in 0..1000 {
        assert_eq!(w.tick(&s, &procs), None);
    }
    println!("{:?} a second", begin.elapsed() / 1000);
}

/// Without rights there is no session: the reason is told, once, until the game starts again.
#[test]
fn a_session_that_cannot_start_is_said() {
    if crate::single::is_elevated() {
        return;
    }
    let s = Shared::new(None);
    let mut w = Watch::default();
    let key = ProcKey { pid: 4, start: 1 };
    let procs = HashMap::from([(key, 1)]);
    w.listen(&s, &procs, Game { key, app: 1 });
    assert!(w.trace.is_none() && w.given_up.len() == 1);
    let Live::Failed(1, why) = lock(&s.frames).clone() else {
        panic!("{:?}", lock(&s.frames));
    };
    assert!(why.contains("administrator"), "{why}");
    // Still told while something else is in front, and gone with the process.
    w.tick(&s, &procs);
    assert!(matches!(*lock(&s.frames), Live::Failed(1, _)));
    w.tick(&s, &HashMap::new());
    assert_eq!(*lock(&s.frames), Live::Off);
}

/// A second at 60 FPS and half of one at 120: the time that was played counts, not the seconds.
#[test]
fn a_play_has_its_own_average() {
    let s = Shared::new(None);
    let mut w = Watch::default();
    let one = |us, frames, slow_us| Sec {
        app: 1,
        frames,
        us,
        slow_us,
    };
    // Without a game nothing is added up.
    count(&s, one(1_000_000, 60, 25_000));
    assert_eq!(*lock(&s.play), None);

    w.choose(&s, front(1, Some(true), false), |_, _| false);
    let play = || lock(&s.play).unwrap();
    assert!(play().sum.means().iter().all(|v| v.is_nan()));
    count(&s, one(1_000_000, 60, 25_000));
    count(&s, one(500_000, 60, 10_000));
    assert_eq!(play().sum.means(), [12_500.0, 20_000.0]);
    assert_eq!(*lock(&s.frames), Live::Now(one(500_000, 60, 10_000)));

    // A look at something else goes on with it.
    let before = play();
    for _ in 0..AWAY {
        w.choose(&s, front(2, None, false), |_, _| false);
    }
    w.choose(&s, front(1, Some(true), false), |_, _| false);
    assert_eq!(play(), before);
    // After a longer one it is not measured, but it stays, and goes on without the time between.
    for _ in 0..=AWAY + 5 {
        w.choose(&s, front(2, None, false), |_, _| false);
    }
    let left = play().left.unwrap();
    assert_eq!((play().since, play().sum), (before.since, before.sum));
    std::thread::sleep(Duration::from_millis(5));
    w.choose(&s, None, |_, _| false);
    assert_eq!(play().left, Some(left));
    w.choose(&s, front(1, Some(true), false), |_, _| false);
    assert_eq!((play().left, play().sum), (None, before.sum));
    assert!(play().since >= before.since + Duration::from_millis(5));
    // It ends with the game, also while the user is elsewhere.
    for _ in 0..=AWAY {
        w.choose(&s, None, |_, _| false);
    }
    assert!(play().left.is_some());
    w.choose(&s, None, |_, _| true);
    assert_eq!(*lock(&s.play), None);
    w.choose(&s, front(1, Some(true), false), |_, _| false);
    assert_eq!(play().sum, Sum::default());
    // Another game takes over at once, and a pause ends everything.
    count(&s, one(1_000_000, 60, 25_000));
    w.choose(&s, front(2, Some(true), false), |_, _| true);
    assert_eq!(play().sum, Sum::default());
    w.stop(&s, true);
    assert_eq!(*lock(&s.play), None);
}

// ----- A whole evening -----

const GAME: &str = r"D:\nowhere\Night City.exe";
/// The clock of this PC runs so many us faster in a second than the counter.
const FASTER: i64 = 100;

/// A PC, second by second. The events of its game go in where Windows hands them over, and out comes
/// what is in the table of the alerts.
struct Evening {
    s: Arc<Shared>,
    db: (std::path::PathBuf, std::thread::JoinHandle<()>),
    w: Watch,
    heard: etw::Shared<Frames>,
    game: u32,
    drive: u32,
    /// Seconds of Unix time that have passed, and when they began.
    t: i64,
    t0: i64,
    /// When the next frame begins, in 100 ns of the counter.
    next: i64,
    lost: bool,
}

/// What happens in a second.
#[derive(Clone, Copy, Default)]
struct Is {
    /// The game is not in front.
    away: bool,
    /// It has ended.
    over: bool,
    /// One frame takes 120 ms.
    long: bool,
    /// Cloud Drive uses the disk.
    drive: bool,
    /// The graphics memory is full.
    full: bool,
}

impl Evening {
    fn new(name: &str) -> Evening {
        let (s, dir, thread) = crate::events::test_writer(name);
        let app = |path: &str| {
            let id = lock(&s.apps).intern(path);
            let path = path.into();
            let new = WriterMsg::NewApp { id, path };
            s.writer.get().unwrap().send(new).unwrap();
            id
        };
        let (game, drive) = (app(GAME), app(r"D:\nowhere\Cloud Drive.exe"));
        let t0 = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let t0 = t0.as_secs() as i64 - 6 * 3600;
        Evening {
            s,
            db: (dir, thread),
            w: Watch::default(),
            heard: self::game(),
            game,
            drive,
            t: t0,
            t0,
            next: 0,
            lost: false,
        }
    }

    fn second(&mut self, is: Is) {
        self.t += 1;
        let counter = (self.t - self.t0) * (1_000_000 - FASTER) * 10;
        let mut long = is.long;
        let mut events = Vec::new();
        while self.next <= counter {
            events.push(dxgi(1, self.next));
            // It is over half a second before the end of this one.
            let now = long && self.next > counter - 700 * MS;
            long &= !now;
            self.next += if now { 120 * MS } else { 166_667 };
        }
        hear(&self.heard, events);
        let mut front = front(self.game, Some(true), true);
        if is.away || is.over {
            front = self::front(99, None, false);
        }
        // From here on as in `tick`.
        let game = self.w.choose(&self.s, front, |_, _| is.over);
        let before = self.w.busiest;
        let frames = lock(&self.heard.extra.chains).drain(&mut self.w.busiest);
        if let Some(game) = game {
            let other = self.w.busiest != before;
            let now = [counter, self.t * 1000];
            self.w
                .measure(&self.s, game, now, &frames, self.lost, other);
        }
        let mut drive = Entry {
            id: self.drive,
            ..Entry::default()
        };
        drive.v[crate::model::A_DISK_R] = if is.drive { 90 << 20 } else { 0 };
        let mut card = Entry {
            id: 1,
            ..Entry::default()
        };
        card.v[crate::model::D_VRAM_TOTAL] = 1000;
        card.v[crate::model::D_VRAM] = if is.full { 990 } else { 500 };
        card.mask = 1 << crate::model::D_VRAM_TOTAL | 1 << crate::model::D_VRAM;
        let mut sys = crate::model::SysVals::default();
        sys.v[crate::model::S_DISK_ACT] = Some(if is.drive { 9900 } else { 100 });
        let now = alerts::Now {
            t: self.t,
            cores: 8,
            sys: &sys,
            dev: &pack::encode(&[card], true),
            cur: &[drive],
            apps: &HashMap::new(),
            procs: &[],
            net: true,
        };
        self.w.second(&self.s, &now, true);
    }

    fn play(&mut self, secs: i64, is: impl Fn(i64) -> Is) {
        (0..secs).for_each(|i| self.second(is(i)));
    }

    /// Closes the game, and has a pause before the next one.
    fn close(&mut self) {
        self.play(5, |_| Is {
            over: true,
            ..Is::default()
        });
    }

    fn stutters(&self) -> u32 {
        lock(&self.s.play).map_or(0, |p| p.stutters.count)
    }

    /// How often it was told, and the facts of the last alert.
    fn told(&self) -> (u32, String) {
        let read = |db: &mut Connection| {
            let sql = "SELECT count(*), coalesce(sum(count),0), coalesce(max(facts),'') FROM alert";
            db.query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap()
        };
        let (rows, times, facts): (u32, u32, String) = crate::events::on_db(&self.s, read).unwrap();
        assert!(rows <= 1);
        (times, facts)
    }

    fn end(self) {
        self.s.writer.get().unwrap().send(WriterMsg::Stop).unwrap();
        self.db.1.join().unwrap();
        let _ = std::fs::remove_dir_all(self.db.0);
    }
}

/// It stutters every 40 seconds, mostly while the drive is busy, which it rarely is otherwise.
fn beside_the_drive(i: i64) -> Is {
    let long = i % 40 == 20;
    Is {
        long,
        drive: long && i % 200 != 20 || i % 80 == 5,
        ..Is::default()
    }
}

#[test]
fn an_evening_that_stutters_is_told_once() {
    let mut e = Evening::new("frames-evening");
    // Loading, with the game known from its start.
    e.play(55, |i| Is {
        long: i % 3 == 0,
        ..Is::default()
    });
    assert_eq!(e.stutters(), 0);
    // For hours, so that the clock is far from the counter.
    e.play(3 * 3600, |_| Is::default());
    e.play(1200, beside_the_drive);
    let away = |_| Is {
        away: true,
        ..Is::default()
    };
    assert_eq!(e.stutters(), 30);
    // Elsewhere for a moment, and for a while.
    e.play(8, away);
    e.play(60, |_| Is::default());
    e.play(299, away);
    assert_eq!((e.stutters(), e.told().0), (30, 0));
    e.play(1, away);
    let (times, facts) = e.told();
    assert_eq!(times, 1);
    let name = "At the same time: Cloud Drive used the disk, 24 of 30";
    assert!(facts.contains("Stutters: 30 in 3 hours"), "{facts}");
    assert!(facts.contains(name), "{facts}");
    assert!(facts.contains("While it ran well: Under 1% of the time"));
    // The user comes back: it is the same play, which goes on and is not told again.
    e.play(900, away);
    e.play(1200, beside_the_drive);
    assert_eq!(e.stutters(), 60);
    e.play(400, away);
    e.close();
    assert_eq!((e.stutters(), e.told()), (0, (1, facts)));
    // The next one can be.
    e.play(1300, beside_the_drive);
    e.close();
    assert_eq!(e.told().0, 2);
    e.end();
}

#[test]
fn an_evening_without_stutters_is_silent() {
    let mut e = Evening::new("frames-calm");
    let calm = |i: i64| Is {
        // Looking elsewhere now and then, and something is always busy.
        away: i % 900 < 7,
        drive: i % 30 < 4,
        full: true,
        long: i < 50 || i % 900 == 8,
        ..Is::default()
    };
    e.play(5400, calm);
    assert_eq!(e.stutters(), 0);
    e.close();
    // A few are no reason to say anything.
    e.play(1200, |i| Is {
        long: i % 130 == 129,
        ..Is::default()
    });
    assert_eq!(e.stutters(), 9);
    e.close();
    // Nor are those of a program of which the user says that it is no game.
    e.play(1200, beside_the_drive);
    mark(&e.s, GAME, false);
    e.close();
    // Nor what is not known: events were lost.
    mark(&e.s, GAME, true);
    e.lost = true;
    e.play(1200, beside_the_drive);
    e.close();
    assert_eq!(e.told(), (0, String::new()));
    e.end();
}

#[test]
fn a_pause_ends_a_play_and_only_the_end_of_the_app_tells_it() {
    let mut e = Evening::new("frames-ends");
    let full = |i: i64| Is {
        long: i % 40 == 20,
        full: true,
        ..Is::default()
    };
    e.play(900, full);
    let s = e.s.clone();
    e.w.stop(&s, false);
    assert_eq!((e.stutters(), e.told().0), (0, 0));
    e.play(900, full);
    // Another game begins.
    let game = std::mem::replace(&mut e.game, e.drive);
    e.play(20, |_| Is::default());
    assert_eq!((e.stutters(), e.told().0), (0, 1));
    e.game = game;
    e.play(900, full);
    e.w.stop(&s, true);
    let (times, facts) = e.told();
    assert_eq!(times, 2);
    let want = "Nearly all the time: The graphics memory was full";
    assert!(facts.contains(want), "{facts}");
    e.end();
}

/// What a second of play costs, with 500 apps and at 500 FPS. Nothing is locked for longer than it takes
/// to move the frames out and the result in.
#[test]
#[ignore = "speed measurement; run in a release build"]
fn bench_second_of_a_game() {
    let s = Shared::new(None);
    let mut w = Watch::default();
    let id = lock(&s.apps).intern(GAME);
    w.choose(&s, front(id, Some(true), true), |_, _| false);
    let cur: Vec<Entry> = (0..500u32)
        .map(|i| {
            let mut e = Entry {
                id: id + i,
                ..Entry::default()
            };
            e.v[crate::model::A_CPU] = u64::from(i % 50) * 30;
            e.v[crate::model::A_DISK_R] = u64::from(i % 40) << 20;
            e
        })
        .collect();
    let mut sys = crate::model::SysVals::default();
    sys.v[crate::model::S_DISK_ACT] = Some(9900);
    let dev = pack::encode(&[], true);
    let (apps, mut all) = (HashMap::new(), Vec::new());
    let game = w.rule.game.unwrap();
    for t in 0..3600 {
        let mut end = t * 1000 * MS;
        // Every twentieth second has a long one.
        let mut frames = vec![(0, 2000); 500];
        if t % 20 == 0 {
            frames.truncate(450);
            frames[200].1 = 102_000;
        }
        for f in &mut frames {
            end += i64::from(f.1) * 10;
            f.0 = end;
        }
        let from = Instant::now();
        let now = [(t + 1) * 1000 * MS, (t + 1) * 1000];
        w.measure(&s, game, now, &frames, false, false);
        let now = alerts::Now {
            t: t + 1,
            cores: 16,
            sys: &sys,
            dev: &dev,
            cur: &cur,
            apps: &apps,
            procs: &[],
            net: true,
        };
        w.second(&s, &now, true);
        all.push(from.elapsed());
    }
    // From the second 80 to 3580: the first minute does not count.
    assert_eq!(lock(&s.play).unwrap().stutters.count, 176);
    let mean = all.iter().sum::<Duration>() / all.len() as u32;
    all.sort_unstable();
    println!("{mean:?} a second, the slowest {:?}", all[all.len() - 1]);
    assert!(mean < Duration::from_micros(100) || cfg!(debug_assertions));
}

// ----- What was recorded -----

/// Minutes with frames of app 7 at `ts`, each with `fps`, beside a program that is no game.
fn recorded(dir: &std::path::Path, ts: &[(i64, u64)]) -> crate::db::Db {
    let (db, _) = crate::db::open(dir).unwrap();
    let mut db = db.unwrap();
    let rows: Vec<Row> = ts
        .iter()
        .map(|&(t, fps)| {
            let entry = |id: u32, all: &[(usize, u64)]| {
                let mut e = Entry {
                    id,
                    ..Entry::default()
                };
                for &(i, v) in all.iter().filter(|a| a.1 > 0) {
                    e.v[i] = v;
                    e.mask |= 1 << i;
                }
                e
            };
            // Half of the minute was played, and its slowest frames took 40 ms.
            let play = [
                (A_GPU, 5000),
                (A_FRAMES, fps * 30),
                (A_FRAME_US, 30_000_000 * u64::from(fps > 0)),
                (A_SLOW_US, 40_000 * 30 * u64::from(fps > 0)),
            ];
            Row {
                t,
                apps: pack::encode(&[entry(3, &[(A_GPU, 10)]), entry(7, &play)], true),
                dev: pack::encode(&[], true),
                ..Row::default()
            }
        })
        .collect();
    db.write_rows(Level::M1, &rows).unwrap();
    db
}

#[test]
fn the_last_hour_of_play() {
    let t0 = 1_800_000_000;
    // An evening of 40 minutes, one of 90 with a break of 10, and then an hour without play.
    let first = (0..40).map(|i| (t0 + i * 60, 30));
    let second = (0..100).map(|i| {
        (
            t0 + 86_400 + i * 60,
            if (50..60).contains(&i) { 0 } else { 144 },
        )
    });
    let after = (100..160).map(|i| (t0 + 86_400 + i * 60, 0));
    let all: Vec<_> = first.chain(second).chain(after).collect();
    let dir = test_dir("frames-history");
    let mut db = recorded(&dir, &all);
    let now = t0 + 86_400 + 160 * 60;
    let pts = history(db.conn(), 7, now).unwrap();
    assert_eq!(pts.len(), 60);
    assert!(pts.is_sorted_by_key(|p| p.t));
    assert_eq!(pts[59].t, t0 + 86_400 + 99 * 60);
    assert_eq!(pts[0].t, t0 + 86_400 + 30 * 60);
    assert!(pts
        .iter()
        .all(|p| p.n == 144 * 30 && (p.fps - 144.0).abs() < 1e-9));
    assert!(pts.iter().all(|p| (p.slow_ms - 40.0).abs() < 1e-9));
    // Up to an earlier time, only that evening.
    let pts = history(db.conn(), 7, t0 + 80_000).unwrap();
    assert_eq!((pts.len(), pts[0].fps), (40, 30.0));
    assert!(history(db.conn(), 3, now).unwrap().is_empty());
    assert!(history(db.conn(), 99, now).unwrap().is_empty());
    db.close_clean();
    std::fs::remove_dir_all(&dir).unwrap();
}

/// An app that was never played is looked for in every row there may be.
#[test]
#[ignore = "speed measurement; run in a release build"]
fn bench_history_without_play() {
    let t0 = 1_800_000_000;
    let dir = test_dir("frames-bench");
    let (db, _) = crate::db::open(&dir).unwrap();
    let mut db = db.unwrap();
    let mut entries = Vec::new();
    for id in 1..150 {
        let mut e = Entry {
            id,
            ..Entry::default()
        };
        for i in [0, 1, 2, 3, 8, 9, 10, 15] {
            e.v[i] = 1000 + u64::from(id);
            e.mask |= 1 << i;
        }
        entries.push(e);
    }
    let rows: Vec<Row> = (0..i64::from(MOST_ROWS))
        .map(|i| Row {
            t: t0 + i * 60,
            apps: pack::encode(&entries, true),
            dev: pack::encode(&[], true),
            ..Row::default()
        })
        .collect();
    db.write_rows(Level::M1, &rows).unwrap();
    let begin = Instant::now();
    assert!(history(db.conn(), 7, i64::MAX).unwrap().is_empty());
    println!("{:?}", begin.elapsed());
    db.close_clean();
    std::fs::remove_dir_all(&dir).unwrap();
}

// ----- With administrator rights: cargo test --lib admin_ -- --ignored --test-threads=1 -----

fn listed<S: Source>() -> bool {
    use windows::Win32::System::Diagnostics::Etw::EVENT_TRACE_CONTROL_QUERY;
    #[repr(C)]
    struct Props(EVENT_TRACE_PROPERTIES, [u16; 128]);
    let mut p = Props(EVENT_TRACE_PROPERTIES::default(), [0; 128]);
    p.0.Wnode.BufferSize = size_of::<Props>() as u32;
    p.0.LoggerNameOffset = size_of::<EVENT_TRACE_PROPERTIES>() as u32;
    let none = CONTROLTRACE_HANDLE::default();
    let rc = unsafe { ControlTraceW(none, S::NAME, &mut p.0, EVENT_TRACE_CONTROL_QUERY) };
    rc.is_ok()
}

fn listen_to_us() -> Trace<Frames> {
    let heard = Heard {
        pids: vec![std::process::id()],
        ..Heard::default()
    };
    Trace::start_with(heard).unwrap()
}

/// The buffers reach us once a second.
fn wait() {
    std::thread::sleep(Duration::from_millis(2500));
}

#[test]
#[ignore = "needs admin"]
fn admin_frames_of_an_own_window() {
    let trace = listen_to_us();
    let pictures = Pictures::new();
    pictures.show(100);
    wait();
    let frames = lock(&trace.extra().chains).drain(&mut None);
    let sec = sec(1, frames.iter().map(|f| f.1).collect()).unwrap();
    println!("{sec:?}, lost {:?}", trace.lost());
    assert_eq!(sec.frames, 99);
    assert!((9_000..25_000).contains(&(sec.us / sec.frames)));
    drop(trace);
    assert!(!listed::<Frames>());
}

#[test]
#[ignore = "needs admin"]
fn admin_two_sessions_share_a_provider() {
    let frames = listen_to_us();
    let count = Trace::<probe::Count>::start().unwrap();
    Pictures::new().show(50);
    wait();
    assert_eq!(lock(&frames.extra().chains).drain(&mut None).len(), 49);
    let mine = count.drain().into_iter();
    let mine = mine.filter(|(k, ..)| k.0 == std::process::id() && k.1 == Api::Dxgi);
    assert_eq!(mine.map(|k| k.1).sum::<u64>(), 50);
}

/// Counts every event that reaches it, with our filters or without.
struct Every<const FILTER: bool>;

impl<const FILTER: bool> Source for Every<FILTER> {
    type Key = (u32, u16);
    type Extra = ();
    const NAME: PCWSTR = if FILTER {
        w!("TaskControl-Test-Filter")
    } else {
        w!("TaskControl-Test-All")
    };
    const GUID: GUID = GUID::from_u128(0x1f0a_0000_0000_4000_8000_0000_0000_0000 + FILTER as u128);
    const FLAG: EVENT_TRACE_FLAG = EVENT_TRACE_FLAG(0);
    const MODE: u32 = Frames::MODE;

    fn set_up(session: CONTROLTRACE_HANDLE, _: &()) -> windows::core::Result<()> {
        if FILTER {
            return listen(session, &[std::process::id()]);
        }
        let on = EVENT_CONTROL_CODE_ENABLE_PROVIDER.0;
        for (provider, keyword, _) in WANTED {
            unsafe { EnableTraceEx2(session, &provider, on, 5, keyword, 0, 0, None) }.ok()?;
        }
        Ok(())
    }

    fn event(shared: &etw::Shared<Self>, rec: &EVENT_RECORD, _: &[u8]) {
        let h = &rec.EventHeader;
        if WANTED.iter().any(|w| w.0 == h.ProviderId) {
            shared.add((h.ProviderId.data1, h.EventDescriptor.Id), 1, false);
        }
    }
}

#[test]
#[ignore = "needs admin"]
fn admin_filter_keeps_other_events_out() {
    let all = Trace::<Every<false>>::start().unwrap();
    let some = Trace::<Every<true>>::start().unwrap();
    Pictures::new().show(50);
    wait();
    let (all, some) = (all.drain(), some.drain());
    println!("without a filter {all:?}\nwith our filters {some:?}");
    let n = |of: &[((u32, u16), u64, u64)], id| {
        let mine = of.iter().find(|k| k.0 == (DXGI.data1, id));
        mine.map_or(0, |k| k.1)
    };
    assert!(n(&all, 42) >= 50 && n(&all, 43) >= 50);
    assert_eq!((n(&some, 42), n(&some, 43)), (50, 0));
    let wanted = |k: &(u32, u16)| {
        WANTED
            .iter()
            .any(|w| w.0.data1 == k.0 && w.2.contains(&k.1))
    };
    assert!(some.iter().all(|k| wanted(&k.0)), "{some:?}");
}

#[test]
#[ignore = "needs admin"]
fn admin_left_sessions_are_stopped() {
    // As after a crash: nobody drops them.
    std::mem::forget(listen_to_us());
    std::mem::forget(Trace::<probe::Count>::start().unwrap());
    std::mem::forget(Trace::<crate::stutter::Dpc>::start().unwrap());
    std::mem::forget(etw::NetTrace::start().unwrap());
    std::mem::forget(etw::DiskTrace::start().unwrap());
    let there = || {
        [
            listed::<Frames>(),
            listed::<probe::Count>(),
            listed::<crate::stutter::Dpc>(),
            listed::<etw::Net>(),
            listed::<etw::Disk>(),
        ]
    };
    assert_eq!(there(), [true; 5]);
    // F6: three of ours are system loggers, and run side by side.
    let names = etw::system_loggers();
    let ours = names.iter().filter(|n| n.starts_with("TaskControl-Test-"));
    assert_eq!(ours.count(), 3, "{names:?}");
    etw::stop_all();
    assert_eq!(there(), [false; 5]);
}
