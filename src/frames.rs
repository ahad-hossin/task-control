//! The frame rate of a game.
//!
//! Windows and DirectX report every picture that a program hands over. We only listen to that: the
//! game is never opened, changed or injected into, so nothing here touches its protection either.
//! The trace session runs only while a game is in front.

pub mod known;
pub mod probe;

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use rusqlite::{Connection, Result};
use windows::core::{w, GUID, PCWSTR};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Diagnostics::Etw::{
    EnableTraceEx2, CONTROLTRACE_HANDLE, ENABLE_TRACE_PARAMETERS,
    ENABLE_TRACE_PARAMETERS_VERSION_2, EVENT_CONTROL_CODE_ENABLE_PROVIDER, EVENT_FILTER_DESCRIPTOR,
    EVENT_FILTER_TYPE_EVENT_ID, EVENT_FILTER_TYPE_PID, EVENT_HEADER,
    EVENT_HEADER_FLAG_32_BIT_HEADER, EVENT_RECORD, EVENT_TRACE_FLAG,
    EVENT_TRACE_NO_PER_PROCESSOR_BUFFERING, EVENT_TRACE_REAL_TIME_MODE, TRACE_LEVEL_VERBOSE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongW, GetWindowRect, IsZoomed, GWL_STYLE, WS_CAPTION,
};

use crate::alerts::hang;
use crate::apps::{self, fold, AppKind, AppMeta};
use crate::etw::{self, Source, Trace};
use crate::model::{Level, ProcKey, A_FRAMES, A_FRAME_US, A_GPU, A_SLOW_US, S_GPU};
use crate::pack;
use crate::recorder::{lock, Live as Now, Shared, WriterMsg};
use crate::setup::plain;

use known::Why;

/// The frames of one second of one app.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Sec {
    pub app: u32,
    pub frames: u32,
    /// Time these frames took, in us.
    pub us: u32,
    /// Mean frame time of the slowest 1%, in us.
    pub slow_us: u32,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub enum Live {
    #[default]
    Off,
    /// This game is in front, and its frame rate is not known now.
    Waiting(u32),
    Now(Sec),
    /// The game is played and reports no frames.
    NoFrames(u32),
    /// The frames of this app cannot be read, and why.
    Failed(u32, String),
}

/// Frames of a longer time. The slowest 1% of it is the mean of the slowest 1% of each second (or
/// minute), in which each counts for as long as it was played. That is also what the history has.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Sum {
    frames: f64,
    us: f64,
    slow: f64,
}

impl Sum {
    /// `frames` that took `us`, the slowest 1% of them `slow_us` each.
    pub fn add(&mut self, frames: u32, us: f64, slow_us: f64) {
        self.frames += f64::from(frames);
        self.us += us;
        self.slow += slow_us * us;
    }

    /// Mean time of a frame and of one of the slowest 1%, in us. Not a number without any.
    pub fn means(&self) -> [f64; 2] {
        [self.us / self.frames, self.slow / self.us]
    }
}

/// The game that is played, from when it was taken for one until it has ended or another one is played.
/// It stays while the user is elsewhere for longer than `AWAY`, as when they look at its figures here,
/// and goes on when they are back. Seconds without a frame count for `since`, not for `sum`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Play {
    pub app: u32,
    pub key: ProcKey,
    /// When its frames began to be measured, which is a little after the game was started. Later by the
    /// time in which it was left.
    pub since: Instant,
    /// Since when it is not measured, because the user is elsewhere.
    pub left: Option<Instant>,
    pub sum: Sum,
}

// ----- What the events say -----

const DXGI: GUID = GUID::from_u128(0xca11c036_0102_4a2d_a6ad_f03cfed5d3c9);
const D3D9: GUID = GUID::from_u128(0x783aca0a_790e_4d7f_8451_aa850511c6b9);
const KERNEL: GUID = GUID::from_u128(0x802ec45a_1e99_4b83_9920_87c98277ba9d);
/// Provider, keyword and the events that are wanted of it. The kernel reports whatever reaches the
/// screen, so it also covers Vulkan and OpenGL.
const WANTED: [(GUID, u64, &[u16]); 3] = [
    (DXGI, 0x2, &[42, 55]),
    (D3D9, 0x2, &[1]),
    (KERNEL, 0x800_0000, &[184]),
];
/// `DXGI_PRESENT_TEST`: the program only asks whether it could be seen.
const TEST: u32 = 1;
/// Windows takes no more process IDs in a filter.
const MOST_PIDS: usize = 8;

/// Who has reported a frame.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Api {
    Dxgi,
    D3d9,
    Kernel,
}

/// Who reports the start of a frame, and on which swap chain. `None`: no frame.
fn parse(h: &EVENT_HEADER, data: &[u8]) -> Option<(Api, u64)> {
    let api = match (h.ProviderId, h.EventDescriptor.Id) {
        (DXGI, 42 | 55) => Api::Dxgi,
        (D3D9, 1) => Api::D3d9,
        // Its fields differ from one version to the next, and the process is in the header.
        (KERNEL, 184) => return Some((Api::Kernel, 0)),
        _ => return None,
    };
    // Pointers are as wide as in the program that has written the event.
    let wide = match u32::from(h.Flags) & EVENT_HEADER_FLAG_32_BIT_HEADER {
        0 => 8,
        _ => 4,
    };
    let mut chain = [0u8; 8];
    chain[..wide].copy_from_slice(data.get(..wide)?);
    let flags = u32::from_le_bytes(data.get(wide..wide + 4)?.try_into().ok()?);
    let test = api == Api::Dxgi && flags & TEST != 0;
    (!test).then_some((api, u64::from_le_bytes(chain)))
}

/// Has the session collect the frames of `pids`, or of every program if there are none.
fn listen(session: CONTROLTRACE_HANDLE, pids: &[u32]) -> windows::core::Result<()> {
    for (provider, keyword, ids) in WANTED {
        // Windows cannot filter a provider in the kernel by process.
        let pids = if provider == KERNEL { &[] } else { pids };
        enable(session, &provider, keyword, ids, pids)?;
    }
    Ok(())
}

/// The filters only save work: whoever gets the events looks at process and number again. So one
/// that Windows does not take is left out.
fn enable(
    session: CONTROLTRACE_HANDLE,
    provider: &GUID,
    keyword: u64,
    ids: &[u16],
    pids: &[u32],
) -> windows::core::Result<()> {
    // `EVENT_FILTER_EVENT_ID`: only these (1 and an unused byte), how many, and the numbers.
    let mut only: Vec<u16> = vec![1, ids.len() as u16];
    only.extend(ids);
    let pids = &pids[..pids.len().min(MOST_PIDS)];
    let filter = |ptr: u64, size: usize, kind: u32| EVENT_FILTER_DESCRIPTOR {
        Ptr: ptr,
        Size: size as u32,
        Type: kind,
    };
    let mut filters = Vec::new();
    if !pids.is_empty() {
        let size = size_of_val(pids);
        filters.push(filter(pids.as_ptr() as u64, size, EVENT_FILTER_TYPE_PID));
    }
    let size = size_of_val(&only[..]);
    filters.push(filter(
        only.as_ptr() as u64,
        size,
        EVENT_FILTER_TYPE_EVENT_ID,
    ));
    loop {
        let params = ENABLE_TRACE_PARAMETERS {
            Version: ENABLE_TRACE_PARAMETERS_VERSION_2,
            EnableFilterDesc: filters.as_mut_ptr(),
            FilterDescCount: filters.len() as u32,
            ..Default::default()
        };
        let on = EVENT_CONTROL_CODE_ENABLE_PROVIDER.0;
        let level = TRACE_LEVEL_VERBOSE as u8;
        // SAFETY: `params` and all it leads to outlive the call.
        let rc =
            unsafe { EnableTraceEx2(session, provider, on, level, keyword, 0, 0, Some(&params)) };
        if rc != ERROR_INVALID_PARAMETER || filters.pop().is_none() {
            return rc.ok();
        }
    }
}

// ----- From events to frame times -----

/// In 100 ns, as the time stamps of events. A longer gap is loading or a minimized window.
const LONGEST: i64 = 20_000_000;
const MOST_CHAINS: usize = 64;
/// Of one second. More than any program shows, so that a stop of the drain costs no memory.
const MOST_FRAMES: usize = 20_000;

/// The pictures that one process hands over in one place.
struct Chain {
    key: (u32, Api, u64),
    last: i64,
    /// Frame times since the last drain, in us.
    us: Vec<u32>,
}

#[derive(Default)]
struct Chains(Vec<Chain>);

impl Chains {
    /// A frame began at `t`. Its time is the distance to the one before.
    fn add(&mut self, key: (u32, Api, u64), t: i64) {
        // DirectX and the kernel both report the same frame: then DirectX counts, which knows more.
        let doubled = |c: &Chain| {
            c.key.0 == key.0 && c.key.1 != Api::Kernel && t.saturating_sub(c.last) <= LONGEST
        };
        if key.1 == Api::Kernel && self.0.iter().any(doubled) {
            return;
        }
        let Some(c) = self.0.iter_mut().find(|c| c.key == key) else {
            if self.0.len() < MOST_CHAINS {
                self.0.push(Chain {
                    key,
                    last: t,
                    us: Vec::new(),
                });
            }
            return;
        };
        let gap = t.saturating_sub(c.last);
        if gap <= 0 {
            return;
        }
        c.last = t;
        if gap <= LONGEST && c.us.len() < MOST_FRAMES {
            c.us.push((gap / 10) as u32);
        }
    }

    /// The frame times of the busiest chain since the last call. With as many frames as another
    /// one, that is the one from before (`busiest`), so that the figures do not jump.
    fn drain(&mut self, busiest: &mut Option<(u32, Api, u64)>) -> Vec<u32> {
        let most = self.0.iter_mut();
        let most = most.max_by_key(|c| (c.us.len(), Some(c.key) == *busiest));
        let most = most.filter(|c| !c.us.is_empty());
        let out = most.map(|c| {
            *busiest = Some(c.key);
            std::mem::take(&mut c.us)
        });
        let now = self.0.iter().map(|c| c.last).max().unwrap_or(0);
        self.0.retain(|c| now - c.last <= LONGEST);
        self.0.iter_mut().for_each(|c| c.us.clear());
        out.unwrap_or_default()
    }
}

/// The frames of `app` in a second. `None` without any.
fn sec(app: u32, mut us: Vec<u32>) -> Option<Sec> {
    us.sort_unstable_by_key(|t| std::cmp::Reverse(*t));
    let slowest = us.get(..(us.len() / 100).max(1))?;
    let mean = slowest.iter().map(|t| u64::from(*t)).sum::<u64>() / slowest.len() as u64;
    Some(Sec {
        app,
        frames: us.len() as u32,
        us: us.iter().fold(0, |sum, t| sum.saturating_add(*t)),
        slow_us: mean as u32,
    })
}

/// The frames of a few processes.
pub(crate) struct Frames;

#[derive(Default)]
pub(crate) struct Heard {
    pids: Vec<u32>,
    chains: Mutex<Chains>,
}

impl Source for Frames {
    type Key = u32;
    type Extra = Heard;
    const NAME: PCWSTR = w!("TaskControl-Frames");
    const GUID: GUID = GUID::from_u128(0x5b7d1e94_3c0a_4f6e_a2d8_91c4e7f05b38);
    const FLAG: EVENT_TRACE_FLAG = EVENT_TRACE_FLAG(0);
    // Few events, which need no buffer of their own for each processor.
    const MODE: u32 = EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_NO_PER_PROCESSOR_BUFFERING;

    fn set_up(session: CONTROLTRACE_HANDLE, extra: &Heard) -> windows::core::Result<()> {
        listen(session, &extra.pids)
    }

    fn event(shared: &etw::Shared<Frames>, rec: &EVENT_RECORD, data: &[u8]) {
        let (h, heard) = (&rec.EventHeader, &shared.extra);
        if !heard.pids.contains(&h.ProcessId) {
            return;
        }
        if let Some((api, chain)) = parse(h, data) {
            let mut chains = heard.chains.lock().unwrap_or_else(PoisonError::into_inner);
            chains.add((h.ProcessId, api, chain), h.TimeStamp);
        }
    }
}

// ----- What a game is -----

/// GPU use from which on a full screen is taken for a game, in 0.01%, and for how many of the last
/// seconds. Not in a row: a limited or light game is below it now and then.
const BUSY: u64 = 1500;
const WARM: usize = 5;
const SPAN: usize = 10;
/// How often it is asked again about a program in front of which nothing sure is known: Windows
/// adds a game to its list only after it has started.
const ASK: Duration = Duration::from_secs(5);
/// Pixels that a window may leave free at an edge. Some games do, to stay a window for Windows.
const SLACK: i32 = 2;
/// Seconds without the front after which a game is over, or without a frame until it is given up. A
/// known game is listened to from its start, and can load for long before its first picture.
const AWAY: u32 = 10;
const SILENT: u32 = 60;
/// Seconds after which the last figures are too old to be shown as those of now.
const STALE: u32 = 3;

/// These fill the screen with pictures and are no games, unless the user says so.
const NO_GAMES: [&str; 46] = [
    // Browsers
    "arc",
    "brave",
    "chrome",
    "chromium",
    "duckduckgo",
    "firefox",
    "floorp",
    "iexplore",
    "librewolf",
    "msedge",
    "msedgewebview2",
    "opera",
    "thorium",
    "tor",
    "vivaldi",
    "waterfox",
    "zen",
    // Films and music
    "disneyplus",
    "itunes",
    "kmplayer",
    "kodi",
    "microsoft.media.player",
    "mpc-be",
    "mpc-be64",
    "mpc-hc",
    "mpc-hc64",
    "mpv",
    "netflix",
    "plex",
    "plex htpc",
    "potplayermini",
    "potplayermini64",
    "powerdvd",
    "primevideo",
    "smplayer",
    "spotify",
    "stremio",
    "video.ui",
    "vlc",
    "wmplayer",
    // Calls, talks and recordings
    "discord",
    "ms-teams",
    "obs64",
    "powerpnt",
    "teams",
    "zoom",
];

/// Whether it can be a game when the user has not said so.
fn may_be_game(meta: &AppMeta) -> bool {
    let file = meta.path.rsplit('\\').next().unwrap_or_default();
    let (stem, end) = file.rsplit_once('.').unwrap_or((file, ""));
    !end.eq_ignore_ascii_case("scr") // a screen saver
        && !NO_GAMES.iter().any(|n| n.eq_ignore_ascii_case(stem))
        && !known::is_tool(&meta.path)
        && apps::kind(meta, false) != AppKind::Windows
}

/// Lines `+path` (always a game) and `-path` (never).
const SETTING: &str = "games";

fn mark_in(all: &str, path: &str) -> Option<bool> {
    if all.is_empty() {
        return None;
    }
    let path = fold(path);
    all.lines().find_map(|line| {
        let game = line.starts_with('+');
        let of = line.strip_prefix(['+', '-'])?;
        (fold(of) == path).then_some(game)
    })
}

/// What the user has said about this program. `None`: nothing.
pub fn marked(s: &Shared, path: &str) -> Option<bool> {
    let all = lock(&s.settings);
    mark_in(all.get(SETTING)?, path)
}

/// Notes that this program is a game, or is none.
pub fn mark(s: &Shared, path: &str, game: bool) {
    let mut all = lock(&s.settings);
    let old = all.get(SETTING).cloned().unwrap_or_default();
    let mut new: Vec<&str> = old.lines().filter(|l| mark_in(l, path).is_none()).collect();
    let line = format!("{}{path}", if game { '+' } else { '-' });
    new.push(&line);
    let new = new.join("\n");
    if let Some(w) = s.writer.get() {
        let _ = w.send(WriterMsg::Setting(SETTING.into(), new.clone()));
    }
    // The writer does the same, but can be busy for a while.
    all.insert(SETTING.into(), new);
}

/// Whether the window fills its whole screen.
fn covers(hwnd: isize) -> bool {
    let hwnd = HWND(hwnd as _);
    let (mut r, mut m) = (RECT::default(), MONITORINFO::default());
    m.cbSize = size_of::<MONITORINFO>() as u32;
    // SAFETY: plain questions about a window; none sends it a message, and one that is gone fails.
    unsafe {
        let titled = GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_CAPTION.0 == WS_CAPTION.0;
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        GetWindowRect(hwnd, &mut r).is_ok()
            && GetMonitorInfoW(monitor, &mut m).as_bool()
            && fills(r, m.rcMonitor, titled, IsZoomed(hwnd).as_bool())
    }
}

/// Where the taskbar hides itself, a maximized window covers the screen too, with its frame outside,
/// or leaves it a pixel to come back.
fn fills(r: RECT, screen: RECT, titled: bool, maximized: bool) -> bool {
    let slack = if maximized { 0 } else { SLACK };
    let over = r.left <= screen.left + slack
        && r.top <= screen.top + slack
        && r.right >= screen.right - slack
        && r.bottom >= screen.bottom - slack;
    r == screen || (over && !(titled && maximized))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Game {
    key: ProcKey,
    app: u32,
}

/// The program in front.
#[derive(Clone, Copy, Debug)]
struct Front {
    game: Game,
    /// Whether it is a game, by the user or by `Why::sure`.
    sure: Option<bool>,
    /// It looks like one in this second. `None`: the use of the graphics card is not known.
    likely: Option<bool>,
}

/// Whether what a program does looks like a game. `full`: it fills the screen. `gpu`: its use of the
/// graphics card.
fn likely(why: Option<Why>, full: bool, gpu: Option<u64>) -> Option<bool> {
    let busy = gpu.map(|gpu| gpu >= BUSY);
    match (why, full) {
        (Some(_), true) => Some(true),
        (Some(_), false) | (None, true) => busy,
        (None, false) => Some(false),
    }
}

/// Of a program whose use Windows does not tell us, as with some protected games, that of the whole
/// graphics card.
fn gpu_use(live: &Now, app: u32) -> Option<u64> {
    if live.unknown.gpu {
        return None;
    }
    if live.unknown.gpu_apps.contains(&app) {
        return live.sys_now.v[S_GPU];
    }
    let e = live.now.iter().find(|e| e.id == app);
    Some(e.map_or(0, |e| e.v[A_GPU]))
}

/// Decides which game is played now, and holds no system call.
#[derive(Default)]
struct Rule {
    game: Option<Game>,
    away: u32,
    /// The app in front that looked like a game, for each of the last seconds in which that is known.
    seen: VecDeque<Option<u32>>,
}

impl Rule {
    /// Once a second. `over`: the game has ended or is none any more.
    fn tick(&mut self, front: Option<Front>, over: bool) -> Option<Game> {
        if let Some(game) = self.game {
            let here = front.is_some_and(|f| f.game.app == game.app);
            self.away = if here { 0 } else { self.away + 1 };
            if !over && self.away <= AWAY {
                return self.game;
            }
            *self = Rule::default();
        }
        let likely = front.map_or(Some(false), |f| f.sure.or(f.likely));
        if let Some(likely) = likely {
            self.seen
                .push_back(front.filter(|_| likely).map(|f| f.game.app));
            if self.seen.len() > SPAN {
                self.seen.pop_front();
            }
        }
        let front = front.filter(|_| likely == Some(true))?;
        let app = Some(front.game.app);
        let warm = self.seen.iter().filter(|s| **s == app).count() >= WARM;
        if front.sure == Some(true) || warm {
            self.game = Some(front.game);
        }
        self.game
    }
}

/// Looks for a game and reads its frames. Run by the sampler, once a second.
#[derive(Default)]
pub struct Watch {
    rule: Rule,
    /// Window and process in front.
    front: Option<(isize, u32)>,
    /// When it was last asked about a program that has been in front: see `known::ask`.
    asked: HashMap<ProcKey, Instant>,
    trace: Option<Trace<Frames>>,
    busiest: Option<(u32, Api, u64)>,
    /// A frame has come, and seconds since the last one.
    heard: bool,
    silent: u32,
    /// How often somebody else has ended the session of this game.
    ended: u32,
    /// Games that are not listened to until they start again, and what is said of them.
    given_up: Vec<(ProcKey, Live)>,
}

impl Watch {
    pub fn tick(&mut self, s: &Shared, procs: &HashMap<ProcKey, u32>) -> Option<Sec> {
        self.front = hang::front(self.front);
        let front = self.front.and_then(|f| look(s, procs, f));
        self.asked.retain(|key, _| procs.contains_key(key));
        if let Some(f) = front {
            self.ask(s, &f);
        }
        let game = self.choose(s, front, |key, app| {
            !procs.contains_key(&key) || path(s, app).is_some_and(|p| marked(s, &p) == Some(false))
        });
        self.given_up.retain(|g| procs.contains_key(&g.0));
        let Some(game) = game else {
            // Still told while the user looks at us instead of the game.
            let last = self.given_up.last().map(|g| g.1.clone());
            tell(s, last.unwrap_or_default());
            return None;
        };
        if let Some((_, why)) = self.given_up.iter().find(|g| g.0 == game.key) {
            tell(s, why.clone());
            return None;
        }
        let Some(trace) = &self.trace else {
            self.listen(s, procs, game);
            return None;
        };
        let us = lock(&trace.extra().chains).drain(&mut self.busiest);
        // With events lost, the frames before and after look like one that took long.
        let whole = trace.lost() == Some(0);
        if !trace.is_running() {
            self.trace = None;
            self.ended += 1;
            tell(s, Live::Waiting(game.app));
            if self.ended >= 3 {
                let why = "Another program keeps ending the measurement.";
                self.give_up(s, game, Live::Failed(game.app, why.into()));
            }
            return None;
        }
        self.heard |= !us.is_empty();
        let sec = sec(game.app, us).filter(|_| whole);
        self.silent = if sec.is_some() { 0 } else { self.silent + 1 };
        if let Some(sec) = sec {
            count(s, sec);
        } else if !self.heard && self.silent >= SILENT {
            self.trace = None;
            self.give_up(s, game, Live::NoFrames(game.app));
        } else if self.silent >= STALE {
            tell(s, Live::Waiting(game.app));
        }
        sec
    }

    /// Asks what is known of the program in front, unless that is decided.
    fn ask(&mut self, s: &Shared, front: &Front) {
        let Game { key, app } = front.game;
        let decided = front.sure.is_some() || self.rule.game.is_some_and(|g| g.app == app);
        let last = self.asked.get(&key);
        if decided || last.is_some_and(|t| t.elapsed() < ASK) {
            return;
        }
        if known::ask(s, app, last.is_none()) {
            self.asked.insert(key, Instant::now());
        }
    }

    /// The game of this second, and what that means for the play. `over`: a game has ended or is none
    /// any more.
    fn choose(
        &mut self,
        s: &Shared,
        front: Option<Front>,
        over: impl Fn(ProcKey, u32) -> bool,
    ) -> Option<Game> {
        let before = self.rule.game;
        let ended = before.is_some_and(|g| over(g.key, g.app));
        let game = self.rule.tick(front, ended);
        if game != before {
            self.trace = None;
            (self.heard, self.silent, self.ended) = (false, 0, 0);
        }
        let now = Instant::now();
        let play = *lock(&s.play);
        let play = match (play.filter(|p| !over(p.key, p.app)), game) {
            (Some(p), None) => Some(Play {
                left: p.left.or(Some(now)),
                ..p
            }),
            (Some(p), Some(g)) if p.app == g.app => Some(Play {
                since: p.since + p.left.map_or(Duration::ZERO, |left| now - left),
                left: None,
                ..p
            }),
            (_, game) => game.map(|g| Play {
                app: g.app,
                key: g.key,
                since: now,
                left: None,
                sum: Sum::default(),
            }),
        };
        *lock(&s.play) = play;
        game
    }

    fn listen(&mut self, s: &Shared, procs: &HashMap<ProcKey, u32>, game: Game) {
        // The window's process first: usually it is the one that draws.
        let others = procs
            .iter()
            .filter(|p| *p.1 == game.app && *p.0 != game.key);
        let pids = std::iter::once(game.key.pid).chain(others.map(|p| p.0.pid));
        let heard = Heard {
            pids: pids.take(MOST_PIDS).collect(),
            ..Heard::default()
        };
        (self.busiest, self.silent) = (None, 0);
        match Trace::start_with(heard) {
            Ok(trace) => {
                self.trace = Some(trace);
                tell(s, Live::Waiting(game.app));
            }
            Err(e) => {
                let why = match e.code() == ERROR_ACCESS_DENIED.to_hresult() {
                    true => "Task Control has to run as administrator for this.".into(),
                    false => plain(e),
                };
                self.give_up(s, game, Live::Failed(game.app, why));
            }
        }
    }

    fn give_up(&mut self, s: &Shared, game: Game, why: Live) {
        tell(s, why.clone());
        self.given_up.push((game.key, why));
    }

    /// Ends the session, as for a pause.
    pub fn stop(&mut self, s: &Shared) {
        *self = Watch::default();
        *lock(&s.play) = None;
        tell(s, Live::Off);
    }
}

/// Adds a second to the play, and tells it.
fn count(s: &Shared, sec: Sec) {
    if let Some(play) = lock(&s.play).as_mut() {
        let slow = f64::from(sec.slow_us);
        play.sum.add(sec.frames, f64::from(sec.us), slow);
    }
    tell(s, Live::Now(sec));
}

fn tell(s: &Shared, now: Live) {
    *lock(&s.frames) = now;
}

fn path(s: &Shared, app: u32) -> Option<String> {
    Some(lock(&s.apps).meta(app)?.path.clone())
}

/// What there is to know about the program in front. `None` for one that is not in the list yet.
fn look(s: &Shared, procs: &HashMap<ProcKey, u32>, (hwnd, pid): (isize, u32)) -> Option<Front> {
    let (key, app) = procs.iter().find(|p| p.0.pid == pid)?;
    let game = Game {
        key: *key,
        app: *app,
    };
    let marked = path(s, game.app).and_then(|p| marked(s, &p));
    let can = pid != std::process::id() && lock(&s.apps).meta(game.app).is_some_and(may_be_game);
    let why = known::said(s, game.app).flatten();
    let sure = match (marked, can) {
        (Some(_), _) => marked,
        (None, false) => Some(false),
        (None, true) => why.filter(|w| w.sure()).map(|_| true),
    };
    let likely = match sure {
        Some(_) => sure,
        None => likely(why, covers(hwnd), gpu_use(&lock(&s.live), game.app)),
    };
    Some(Front { game, sure, likely })
}

// ----- What was recorded -----

/// One minute of play.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Pt {
    pub t: i64,
    /// Frames.
    pub n: u32,
    pub fps: f64,
    /// The slowest 1%.
    pub slow_ms: f64,
}

/// Minutes that are read at most: almost three days in which the PC was on.
const MOST_ROWS: u32 = 4096;
/// Minutes of play that are shown, and the longest break between them, in seconds.
const PLAY: usize = 60;
const BREAK: i64 = 1800;

/// The last hour in which `app` was played, up to `to`. Empty: none is known.
pub fn history(c: &Connection, app: u32, to: i64) -> Result<Vec<Pt>> {
    let table = Level::M1.table();
    let sql = format!("SELECT t,apps FROM {table} WHERE t<=?1 ORDER BY t DESC LIMIT ?2");
    let mut stmt = c.prepare_cached(&sql)?;
    let mut rows = stmt.query((to, MOST_ROWS))?;
    let mut out: Vec<Pt> = Vec::new();
    while let Some(r) = rows.next()? {
        // A row that somebody has damaged is one that is not known.
        let (Ok(t), Ok(apps)) = (r.get::<_, i64>(0), r.get::<_, Vec<u8>>(1)) else {
            continue;
        };
        if out.len() >= PLAY || out.last().is_some_and(|p| p.t - t > BREAK) {
            break;
        }
        let apps = pack::decode(&apps).map(|d| d.1).unwrap_or_default();
        let Some(e) = apps.iter().find(|e| e.id == app) else {
            continue;
        };
        let (n, us) = (e.v[A_FRAMES], e.v[A_FRAME_US] as f64);
        if n > 0 && us > 0.0 {
            out.push(Pt {
                t,
                n: n.min(u64::from(u32::MAX)) as u32,
                fps: n as f64 * 1e6 / us,
                slow_ms: e.v[A_SLOW_US] as f64 * 1e3 / us,
            });
        }
    }
    out.reverse();
    Ok(out)
}

/// Stops a trace session that a crash left behind: it outlives its process and goes on costing.
pub fn clean_up() {
    let _ = Trace::<Frames>::stop_orphan();
    let _ = Trace::<probe::Count>::stop_orphan();
}

#[cfg(test)]
mod tests;
