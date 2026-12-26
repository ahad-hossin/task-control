//! App list, search, sort, pause, mini graphs. T18.
//!
//! The functions below are called by `Monitor`; when and in which order is in `monitor.rs`.
//!
//! **Cost.** A tick only marks the rows as old. The next frame takes the apps of the newest second
//! once and makes the rows from them; other frames draw what is there. The mini graphs are kept as
//! about 60 sums per app, to which each new row of the ring is added.
//!
//! **Order.** Nothing moves while Ctrl is held. For `HOLD` after the pointer, the wheel or an
//! arrow key was used in the list, values go on changing but every row keeps its place: rows
//! neither come nor go. So a click hits what the user aimed at, and from then on the selection is
//! the app, wherever its row goes.
//!
//! **Threads.** Icons and the search for windows can take long, so they have threads of their own.
//! They get no reference to the screen and nobody waits for them. An icon thread ends when there
//! is nothing left to load, the other one with the window.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet, VecDeque};
use std::mem::take;
use std::ops::Range as Lines;
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::UI::Input::KeyboardAndMouse::{
    VIRTUAL_KEY, VK_CONTROL, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_NEXT, VK_PRIOR, VK_UP,
};

use crate::apps::{self, AppKind, Registry};
use crate::model::*;
use crate::pack;
use crate::recorder::{lock, Query, Reply, Shared, Unknown};
use crate::ui::gfx::{Align, Font, Gfx, Rect};
use crate::ui::graph::{self, Pt, Scale};
use crate::ui::monitor::{Monitor, Part, View, LIST_IDS, LIST_ROWS};
use crate::ui::theme::{Color, Theme};
use crate::ui::timebar::{app_text, app_value, from_ring, Range};
use crate::ui::widgets::{
    high_contrast_theme, inside, Event, Menu, MenuItem, Role, TextBox, Ui, Widget, SEARCH_ID,
};
use crate::ui::WM_QUERY_DONE;

/// Height of a row at every window size.
pub const ROW_H: f32 = 40.0;

const SORT: u32 = LIST_IDS.start;
const CLEAR: u32 = SORT + 1;
const PAUSED: u32 = SORT + 2;
const NOTE: u32 = SORT + 3;
const BAR: u32 = SORT + 4;
/// Actions of the sort menu, in the order of `SORTS`.
const SORT_BY: u32 = SORT + 8;
/// Group headings, plus the `AppKind`.
const HEAD: u32 = SORT + 16;
const SORTS: [SortBy; 3] = [SortBy::Measure, SortBy::Publisher, SortBy::AppType];

/// How long rows keep their place after the list was used.
const HOLD: Duration = Duration::from_secs(3);
/// DIPs per notch of the wheel.
const NOTCH: f32 = 100.0;
/// Columns of a mini graph.
const COLUMNS: i64 = 60;
/// What the live ring has.
const RING_SECS: i64 = 300;
/// Side of an app icon in DIPs.
const ICON: f32 = 16.0;
/// Most icons kept, 1 KB each at 100% scale.
const MAX_ICONS: usize = 128;
/// The database is asked again this long after it gave no answer.
const RETRY: Duration = Duration::from_secs(10);
/// Icon threads, when files do not answer. Otherwise there is one.
const MAX_LOADERS: usize = 4;

/// One list row.
#[derive(Clone, PartialEq, Debug)]
pub struct RowVm {
    pub app: u32,
    pub name: String,
    pub publisher: String,
    pub path: String,
    pub kind: AppKind,
    /// Value for the current tab: 0.01% of the PC, KiB, bytes per second or a count. `None` is
    /// unknown.
    pub value: Option<u64>,
    pub procs: u32,
    pub running: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SortBy {
    /// Current measure, descending.
    #[default]
    Measure,
    Publisher,
    AppType,
}

/// One line of the list, `ROW_H` high.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Line {
    Head(AppKind),
    /// Index in `State::rows`.
    Row(usize),
}

/// What the list keeps between frames: `Monitor::list`.
#[derive(Default)]
pub struct State {
    snap: Snap,
    /// All apps of `snap`, in order.
    rows: Vec<RowVm>,
    /// What the search leaves of `rows`, with the headings.
    lines: Vec<Line>,
    by: SortBy,
    search: TextBox,
    minis: Minis,
    /// Request ID of the pinned moment, and the level asked.
    moment: Option<(u64, Level)>,
    /// Request ID of the rows for the mini graphs, and the level asked.
    asked: Option<(u64, Level)>,
    /// When the database last gave no answer, which it does while it is being opened.
    failed: Option<Instant>,
    /// The view changed after `asked` was sent.
    ask_again: bool,

    /// There is a newer second than the one in `snap`.
    old: bool,
    /// The rows have to be made again from `snap`.
    changed: bool,
    /// The rows are put in order even if the list was just used.
    resort: bool,
    /// Ctrl is down.
    paused: bool,
    /// When the pointer or a key was last used in the list.
    used: Option<Instant>,

    scroll: f32,
    /// Distance from the top of the scroll bar's thumb to the pointer that drags it.
    drag: Option<f32>,
    /// The app whose row had the focus last, and its line.
    selected: Option<u32>,
    at: usize,
    /// Scroll to the selected row in the next frame.
    reveal: bool,
    /// The selected row was reached by keyboard: it stays in view when the order changes.
    follow: bool,
    /// Widget that gets the focus in the next frame.
    grab: Option<u32>,
    menu: bool,
    /// A frame was drawn since the last tick; none is while the window is minimized.
    drawn: bool,

    icons: HashMap<u32, Icon>,
    frame: u64,
    jobs: Arc<Mutex<Jobs>>,
    /// Wakes the thread that looks for windows.
    look: Option<SyncSender<()>>,
    /// Apps with a window now, and all that had one since this window was opened.
    windowed: HashSet<u32>,
    had_window: HashSet<u32>,
}

impl Drop for State {
    fn drop(&mut self) {
        let mut jobs = lock(&self.jobs);
        jobs.closed = true;
        jobs.want = Vec::new();
        jobs.done = Vec::new();
    }
}

/// Unknown values go last, ties are broken by name. Rows without a publisher go last.
pub fn sort_rows(rows: &mut [RowVm], by: SortBy) {
    rows.sort_by_cached_key(|r| {
        let (value, group, text) = match by {
            SortBy::Measure => (r.value, 0, String::new()),
            SortBy::Publisher => (
                None,
                u8::from(r.publisher.is_empty()),
                r.publisher.to_lowercase(),
            ),
            SortBy::AppType => (None, r.kind as u8, String::new()),
        };
        (Reverse(value), group, text, r.name.to_lowercase())
    });
}

/// Rows whose name, publisher or path contains `query`, without case.
pub fn filter<'a>(rows: &'a [RowVm], query: &str) -> Vec<&'a RowVm> {
    let query = query.to_lowercase();
    let has = |s: &str| s.to_lowercase().contains(&query);
    rows.iter()
        .filter(|r| query.is_empty() || has(&r.name) || has(&r.publisher) || has(&r.path))
        .collect()
}

/// The lines that are at least partly in view.
fn visible_rows(scroll: f32, height: f32, count: usize) -> Lines<usize> {
    let from = (scroll / ROW_H).floor().max(0.0) as usize;
    let to = ((scroll + height) / ROW_H).ceil().max(0.0) as usize;
    from.min(count)..to.min(count)
}

// --- Values ---

/// The apps of one moment.
#[derive(Default)]
struct Snap {
    /// `None` is now.
    at: Option<i64>,
    apps: Vec<Entry>,
    /// Seconds of recording that sums are over.
    secs: u32,
    unknown: Unknown,
    /// Apps that run now, while `at` is in the past.
    running: HashSet<u32>,
}

/// True for what a row holds as the sum of its seconds.
fn is_sum(measure: Measure) -> bool {
    matches!(measure, Measure::Disk | Measure::Net | Measure::Power)
}

fn value_of(measure: Measure, e: &Entry, snap: &Snap) -> Option<u64> {
    let known = match measure {
        Measure::Net => !snap.unknown.net,
        Measure::Gpu => !snap.unknown.gpu && !snap.unknown.gpu_apps.contains(&e.id),
        Measure::Power => !snap.unknown.energy,
        _ => true,
    };
    known.then(|| app_value(e, measure, snap.secs))
}

/// 0 for an everyday value, 1 for a high and 2 for a very high one.
fn heat(measure: Measure, v: u64) -> usize {
    let (high, very) = match measure {
        Measure::Cpu | Measure::Gpu | Measure::Temp => (500, 2000),
        Measure::Mem => (300 << 10, 1 << 20),
        Measure::Disk | Measure::Net => (1 << 20, 10 << 20),
        Measure::Procs => (10, 50),
        Measure::Power => (50, 200), // 5 and 20 W
    };
    usize::from(v >= high) + usize::from(v >= very)
}

// --- Mini graphs ---

/// A stored row, as far as the mini graphs need it.
struct Second {
    t: i64,
    /// Seconds covered.
    n: u32,
    gpu_known: bool,
    energy_known: bool,
    apps: Vec<u8>,
}

impl From<&Row> for Second {
    fn from(row: &Row) -> Second {
        Second {
            t: row.t,
            n: row.sys.n,
            gpu_known: row.sys.v[S_GPU].is_some(),
            energy_known: row.sys.v[S_E_CPU].is_some(),
            apps: row.apps.clone(),
        }
    }
}

/// The values of one measure per app, summed up in columns of equal length.
#[derive(Default)]
struct Minis {
    /// Seconds per column.
    width: i64,
    /// Number of each column, which is its start divided by `width`, and the seconds recorded.
    columns: VecDeque<(i64, u32)>,
    apps: HashMap<u32, Sums>,
    /// Shown range.
    span: (i64, i64),
    /// `t` of the newest row looked at in the ring, `i64::MIN` if it was empty. `None` while the
    /// database is asked.
    seen: Option<i64>,
}

#[derive(Default)]
struct Sums {
    /// Memory or processes since the app was last named: see `rollup`.
    last: u64,
    /// One for each of `Minis::columns`.
    sums: VecDeque<f32>,
}

impl Minis {
    fn new(span: (i64, i64), step: i64) -> Minis {
        Minis {
            width: ((span.1 - span.0 + COLUMNS - 1) / COLUMNS).max(step),
            span,
            ..Minis::default()
        }
    }

    /// Adds rows in order of time. `carry` is true for rows of one second, where an app that is
    /// not named has the memory and processes it had; for that, the rows can start before `from`.
    /// `off` says that the values are unknown now, and so were in a row without any.
    fn feed(&mut self, rows: &[Second], measure: Measure, carry: bool, from: i64, off: bool) {
        let keeps = match measure {
            Measure::Mem => 1 << A_MEM,
            Measure::Procs => 1 << A_PROCS,
            _ => 0,
        };
        let carry = carry && keeps != 0;
        if carry && self.seen.is_none() {
            // The first rows may name few apps: those of the first whole list ran before it too.
            let whole = rows.iter().find_map(|r| {
                let (full, list) = pack::decode(&r.apps).ok()?;
                full.then_some(list)
            });
            for e in whole.unwrap_or_default() {
                self.sums(e.id).last = app_value(&e, measure, 1);
            }
        }
        for row in rows {
            let Ok((full, list)) = pack::decode(&row.apps) else {
                continue; // unknown, which is a gap
            };
            if carry {
                if full {
                    self.apps.values_mut().for_each(|a| a.last = 0);
                }
                for e in &list {
                    let gone = e.mask >> A_PROCS & 1 == 1 && e.v[A_PROCS] == 0;
                    if gone || e.mask & keeps != 0 {
                        self.sums(e.id).last = app_value(e, measure, 1);
                    }
                }
            }
            let none = list.iter().all(|e| app_value(e, measure, 1) == 0);
            let known = match measure {
                Measure::Gpu => row.gpu_known,
                Measure::Power => row.energy_known,
                _ => true,
            };
            if row.t < from || !known || off && none {
                continue;
            }
            let column = row.t.div_euclid(self.width.max(1));
            if self.columns.back().is_none_or(|c| c.0 < column) {
                self.columns.push_back((column, 0));
                for app in self.apps.values_mut() {
                    app.sums.push_back(0.0);
                }
            }
            if let Some(c) = self.columns.back_mut() {
                c.1 += row.n;
            }
            let weight = if is_sum(measure) { 1.0 } else { row.n as f32 };
            let add = |app: &mut Sums, v: u64| {
                if let Some(sum) = app.sums.back_mut() {
                    *sum += v as f32 * weight;
                }
            };
            if carry {
                self.apps.values_mut().for_each(|a| add(a, a.last));
            } else {
                for e in &list {
                    add(self.sums(e.id), app_value(e, measure, 1));
                }
            }
        }
    }

    fn sums(&mut self, app: u32) -> &mut Sums {
        let columns = self.columns.len();
        self.apps.entry(app).or_insert_with(|| Sums {
            last: 0,
            sums: std::iter::repeat_n(0.0, columns).collect(),
        })
    }

    /// Moves to another range and drops what is before it.
    fn slide(&mut self, span: (i64, i64)) {
        self.span = span;
        let out = |c: &(i64, u32)| (c.0 + 1).saturating_mul(self.width) <= span.0;
        let gone = self.columns.iter().take_while(|c| out(c)).count();
        if gone > 0 {
            self.columns.drain(..gone);
            self.apps.retain(|_, a| {
                a.sums.drain(..gone);
                a.last != 0 || a.sums.iter().any(|v| *v != 0.0)
            });
        }
    }

    /// The graph of an app, between a marker at each end of the range.
    fn points(&self, app: u32) -> Vec<Pt> {
        let (from, to) = self.span;
        let mark = |t| Pt { t, ..Pt::default() };
        let sums = self.apps.get(&app).map(|a| &a.sums);
        let mut out = Vec::with_capacity(self.columns.len() + 2);
        out.push(mark(from));
        for (i, &(column, n)) in self.columns.iter().enumerate() {
            let t = column.saturating_mul(self.width).max(from);
            let end = (column + 1).saturating_mul(self.width).min(to);
            if n > 0 && t < end {
                let sum = sums.and_then(|s| s.get(i)).copied().unwrap_or(0.0);
                let avg = f64::from(sum) / f64::from(n);
                let n = (end - t) as u32;
                let peak = avg;
                out.push(Pt { t, avg, peak, n });
            }
        }
        out.push(mark(to));
        out
    }
}

/// Where the mini graphs of a range come from. Seconds only for ten minutes: `Db::rows` gives all
/// of them, while a longer range at a coarser level is never more than `max_rows`.
fn level_for(span: i64) -> Level {
    match span {
        ..=600 => Level::S1,
        601..=2_592_000 => Level::M1,
        _ => Level::M5,
    }
}

fn next_level(level: Level) -> Option<Level> {
    match level {
        Level::S1 => Some(Level::M1),
        Level::M1 => Some(Level::M5),
        Level::M5 => None,
    }
}

/// True when per-app values of `measure` are missing now for every app.
fn is_off(measure: Measure, unknown: &Unknown) -> bool {
    match measure {
        Measure::Net => unknown.net,
        Measure::Gpu => unknown.gpu,
        Measure::Power => unknown.energy,
        _ => false,
    }
}

/// Starts the mini graphs over, after the view has changed.
fn reload_minis(m: &mut Monitor) {
    let (span, first) = (m.visible(), lock(&m.shared.live).ring.front().map(|r| r.t));
    let live = matches!(m.view.range, Range::Live(secs) if secs <= RING_SECS);
    if live || first.is_some_and(|t| t <= span.0) {
        m.list.asked = None;
        fill_minis(m, &[], Level::S1);
    } else {
        // Until the answer is there, what is known of the range stays.
        m.list.minis.slide(span);
        m.list.minis.seen = None;
        if m.list.asked.is_some() {
            m.list.ask_again = true; // one at a time: a drag changes the range quickly
        } else {
            ask_rows(m, level_for(span.1.saturating_sub(span.0)));
        }
    }
}

fn ask_rows(m: &mut Monitor, level: Level) {
    let (from, to) = m.visible();
    let query = Query::Rows {
        level,
        from,
        to,
        max_rows: 2 * COLUMNS as u32,
    };
    m.list.ask_again = false;
    m.list.asked = m.ask(Part::List, query).map(|id| (id, level));
    if m.list.asked.is_none() {
        fill_minis(m, &[], Level::S1);
    }
}

/// Makes the mini graphs from stored rows and then from the ring.
fn fill_minis(m: &mut Monitor, rows: &[Row], level: Level) {
    let (measure, span) = (m.view.measure, m.visible());
    let after = rows.last().map_or(i64::MIN, |r| r.t + level.secs());
    let (ring, seen, off) = {
        let live = lock(&m.shared.live);
        let ring = live.ring.iter().filter(|r| r.t < span.1);
        let ring: Vec<Second> = ring.map(Second::from).collect();
        let seen = live.ring.back().map(|r| r.t);
        (ring, seen, is_off(measure, &live.unknown))
    };
    let mut minis = Minis::new(span, level.secs());
    let rows: Vec<Second> = rows.iter().map(Second::from).collect();
    minis.feed(&rows, measure, level == Level::S1, i64::MIN, false);
    minis.feed(&ring, measure, true, after, off);
    minis.slide(span);
    minis.seen = Some(seen.unwrap_or(i64::MIN));
    m.list.minis = minis;
}

// --- Rows ---

/// Brings the rows up to date. Called for each frame, but does something only after a change.
fn update(m: &mut Monitor) {
    // A change of the view shows also while the list is paused.
    if m.list.old && (!m.list.paused || m.list.resort) {
        if m.list.failed.is_some_and(|t| t.elapsed() > RETRY) {
            m.list.failed = None;
            reload_minis(m);
            if let Some(t) = m.view.pinned.filter(|_| m.list.rows.is_empty()) {
                load_moment(m, t);
            }
        }
        m.list.old = false;
        m.list.changed = true;
        take_second(m);
    }
    if take(&mut m.list.changed) {
        m.list.build(&m.shared, m.view.measure);
    }
}

/// Takes the values of the newest second.
fn take_second(m: &mut Monitor) {
    let (measure, span) = (m.view.measure, m.visible());
    let shared = m.shared.clone();
    let s = &mut m.list;
    let mut fresh = Vec::new();
    let mut lost = false;
    let off;
    {
        let live = lock(&shared.live);
        if m.view.pinned.is_none() {
            s.snap.at = None;
            s.snap.apps.clone_from(&live.now);
            s.snap.secs = 1;
            s.snap.unknown.net = live.unknown.net;
            s.snap.unknown.gpu = live.unknown.gpu;
            s.snap.unknown.energy = live.unknown.energy;
            let blind = &mut s.snap.unknown.gpu_apps;
            blind.clone_from(&live.unknown.gpu_apps);
        } else {
            s.snap.running.clear();
            s.snap.running.extend(live.now.iter().map(|e| e.id));
        }
        off = is_off(measure, &live.unknown);
        if let Some(seen) = s.minis.seen {
            let newer = live.ring.iter().rev().take_while(|r| r.t != seen);
            fresh.extend(newer.map(Second::from));
            // The clock was set back, or the window was minimized for longer than the ring is.
            lost = fresh.len() == live.ring.len() && seen != i64::MIN
                || fresh.windows(2).any(|w| w[0].t <= w[1].t)
                || fresh.last().is_some_and(|r| r.t < seen);
        }
    }
    if lost || s.minis.seen.is_none() && s.asked.is_none() {
        return reload_minis(m); // also for the first second
    }
    fresh.reverse();
    if let Some(last) = fresh.last() {
        s.minis.seen = Some(last.t);
    }
    fresh.retain(|r| r.t < span.1);
    s.minis.feed(&fresh, measure, true, i64::MIN, off);
    s.minis.slide(span);
}

/// Shows the pinned moment: from the ring if it is there, or else from the database.
fn load_moment(m: &mut Monitor, t: i64) {
    if let Some((row, apps)) = from_ring(m, t, true) {
        m.list.moment = None;
        m.list.set_moment(t, Some((&row, apps)));
    } else {
        ask_moment(m, Level::S1, t);
    }
}

fn ask_moment(m: &mut Monitor, level: Level, t: i64) {
    let id = m.ask(Part::List, Query::Moment { level, t });
    m.list.moment = id.map(|id| (id, level));
    if id.is_none() {
        m.list.set_moment(t, None);
    }
}

fn new_row(app: u32, reg: &Registry) -> RowVm {
    let meta = reg.meta(app).cloned().unwrap_or_default();
    RowVm {
        app,
        kind: apps::kind(&meta.path, false),
        name: meta.name,
        publisher: meta.publisher,
        path: meta.path,
        value: None,
        procs: 0,
        running: false,
    }
}

impl State {
    fn note_failure(&mut self, reply: &Reply) {
        if *reply == Reply::Failed {
            self.failed = Some(Instant::now());
        }
    }

    /// `None` when nothing was recorded at that time.
    fn set_moment(&mut self, t: i64, moment: Option<(&Row, Vec<Entry>)>) {
        let (sys, apps) = moment.map_or(Default::default(), |(r, apps)| (r.sys.clone(), apps));
        self.snap.at = Some(t);
        self.snap.apps = apps;
        self.snap.secs = sys.n;
        self.snap.unknown = Unknown {
            gpu: sys.v[S_GPU].is_none(),
            energy: sys.v[S_E_CPU].is_none(),
            ..Unknown::default()
        };
        self.changed = true;
        self.resort = true;
        self.old = true; // which of them run now
    }

    fn build(&mut self, shared: &Shared, measure: Measure) {
        let resort = take(&mut self.resort);
        let used = self.used.is_some_and(|t| t.elapsed() < HOLD);
        let hold = used && !resort && !self.rows.is_empty();
        let snap = &self.snap;
        let set = |row: &mut RowVm, e: &Entry| {
            row.value = value_of(measure, e, snap);
            row.procs = e.v[A_PROCS].try_into().unwrap_or(u32::MAX);
            row.running = snap.at.is_none() || snap.running.contains(&e.id);
        };
        if hold {
            let now: HashMap<u32, &Entry> = snap.apps.iter().map(|e| (e.id, e)).collect();
            for row in &mut self.rows {
                match now.get(&row.app) {
                    Some(e) => set(row, e),
                    None => (row.value, row.procs, row.running) = (Some(0), 0, false),
                }
            }
            return;
        }
        let before = self.line_of(self.selected).filter(|_| self.follow);
        let mut old: HashMap<u32, RowVm> = self.rows.drain(..).map(|r| (r.app, r)).collect();
        {
            let reg = lock(&shared.apps);
            for e in &snap.apps {
                if e.id >= LIST_ROWS.end - LIST_ROWS.start {
                    continue; // has no widget ID
                }
                let mut row = old.remove(&e.id).unwrap_or_else(|| new_row(e.id, &reg));
                set(&mut row, e);
                // The name arrives some time after the app has started.
                if let Some(meta) = reg.meta(e.id) {
                    for (to, from) in [
                        (&mut row.name, &meta.name),
                        (&mut row.publisher, &meta.publisher),
                    ] {
                        if to != from {
                            to.clone_from(from);
                        }
                    }
                }
                if row.kind != AppKind::Windows {
                    let window = self.windowed.contains(&e.id)
                        || !row.running && self.had_window.contains(&e.id);
                    row.kind = if window {
                        AppKind::App
                    } else {
                        AppKind::Background
                    };
                }
                self.rows.push(row);
            }
        }
        sort_rows(&mut self.rows, self.by);
        self.relist();
        if let (Some(from), Some(to)) = (before, self.line_of(self.selected)) {
            self.scroll += (to as f32 - from as f32) * ROW_H;
        }
    }

    /// Makes the lines from the rows, after either the rows or the search have changed.
    fn relist(&mut self) {
        self.lines.clear();
        let mut all = self.rows.iter().enumerate();
        let mut head = None;
        for hit in filter(&self.rows, self.search.text.trim()) {
            if self.by == SortBy::AppType && head != Some(hit.kind) {
                head = Some(hit.kind);
                self.lines.push(Line::Head(hit.kind));
            }
            let at = all.find(|(_, r)| std::ptr::eq(*r, hit));
            self.lines.extend(at.map(|(i, _)| Line::Row(i)));
        }
        if let Some(at) = self.line_of(self.selected) {
            self.at = at;
        }
    }

    fn line_of(&self, app: Option<u32>) -> Option<usize> {
        self.stops().find(|s| Some(s.1) == app).map(|s| s.0)
    }

    /// Line and app of each row.
    fn stops(&self) -> impl DoubleEndedIterator<Item = (usize, u32)> + '_ {
        let row = |(at, line): (usize, &Line)| match line {
            Line::Row(i) => Some((at, self.rows[*i].app)),
            Line::Head(_) => None,
        };
        self.lines.iter().enumerate().filter_map(row)
    }

    fn select(&mut self, app: u32) {
        self.selected = Some(app);
        if let Some(at) = self.line_of(self.selected) {
            self.at = at;
        }
        self.reveal = true;
    }

    /// Moves the selection by a key. False when it is none of those keys or there are no rows.
    fn step(&mut self, vk: VIRTUAL_KEY, list: Rect, entering: bool) -> bool {
        let stops: Vec<(usize, u32)> = self.stops().collect();
        let Some(last) = stops.len().checked_sub(1) else {
            return false;
        };
        let page = ((list.h / ROW_H) as usize).saturating_sub(1).max(1);
        let first_seen = (self.scroll / ROW_H).ceil() as usize;
        let here = stops.iter().position(|s| Some(s.1) == self.selected);
        // Without a selection a key goes to where the list is, or to where the app was.
        let near = |line: usize| stops.iter().position(|s| s.0 >= line).unwrap_or(last);
        let to = match (vk, here) {
            (VK_HOME, _) => 0,
            (VK_END, _) => last,
            (VK_DOWN | VK_NEXT, _) if entering => 0,
            (VK_DOWN, Some(i)) => (i + 1).min(last),
            (VK_NEXT, Some(i)) => (i + page).min(last),
            (VK_UP, Some(i)) => i.saturating_sub(1),
            (VK_PRIOR, Some(i)) => i.saturating_sub(page),
            (VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT, None) if self.selected.is_some() => {
                near(self.at)
            }
            (VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT, None) => near(first_seen),
            _ => return false,
        };
        self.select(stops[to].1);
        self.grab = Some(LIST_ROWS.start + stops[to].1);
        self.follow = true;
        self.used = Some(Instant::now());
        true
    }

    /// True when the search text has changed.
    fn searched(&mut self, before: &str) -> bool {
        let changed = self.search.text != before;
        if changed {
            self.scroll = 0.0;
            self.follow = false;
            self.relist();
        }
        changed
    }

    fn clear_search(&mut self) -> bool {
        let before = self.search.text.clone();
        self.search.clear();
        self.searched(&before)
    }

    fn most(&self, list: Rect) -> f32 {
        (self.lines.len() as f32 * ROW_H - list.h).max(0.0)
    }

    /// Track of the scroll bar, and top and height of its thumb. `None` when everything fits.
    fn bar(&self, list: Rect) -> Option<(Rect, f32, f32)> {
        let most = self.most(list);
        if most <= 0.0 || list.h < 40.0 {
            return None;
        }
        // In the margin at the right of the list.
        let track = rect(list.x + list.w + 3.0, list.y, 12.0, list.h);
        let h = (list.h * list.h / (most + list.h)).max(24.0);
        let y = track.y + (track.h - h) * (self.scroll / most).clamp(0.0, 1.0);
        Some((track, y, h))
    }

    /// The mouse is dragging the scroll bar.
    pub fn dragged(&self) -> bool {
        self.drag.is_some()
    }

    fn drag_to(&mut self, y: f32, grip: f32, list: Rect) {
        if let Some((track, _, h)) = self.bar(list) {
            let part = (y - grip - track.y) / (track.h - h).max(1.0);
            self.scroll = part.clamp(0.0, 1.0) * self.most(list);
            self.follow = false;
        }
    }
}

// --- Events ---

/// True when the screen must be redrawn. For a `Key`, also that nobody else shall use it.
pub fn on_event(m: &mut Monitor, ev: &Event) -> bool {
    let (list, focus) = (m.layout.list, m.focus);
    let s = &mut m.list;
    match *ev {
        Event::Tick => {
            s.old = true;
            if take(&mut s.drawn) {
                s.look_for_windows(&m.shared);
            }
            false // the next frame does the work, and there is one if there is a new row
        }
        Event::QueryDone => s.take_results(),
        Event::Action(SORT) => {
            s.menu = true;
            true
        }
        Event::Action(CLEAR) => {
            s.grab = Some(SEARCH_ID);
            s.clear_search()
        }
        Event::Action(a) => {
            let Some(by) = a.checked_sub(SORT_BY).and_then(|i| SORTS.get(i as usize)) else {
                return false;
            };
            s.by = *by;
            s.scroll = 0.0;
            s.follow = false;
            s.changed = true;
            s.resort = true;
            true
        }
        Event::Focus(id) => {
            let row = id.filter(|id| LIST_ROWS.contains(id));
            if let Some(id) = row {
                s.select(id - LIST_ROWS.start);
                s.follow = true;
            }
            row.is_some()
        }
        Event::Key { vk, ctrl, .. } => {
            let vk = VIRTUAL_KEY(vk);
            if vk == VK_CONTROL {
                return !std::mem::replace(&mut s.paused, true);
            }
            if !ctrl {
                s.paused = false; // its release was not seen
            }
            let in_search = focus == Some(SEARCH_ID);
            let in_rows = focus.is_none_or(|id| LIST_ROWS.contains(&id));
            if vk == VK_ESCAPE {
                return s.clear_search();
            }
            let into = in_search && matches!(vk, VK_DOWN | VK_NEXT);
            if in_rows || into {
                return s.step(vk, list, into);
            }
            in_search && s.typed(ev)
        }
        Event::Char(_) => focus == Some(SEARCH_ID) && s.typed(ev),
        Event::KeyUp { vk } => {
            let was = vk == VK_CONTROL.0 && take(&mut s.paused);
            s.old |= was;
            was
        }
        Event::Wheel { x, y, delta } => {
            let over = y >= m.layout.search.y && y < list.y + list.h && x >= 0.0;
            if over {
                s.used = Some(Instant::now());
                s.follow = false;
                s.scroll = (s.scroll - delta * NOTCH).clamp(0.0, s.most(list));
            }
            over
        }
        Event::MouseDown { x, y } => {
            // The row under the pointer has just got the focus. It must not move away from it.
            s.reveal = false;
            s.follow = false;
            if inside(list, x, y) {
                s.used = Some(Instant::now());
            }
            let Some((_, top, h)) = s.bar(list).filter(|b| inside(b.0, x, y)) else {
                return false;
            };
            let grip = if (top..top + h).contains(&y) {
                y - top
            } else {
                h / 2.0
            };
            s.drag = Some(grip);
            s.drag_to(y, grip, list);
            true
        }
        Event::MouseMove { x, y } => {
            if inside(list, x, y) {
                s.used = Some(Instant::now());
            }
            if let Some(grip) = s.drag {
                s.drag_to(y, grip, list);
            }
            s.drag.is_some()
        }
        Event::MouseUp { .. } | Event::MouseLeave => s.drag.take().is_some(),
    }
}

/// The answer to a query asked with `Part::List`. True when the screen must be redrawn.
pub fn on_reply(m: &mut Monitor, id: u64, reply: Reply) -> bool {
    if let Some((_, level)) = m.list.moment.filter(|q| q.0 == id) {
        m.list.moment = None;
        let Some(t) = m.view.pinned else {
            return false;
        };
        match (reply, next_level(level)) {
            (Reply::Moment(Some((row, apps))), _) => m.list.set_moment(t, Some((&row, apps))),
            // Seconds are kept for a short time only, and a coarser row may cover the gap.
            (Reply::Moment(None), Some(next)) => {
                ask_moment(m, next, t);
                return m.list.changed;
            }
            (reply, _) => {
                m.list.set_moment(t, None);
                m.list.note_failure(&reply);
            }
        }
        return true;
    }
    if let Some((_, level)) = m.list.asked.filter(|q| q.0 == id) {
        m.list.asked = None;
        if m.list.ask_again {
            reload_minis(m);
            return false;
        }
        match (reply, next_level(level)) {
            (Reply::Rows(rows), Some(next)) if rows.is_empty() => {
                ask_rows(m, next);
                return false;
            }
            (Reply::Rows(rows), _) => fill_minis(m, &rows, level),
            (reply, _) => {
                fill_minis(m, &[], level);
                m.list.note_failure(&reply);
            }
        }
        return true;
    }
    false
}

/// `m.view` has changed from `old`, whoever changed it.
pub fn view_changed(m: &mut Monitor, old: &View) {
    let view = m.view;
    if view.measure != old.measure {
        m.list.minis = Minis::default();
        m.list.changed = true;
        m.list.resort = true;
        m.list.follow = false;
    }
    if (view.measure, view.range) != (old.measure, old.range) {
        reload_minis(m);
    }
    if view.pinned != old.pinned {
        m.list.moment = None;
        m.list.resort = true;
        match view.pinned {
            Some(t) => load_moment(m, t),
            None => m.list.old = true,
        }
    }
}

impl State {
    fn typed(&mut self, ev: &Event) -> bool {
        let before = self.search.text.clone();
        let used = self.search.on_event(ev);
        self.searched(&before) || used
    }
}

// --- Threads ---

struct Icon {
    /// Side in pixels.
    px: u32,
    /// `None` for a file without an icon.
    bgra: Option<Vec<u8>>,
    /// Number of the last frame that needed it.
    used: u64,
}

/// What the screen and its threads pass on to each other.
#[derive(Default)]
struct Jobs {
    /// App, path and side in pixels of the icons to load, the last one first.
    want: Vec<(u32, String, u32)>,
    /// Apps whose icon is being loaded.
    busy: Vec<u32>,
    /// Icon threads.
    loaders: usize,
    done: Vec<(u32, u32, Option<Vec<u8>>)>,
    /// When a thread last took an icon to load.
    taken: Option<Instant>,
    /// Apps with a window, when that has changed.
    windowed: Option<HashSet<u32>>,
    /// The screen is gone.
    closed: bool,
}

/// Loads icons until none is wanted.
fn load_icons(jobs: &Mutex<Jobs>, shared: &Shared, load: fn(&str, u32) -> Option<Vec<u8>>) {
    loop {
        let (app, path, px) = {
            let mut jobs = lock(jobs);
            let Some(job) = jobs.want.pop() else {
                jobs.loaders -= 1;
                return;
            };
            jobs.busy.push(job.0);
            jobs.taken = Some(Instant::now());
            job
        };
        let icon = load(&path, px);
        let mut jobs = lock(jobs);
        jobs.busy.retain(|b| *b != app);
        if jobs.closed {
            continue; // nothing is wanted any more
        }
        jobs.done.push((app, px, icon));
        // Otherwise the screen has been told and has not looked yet.
        if jobs.done.len() == 1 {
            shared.post(WM_QUERY_DONE);
        }
    }
}

impl State {
    /// Has the icons in `want` loaded instead of the ones asked for before.
    fn want_icons(&mut self, shared: &Arc<Shared>, want: Vec<(u32, String, u32)>) {
        let mut jobs = lock(&self.jobs);
        jobs.want = want;
        let Jobs {
            want, busy, done, ..
        } = &mut *jobs;
        want.retain(|w| !busy.contains(&w.0) && done.iter().all(|d| (d.0, d.1) != (w.0, w.2)));
        // One thread is enough unless a file does not answer.
        let stuck = || (jobs.taken).is_none_or(|t| t.elapsed() > Duration::from_secs(1));
        let n = jobs.loaders;
        if jobs.want.is_empty() || n >= MAX_LOADERS || n > 0 && !stuck() {
            return;
        }
        jobs.loaders += 1;
        drop(jobs);
        let (jobs, shared) = (self.jobs.clone(), shared.clone());
        let run = move || load_icons(&jobs, &shared, apps::icon_bgra);
        let thread = thread::Builder::new().name("icons".into());
        if thread.spawn(run).is_err() {
            lock(&self.jobs).loaders -= 1; // the next frame tries again
        }
    }

    /// Has the thread look which apps have a window. It ends when `look` is dropped.
    fn look_for_windows(&mut self, shared: &Arc<Shared>) {
        if self.look.is_none() {
            let (tx, rx) = sync_channel(1);
            let (jobs, shared) = (self.jobs.clone(), shared.clone());
            let run = move || {
                let mut last = None;
                while rx.recv().is_ok() {
                    let pids = apps::windows_pids();
                    let ids: HashSet<u32> = {
                        let live = lock(&shared.live);
                        let with = live.procs.iter().filter(|p| pids.contains(&p.0.pid));
                        with.map(|p| *p.1).collect()
                    };
                    if last.as_ref() != Some(&ids) {
                        lock(&jobs).windowed = Some(ids.clone());
                        last = Some(ids);
                        shared.post(WM_QUERY_DONE);
                    }
                }
            };
            let thread = thread::Builder::new().name("app windows".into());
            self.look = thread.spawn(run).ok().map(|_| tx);
        }
        if let Some(look) = &self.look {
            let _ = look.try_send(()); // full when it is still at it
        }
    }

    /// Takes what the threads have found. True when something is new.
    fn take_results(&mut self) -> bool {
        let (done, windowed) = {
            let mut jobs = lock(&self.jobs);
            (take(&mut jobs.done), jobs.windowed.take())
        };
        let new = !done.is_empty() || windowed.is_some();
        for (app, px, bgra) in done {
            while self.icons.len() >= MAX_ICONS {
                let oldest = self.icons.iter().min_by_key(|i| i.1.used);
                let Some(app) = oldest.map(|i| *i.0) else {
                    break;
                };
                self.icons.remove(&app);
            }
            let used = self.frame;
            self.icons.insert(app, Icon { px, bgra, used });
        }
        if let Some(ids) = windowed {
            self.resort |= self.windowed.is_empty(); // the first answer
            self.had_window.extend(&ids);
            self.windowed = ids;
            self.changed = !self.paused;
            self.old |= self.paused;
        }
        new
    }
}

// --- Drawing ---

const fn font(size: u8, weight: u16) -> Font {
    Font { size, weight }
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect { x, y, w, h }
}

/// Outline that stands in for a fill in high contrast mode.
fn edge(t: &Theme) -> Option<(Color, f32)> {
    high_contrast_theme(t).then_some((t.text, 1.0))
}

/// `a` with `part` of `b` in it.
fn mix(a: Color, b: Color, part: f32) -> Color {
    let channel = |shift: u32| {
        let (a, b) = ((a.0 >> shift & 0xFF) as f32, (b.0 >> shift & 0xFF) as f32);
        ((a + (b - a) * part).round() as u32) << shift
    };
    Color(0xFF00_0000 | channel(16) | channel(8) | channel(0))
}

fn measure_name(measure: Measure) -> &'static str {
    match measure {
        Measure::Cpu | Measure::Temp => "CPU", // see `app_value`
        Measure::Mem => "Memory",
        Measure::Disk => "Disk",
        Measure::Gpu => "GPU",
        Measure::Net => "Net",
        Measure::Procs => "Processes",
        Measure::Power => "Power",
    }
}

fn sort_name(by: SortBy, measure: Measure) -> &'static str {
    match by {
        SortBy::Measure => measure_name(measure),
        SortBy::Publisher => "Publisher",
        SortBy::AppType => "App Type",
    }
}

fn group_name(kind: AppKind) -> &'static str {
    match kind {
        AppKind::App => "Apps",
        AppKind::Background => "Background Processes",
        AppKind::Windows => "Windows",
    }
}

const TEXT: Font = font(14, 400);
const NAME: Font = font(14, 500);
const COUNT: Font = font(12, 500);
/// Between the left edge of the list and the icons, and the right edge and the values.
const PAD: f32 = 8.0;

/// The rows, in `r`. The search and sort line above them is `Monitor::layout.search`.
pub fn draw(m: &mut Monitor, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
    m.list.drawn = true;
    if m.list.look.is_none() {
        // The first frame does not wait for a tick.
        m.list.old = true;
        m.list.look_for_windows(&m.shared);
    }
    update(m);
    let search = m.layout.search;
    let (view, waiting) = (m.view, m.list.moment.is_some());
    let s = &mut m.list;
    if let Some(id) = s.grab.take() {
        ui.focus = Some(id);
        ui.keyboard |= id != SEARCH_ID;
    }
    s.draw_search(g, ui, search, view.measure, t);
    if take(&mut s.reveal) {
        if let Some(at) = s.line_of(s.selected) {
            // With the heading, if it is the first row.
            let first = s.stops().next().is_some_and(|f| f.0 == at);
            let top = if first { 0.0 } else { at as f32 * ROW_H };
            let low = (at + 1) as f32 * ROW_H - r.h;
            s.scroll = s.scroll.max(low).min(top);
        }
    }
    s.scroll = s.scroll.clamp(0.0, s.most(r));
    if s.lines.is_empty() {
        let text = if !s.rows.is_empty() {
            format!("No app matches \u{201C}{}\u{201D}", s.search.text.trim())
        } else if waiting {
            "Reading history".into()
        } else if view.pinned.is_some() && s.failed.is_some() {
            "History cannot be read now".into()
        } else if view.pinned.is_some() {
            "No apps were recorded at this time".into()
        } else {
            "Waiting for values from Windows".into()
        };
        let h = ROW_H.min(r.h);
        if h > 0.0 {
            let at = rect(r.x + PAD, r.y, r.w - 2.0 * PAD, h);
            g.text(&text, at, TEXT, t.text_secondary, Align::Left);
            ui.add(Widget::new(NOTE, Role::Text, at, text));
        }
        return;
    }
    let wanted = s.draw_rows(g, ui, r, view.measure, t);
    s.draw_bar(g, ui, r, t);
    if !wanted.is_empty() {
        s.want_icons(&m.shared, wanted);
    }
}

/// Where the things at the right of a row go.
struct Columns {
    graph: Rect,
    /// Right end of the value.
    right: f32,
}

impl State {
    fn draw_search(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, measure: Measure, t: &Theme) {
        // Sort control, at the right.
        let by = sort_name(self.by, measure);
        let text = format!("Sort by: {by}");
        let text_w = g.text_width(&text, TEXT).ceil() + 1.0;
        let w = text_w + 34.0;
        let sort = rect(r.x + r.w - w + 4.0, r.y, w, r.h);
        let open = ui.menu.as_ref().is_some_and(|m| m.owner == SORT);
        let hot = open || ui.hot == Some(SORT);
        if hot {
            g.rrect(sort, r.h / 2.0, Some(t.search), edge(t));
        }
        let ink = if hot { t.text } else { t.text_secondary };
        let at = rect(sort.x + 10.0, r.y, text_w, r.h);
        g.text(&text, at, TEXT, ink, Align::Left);
        let arrow = rect(at.x + text_w + 5.0, r.y + r.h / 2.0 - 6.0, 12.0, 12.0);
        g.icon("alt_arrow_down", arrow, ink);

        let mut end = sort.x - 8.0;
        let paused = self.paused.then(|| {
            let w = g.text_width("Paused", COUNT).ceil() + 1.0;
            let pill = rect(end - w - 34.0, r.y + 3.0, w + 34.0, r.h - 6.0);
            g.rrect(pill, pill.h / 2.0, Some(t.accent), None);
            let icon = rect(pill.x + 9.0, pill.y + pill.h / 2.0 - 6.0, 12.0, 12.0);
            g.icon("pause", icon, t.on_accent);
            let at = rect(icon.x + 16.0, pill.y, w, pill.h);
            g.text("Paused", at, COUNT, t.on_accent, Align::Left);
            end = pill.x - 8.0;
            pill
        });

        let mut field = rect(r.x, r.y, (end - r.x).clamp(0.0, 400.0), r.h);
        let clear = (!self.search.text.is_empty()).then(|| {
            field.w -= 28.0;
            let at = rect(field.x + field.w + 5.0, r.y + 3.0, 22.0, 22.0);
            if ui.hot == Some(CLEAR) {
                g.rrect(at, 11.0, Some(t.nav_pill), edge(t));
            }
            let icon = rect(at.x + 4.0, at.y + 4.0, 14.0, 14.0);
            g.icon("close", icon, t.text);
            at
        });
        let focused = ui.focus == Some(SEARCH_ID);
        if focused || ui.hot == Some(SEARCH_ID) {
            g.rrect(field, r.h / 2.0, Some(t.search), edge(t));
        }
        let icon = rect(r.x + PAD, r.y + r.h / 2.0 - 8.0, 16.0, 16.0);
        g.icon("magnifier", icon, t.text_secondary);
        let line = rect(r.x + 32.0, r.y, (field.w - 40.0).max(0.0), r.h);
        self.search.draw(g, line, "Search", focused, t);

        ui.add(Widget {
            value: self.search.text.clone(),
            ..Widget::new(SEARCH_ID, Role::Edit, field, "Search apps")
        });
        if let Some(at) = clear {
            ui.add(Widget {
                action: CLEAR,
                ..Widget::new(CLEAR, Role::Button, at, "Clear search")
            });
        }
        if let Some(at) = paused {
            ui.add(Widget::new(PAUSED, Role::Text, at, "The list is paused"));
        }
        ui.add(Widget {
            action: SORT,
            expanded: Some(false),
            ..Widget::new(SORT, Role::Button, sort, text)
        });
        if take(&mut self.menu) {
            let item = |(i, by): (usize, &SortBy)| {
                let action = SORT_BY + i as u32;
                MenuItem::new(sort_name(*by, measure), action).checked(*by == self.by)
            };
            let mut items: Vec<MenuItem> = SORTS.iter().enumerate().map(item).collect();
            items.push(MenuItem::separator());
            items.push(MenuItem::note("Hold Ctrl to pause the list"));
            ui.open_menu(Menu {
                owner: SORT,
                anchor: sort,
                items,
            });
        }
    }

    /// Draws the lines in view and returns the icons that are missing for them.
    fn draw_rows(
        &mut self,
        g: &mut Gfx,
        ui: &mut Ui,
        r: Rect,
        measure: Measure,
        t: &Theme,
    ) -> Vec<(u32, String, u32)> {
        self.frame += 1;
        // The widest value that is common: the graphs stay in one column when values change.
        let room = match measure {
            Measure::Cpu | Measure::Gpu | Measure::Temp => "88.8%",
            Measure::Mem => "888 MB",
            Measure::Disk | Measure::Net => "888 MB/s",
            Measure::Procs => "888",
            Measure::Power => "88.8 W",
        };
        let (gap, w) = if r.w < 700.0 {
            (12.0, 48.0)
        } else {
            (24.0, 64.0)
        };
        let right = r.x + r.w - PAD;
        let room = (g.text_width(room, font(13, 700)).ceil() + 22.0).max(42.0);
        let columns = Columns {
            graph: rect(right - room - gap - w, 0.0, w, 23.0),
            right,
        };
        let px = (ICON * g.scale()).round() as u32;
        let mut wanted = Vec::new();
        // Pale, so that the names and values stand out.
        let mut pale = t.clone();
        if !high_contrast_theme(t) {
            pale.accent = mix(t.bg_bottom, t.accent, 0.6);
        }
        g.push_clip(r);
        for at in visible_rows(self.scroll, r.h, self.lines.len()) {
            // On whole pixels, or icons and thin lines get soft.
            let y = r.y + at as f32 * ROW_H - self.scroll;
            let y = (y * g.scale()).round() / g.scale();
            let all = rect(r.x, y, r.w, ROW_H);
            let top = y.max(r.y);
            let seen = rect(r.x, top, r.w, (y + ROW_H).min(r.y + r.h) - top);
            if seen.h <= 0.0 {
                continue;
            }
            match self.lines[at] {
                Line::Head(kind) => {
                    let name = group_name(kind);
                    let at = rect(r.x + PAD, y, r.w - 2.0 * PAD, ROW_H);
                    g.text(name, at, font(14, 700), t.text, Align::Left);
                    ui.add(Widget::new(HEAD + kind as u32, Role::Text, seen, name));
                }
                Line::Row(i) => {
                    let row = &self.rows[i];
                    let icon = self.icons.get_mut(&row.app).map(|icon| {
                        icon.used = self.frame;
                        &*icon
                    });
                    if icon.is_none_or(|i| i.px != px) {
                        wanted.push((row.app, row.path.clone(), px));
                    }
                    let id = LIST_ROWS.start + row.app;
                    if ui.focus == Some(id) {
                        let fill = rect(all.x, y + 1.0, all.w, ROW_H - 2.0);
                        g.rrect(fill, 8.0, Some(t.tab_idle), edge(t));
                    }
                    let blind = self.snap.unknown.gpu_apps.contains(&row.app);
                    let points = if measure == Measure::Gpu && blind {
                        Vec::new()
                    } else {
                        self.minis.points(row.app)
                    };
                    draw_row(g, all, &columns, row, measure, icon, (&points, &pale), t);
                    ui.add(Widget {
                        value: spoken(row, measure),
                        selected: self.selected == Some(row.app),
                        ..Widget::new(id, Role::ListItem, seen, row.name.clone())
                    });
                }
            }
        }
        g.pop_clip();
        wanted.reverse(); // the last one is loaded first
        wanted
    }

    fn draw_bar(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        let Some((track, y, h)) = self.bar(r) else {
            return;
        };
        let hot = self.drag.is_some() || ui.hot == Some(BAR);
        let (w, color) = if hot {
            (6.0, t.text_secondary)
        } else {
            (4.0, mix(t.bg_bottom, t.text_secondary, 0.5))
        };
        let thumb = rect(track.x + (track.w - w) / 2.0, y, w, h);
        let color = if high_contrast_theme(t) {
            t.text
        } else {
            color
        };
        g.rrect(thumb, w / 2.0, Some(color), None);
        let part = (self.scroll / self.most(r) * 100.0).round();
        ui.add(Widget {
            value: format!("{part}%"),
            ..Widget::new(BAR, Role::Text, track, "Scroll position")
        });
    }
}

/// What a screen reader says after the name.
fn spoken(row: &RowVm, measure: Measure) -> String {
    let value = row.value.map_or("unknown".into(), |v| app_text(measure, v));
    let mut out = format!("{} {value}", measure_name(measure));
    if !row.publisher.is_empty() {
        out = format!("{out}, {}", row.publisher);
    }
    if measure != Measure::Procs && row.procs > 0 {
        let many = if row.procs == 1 { "" } else { "es" };
        out = format!("{out}, {} process{many}", row.procs);
    }
    if !row.running {
        out += ", not running now";
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn draw_row(
    g: &mut Gfx,
    r: Rect,
    columns: &Columns,
    row: &RowVm,
    measure: Measure,
    icon: Option<&Icon>,
    (points, pale): (&[Pt], &Theme),
    t: &Theme,
) {
    let snap = |v: f32| (v * g.scale()).round() / g.scale();
    let mid = r.y + r.h / 2.0;
    let at = rect(snap(r.x + PAD), snap(mid - ICON / 2.0), ICON, ICON);
    match icon.and_then(|i| Some((i.px, i.bgra.as_ref()?))) {
        Some((px, bgra)) => g.bitmap(row.app, bgra, px, at),
        None => {
            // A plain window.
            let gray = t.text_secondary;
            let frame = rect(at.x + 1.5, at.y + 2.5, 13.0, 11.0);
            g.rrect(frame, 2.0, None, Some((gray, 1.0)));
            let y = at.y + 5.5;
            g.line((at.x + 2.0, y), (at.x + 14.0, y), gray, 1.0, false);
        }
    }

    // Value.
    let level = row.value.map_or(0, |v| heat(measure, v));
    let text = row
        .value
        .map_or("\u{2013}".into(), |v| app_text(measure, v));
    let value_font = font(13, [400, 500, 700][level]);
    let w = (g.text_width(&text, value_font).ceil() + 22.0).max(42.0);
    let pill = rect(columns.right - w, mid - 14.0, w, 28.0);
    let fill = mix(t.value_pill, t.text, [0.0, 0.06, 0.13][level]);
    g.rrect(pill, 14.0, Some(fill), edge(t));
    g.text(&text, pill, value_font, t.text, Align::Center);

    // Mini graph.
    let area = Rect {
        y: r.y + 8.0,
        ..columns.graph
    };
    if !points.is_empty() {
        let high = points.iter().map(|p| p.avg).fold(0.0, f64::max);
        // Small values stay small, and memory that does not change is no full block.
        let top = match measure {
            Measure::Cpu | Measure::Gpu | Measure::Temp => (high * 1.1).clamp(300.0, 10_000.0),
            Measure::Disk | Measure::Net => (high * 1.1).max(65_536.0),
            Measure::Mem | Measure::Procs => (high * 1.5).max(1.0),
            Measure::Power => (high * 1.1).max(50.0),
        };
        // Memory is in KiB here: with its own measure the graph would take it for a percentage.
        let kind = match measure {
            Measure::Mem => Measure::Procs,
            Measure::Temp => Measure::Cpu,
            other => other,
        };
        graph::draw(g, area, points, &Scale { top, mid: None }, kind, 1, pale);
    }

    // Name, triangle, processes, publisher.
    let x = r.x + 32.0;
    let room = (area.x - 16.0 - x).max(0.0);
    let count = (row.procs > 1).then(|| format!("\u{D7}{}", row.procs));
    let count_w = count
        .as_ref()
        .map_or(0.0, |c| g.text_width(c, COUNT).ceil() + 1.0);
    let extra =
        if row.running { 14.0 } else { 0.0 } + if count_w > 0.0 { count_w + 6.0 } else { 0.0 };
    let publisher_w = if row.publisher.is_empty() {
        0.0
    } else {
        g.text_width(&row.publisher, TEXT).ceil() + 13.0
    };
    // The publisher gives way first, but a long name leaves it a part.
    let most = (room - extra - publisher_w)
        .max((room - extra) * 0.65)
        .max(0.0);
    let name_w = (g.text_width(&row.name, NAME).ceil() + 1.0).min(most);
    g.text(
        &row.name,
        rect(x, r.y, name_w, r.h),
        NAME,
        t.text,
        Align::Left,
    );
    let mut x = x + name_w;
    if row.running {
        let left = x + 8.0;
        let shape = [(left, mid - 3.5), (left + 5.5, mid), (left, mid + 3.5)];
        g.gradient_fill(&shape, t.accent, t.accent);
        x += 14.0;
    }
    if let Some(count) = count {
        let at = rect(x + 6.0, r.y, count_w, r.h);
        g.text(&count, at, COUNT, t.text_secondary, Align::Left);
        x += 6.0 + count_w;
    }
    let left = area.x - 16.0 - x - 12.0;
    if left >= 24.0 {
        let at = rect(x + 12.0, r.y, left, r.h);
        g.text(&row.publisher, at, TEXT, t.text_secondary, Align::Left);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{channel, Receiver};

    use windows::Win32::UI::Input::KeyboardAndMouse::VK_RIGHT;

    use super::*;
    use crate::recorder::WriterMsg;
    use crate::ui::gfx::testutil::*;
    use crate::ui::theme::{resolve, Accent, Mode};

    const T0: i64 = 1_800_000_000; // a full minute
    const LIST: Rect = Rect {
        x: 16.0,
        y: 500.0,
        w: 821.0,
        h: 400.0,
    };

    fn vm(name: &str, publisher: &str, kind: AppKind, value: Option<u64>) -> RowVm {
        RowVm {
            app: 0,
            name: name.into(),
            publisher: publisher.into(),
            path: format!(r"C:\Apps\{name}.exe"),
            kind,
            value,
            procs: 1,
            running: true,
        }
    }

    fn entry(id: u32, fields: &[(usize, u64)]) -> Entry {
        let mut e = Entry {
            id,
            ..Entry::default()
        };
        for &(i, v) in fields {
            e.v[i] = v;
            e.mask |= 1 << i;
        }
        e
    }

    /// `n` seconds from `t` with these apps. GPU use of the PC is known.
    fn row(t: i64, n: u32, full: bool, apps: &[Entry]) -> Row {
        let mut row = Row {
            t,
            dev: pack::encode(&[], true),
            apps: pack::encode(apps, full),
            ..Row::default()
        };
        row.sys.n = n;
        row.sys.v[S_CPU] = Some(1000);
        row.sys.v[S_MEM] = Some(16 << 20);
        row.sys.v[S_MEM_TOTAL] = Some(32 << 20);
        row.sys.v[S_DISK_R] = Some(0);
        row.sys.v[S_DISK_W] = Some(0);
        row.sys.v[S_GPU] = Some(0);
        row.sys.v[S_NET_RX] = Some(0);
        row.sys.v[S_NET_TX] = Some(0);
        row.sys.v[S_PROCS] = Some(300);
        row
    }

    /// A PC with these apps, named `App 1` and so on.
    fn shared(apps: u32) -> Arc<Shared> {
        let shared = Shared::new(None);
        let mut reg = lock(&shared.apps);
        for id in 1..=apps {
            assert_eq!(reg.intern(&format!(r"C:\Apps\app{id}.exe")), id);
            reg.set_info(id, &format!("App {id:03}"), "Some Company");
        }
        drop(reg);
        shared
    }

    /// The sampler's part of a tick.
    fn second(shared: &Shared, t: i64, full: bool, apps: &[Entry]) {
        let mut live = lock(&shared.live);
        live.ring.push_back(row(t, 1, full, apps));
        if live.ring.len() > 330 {
            live.ring.pop_front();
        }
        live.now = apps.to_vec();
    }

    fn cpu(values: &[u64]) -> Vec<Entry> {
        let apps = values.iter().zip(1..);
        apps.map(|(v, id)| {
            entry(
                id,
                &[(A_CPU, *v), (A_MEM, 1000 * u64::from(id)), (A_PROCS, 1)],
            )
        })
        .collect()
    }

    /// A screen that has drawn once, without drawing.
    fn screen(shared: &Arc<Shared>) -> Monitor {
        let mut m = Monitor::new(shared.clone());
        m.layout.list = LIST;
        m.layout.search = rect(16.0, 460.0, 821.0, 28.0);
        m.on_event(&Event::Tick);
        update(&mut m);
        m
    }

    fn tick(m: &mut Monitor, t: i64, apps: &[Entry]) {
        second(&m.shared, t, true, apps);
        m.on_event(&Event::Tick);
        update(m);
    }

    fn order(m: &Monitor) -> Vec<u32> {
        m.list.stops().map(|s| s.1).collect()
    }

    fn values(m: &Monitor) -> Vec<Option<u64>> {
        m.list.rows.iter().map(|r| r.value).collect()
    }

    fn key(m: &mut Monitor, vk: VIRTUAL_KEY) -> bool {
        let used = m.on_event(&Event::Key {
            vk: vk.0,
            ctrl: vk == VK_CONTROL,
            shift: false,
        });
        // What `draw` does with the focus and the scroll position.
        if let Some(id) = m.list.grab.take() {
            m.on_event(&Event::Focus(Some(id)));
        }
        used
    }

    fn typed(m: &mut Monitor, text: &str) {
        m.on_event(&Event::Focus(Some(SEARCH_ID)));
        for c in text.chars() {
            assert!(m.on_event(&Event::Char(c)));
        }
    }

    fn show(m: &mut Monitor, change: impl FnOnce(&mut View)) {
        let mut view = m.view;
        change(&mut view);
        m.set_view(view);
        update(m);
    }

    /// The hold is over.
    fn settle(m: &mut Monitor) {
        m.list.used = None;
    }

    fn with_writer(shared: &Arc<Shared>) -> Receiver<WriterMsg> {
        let (tx, rx) = channel();
        assert!(shared.writer.set(tx).is_ok());
        rx
    }

    /// The next question of the list. The time bar asks the others.
    fn asked(rx: &Receiver<WriterMsg>) -> Option<(Query, u64)> {
        rx.try_iter().find_map(|msg| match msg {
            WriterMsg::Query(Query::Bounds | Query::Graph { .. }, _) => None,
            WriterMsg::Query(q, id) => Some((q, id)),
            _ => None,
        })
    }

    fn query(rx: &Receiver<WriterMsg>) -> (Query, u64) {
        asked(rx).expect("a query")
    }

    #[test]
    fn rows_sort_and_filter() {
        let mut rows = [
            vm("b", "", AppKind::Windows, Some(5)),
            vm("Chrome", "Google LLC", AppKind::Background, Some(50)),
            vm("Unknown", "zeta", AppKind::Windows, None),
            vm("MicroCalc", "acme", AppKind::App, Some(5)),
            vm("Zero", "Microsoft Corporation", AppKind::App, Some(0)),
        ];
        let names = |rows: &[RowVm]| rows.iter().map(|r| r.name.clone()).collect::<Vec<_>>();
        sort_rows(&mut rows, SortBy::Measure);
        assert_eq!(
            names(&rows),
            ["Chrome", "b", "MicroCalc", "Zero", "Unknown"]
        );
        sort_rows(&mut rows, SortBy::Publisher);
        assert_eq!(
            names(&rows),
            ["MicroCalc", "Chrome", "Zero", "Unknown", "b"]
        );
        sort_rows(&mut rows, SortBy::AppType);
        assert_eq!(
            names(&rows),
            ["MicroCalc", "Zero", "Chrome", "b", "Unknown"]
        );
        let found: Vec<_> = filter(&rows, "micro").iter().map(|r| &r.name).collect();
        assert_eq!(found, ["MicroCalc", "Zero"]);
        assert_eq!(filter(&rows, "GOOGLE")[0].name, "Chrome");
        assert_eq!(filter(&rows, r"apps\chrome.EXE").len(), 1);
        assert_eq!(filter(&rows, "").len(), 5);
        assert!(filter(&rows, "nothing").is_empty());
    }

    #[test]
    fn lines_in_view() {
        assert_eq!(visible_rows(0.0, 400.0, 100), 0..10);
        assert_eq!(visible_rows(60.0, 400.0, 100), 1..12);
        assert_eq!(visible_rows(0.0, 400.0, 3), 0..3);
        assert_eq!(visible_rows(9999.0, 400.0, 3), 3..3);
        assert_eq!(visible_rows(0.0, 0.0, 3), 0..0);
    }

    #[test]
    fn values_of_every_measure() {
        let e = entry(
            7,
            &[
                (A_CPU, 1234),
                (A_MEM, 2048),
                (A_DISK_R, 5000),
                (A_DISK_W, 1030),
                (A_GPU, 50),
                (A_NET_RX, 600),
                (A_PROCS, 13),
            ],
        );
        let text = |measure, snap: &Snap| value_of(measure, &e, snap).map(|v| app_text(measure, v));
        // A row of a minute, 50 seconds of which were recorded: sums become a rate.
        let minute = Snap {
            secs: 50,
            ..Snap::default()
        };
        let is = |measure, what: &str| assert_eq!(text(measure, &minute).unwrap(), what);
        is(Measure::Cpu, "12.3%");
        is(Measure::Mem, "2.0 MB");
        is(Measure::Disk, "120 B/s");
        is(Measure::Gpu, "0.5%");
        is(Measure::Net, "12 B/s");
        is(Measure::Procs, "13");
        // A row without any seconds does not divide by zero.
        assert_eq!(value_of(Measure::Net, &e, &Snap::default()), Some(600));

        let mut snap = Snap::default();
        snap.unknown.net = true;
        assert_eq!(text(Measure::Net, &snap), None);
        assert!(text(Measure::Gpu, &snap).is_some() && text(Measure::Disk, &snap).is_some());
        snap.unknown.gpu_apps.insert(8);
        assert!(text(Measure::Gpu, &snap).is_some());
        snap.unknown.gpu_apps.insert(7);
        assert_eq!(text(Measure::Gpu, &snap), None);
        snap.unknown.gpu_apps.clear();
        snap.unknown.gpu = true;
        assert_eq!(text(Measure::Gpu, &snap), None);
    }

    #[test]
    fn unknown_values_go_last_and_are_no_zero() {
        let shared = shared(3);
        second(&shared, T0, true, &cpu(&[10, 20, 30]));
        lock(&shared.live).unknown.gpu_apps.insert(1);
        let mut m = screen(&shared);
        show(&mut m, |v| v.measure = Measure::Gpu);
        assert_eq!(values(&m), [Some(0), Some(0), None]);
        assert_eq!(order(&m), [2, 3, 1]);
        assert!(spoken(&m.list.rows[2], Measure::Gpu).starts_with("GPU unknown, Some Company"));
        lock(&shared.live).unknown.net = true;
        tick(&mut m, T0 + 1, &cpu(&[10, 20, 30]));
        show(&mut m, |v| v.measure = Measure::Net);
        assert_eq!(values(&m), [None; 3]);
    }

    #[test]
    fn ctrl_stops_everything() {
        let shared = shared(3);
        second(&shared, T0, true, &cpu(&[10, 20, 30]));
        let mut m = screen(&shared);
        assert_eq!(order(&m), [3, 2, 1]);
        assert!(key(&mut m, VK_CONTROL));
        assert!(!key(&mut m, VK_CONTROL), "a repeated key changes nothing");
        for i in 1..=5 {
            tick(&mut m, T0 + i, &cpu(&[99, 20, 30]));
            assert_eq!(order(&m), [3, 2, 1]);
            assert_eq!(values(&m), [Some(30), Some(20), Some(10)]);
        }
        // Another tab still shows its own values.
        show(&mut m, |v| v.measure = Measure::Mem);
        assert_eq!(values(&m), [Some(3000), Some(2000), Some(1000)]);
        show(&mut m, |v| v.measure = Measure::Cpu);
        assert!(m.on_event(&Event::KeyUp { vk: VK_CONTROL.0 }));
        assert!(!m.on_event(&Event::KeyUp { vk: VK_CONTROL.0 }));
        update(&mut m);
        assert_eq!(order(&m), [1, 3, 2]);
        // A release that went elsewhere is noticed at the next key.
        key(&mut m, VK_CONTROL);
        key(&mut m, VK_RIGHT);
        assert!(!m.list.paused);
    }

    #[test]
    fn rows_keep_their_place_while_the_pointer_is_at_work() {
        let shared = shared(4);
        second(&shared, T0, true, &cpu(&[10, 20, 30]));
        let mut m = screen(&shared);
        m.on_event(&Event::MouseMove { x: 100.0, y: 510.0 });
        // One app ends, one starts, and the order would be another.
        let mut apps = cpu(&[99, 20, 30, 50]);
        apps.remove(2);
        tick(&mut m, T0 + 1, &apps);
        assert_eq!(order(&m), [3, 2, 1], "nothing moves, comes or goes");
        assert_eq!(values(&m), [Some(0), Some(20), Some(99)]);
        assert!(!m.list.rows[0].running && m.list.rows[1].running);
        settle(&mut m);
        tick(&mut m, T0 + 2, &apps);
        assert_eq!(order(&m), [1, 4, 2]);
        // A pointer elsewhere holds nothing.
        m.on_event(&Event::MouseMove { x: 100.0, y: 100.0 });
        assert!(m.list.used.is_none());
    }

    #[test]
    fn a_move_over_the_graph_makes_no_rows() {
        let shared = shared(3);
        for i in 0..300 {
            second(&shared, T0 + i, true, &cpu(&[10, 20, 30]));
        }
        let mut m = screen(&shared);
        let plot = graph::plot_rect(m.layout.graph);
        assert!(m.on_event(&Event::MouseMove {
            x: plot.x + 90.0,
            y: plot.y + 9.0
        }));
        let s = &m.list;
        assert!(!s.old && !s.changed && s.used.is_none());
    }

    #[test]
    fn the_selection_stays_with_the_app() {
        let shared = shared(100);
        let mut values: Vec<u64> = (1..=100).map(|i| 1000 - i).collect();
        second(&shared, T0, true, &cpu(&values));
        let mut m = screen(&shared);
        assert!(key(&mut m, VK_DOWN));
        assert!(key(&mut m, VK_DOWN));
        assert_eq!((m.list.selected, m.list.at), (Some(2), 1));
        assert_eq!(m.focus, Some(LIST_ROWS.start + 2));
        values[1] = 1;
        settle(&mut m);
        tick(&mut m, T0 + 1, &cpu(&values));
        assert_eq!((m.list.selected, m.list.at), (Some(2), 99));
        // The view goes with it: a screen reader's focus stays on a row that is there.
        assert_eq!(m.list.scroll, 98.0 * ROW_H);
        // By mouse the list stays where it is.
        m.on_event(&Event::Focus(Some(LIST_ROWS.start + 5)));
        m.on_event(&Event::MouseDown { x: 100.0, y: 510.0 });
        assert_eq!((m.list.selected, m.list.reveal), (Some(5), false));
        values[4] = 9999;
        settle(&mut m);
        tick(&mut m, T0 + 2, &cpu(&values));
        assert_eq!((m.list.selected, m.list.at), (Some(5), 0));
        assert_eq!(m.list.scroll, 98.0 * ROW_H);
    }

    #[test]
    fn keys_go_through_a_list_longer_than_the_view() {
        let shared = shared(100);
        let values: Vec<u64> = (1..=100).map(|i| 1000 - i).collect();
        second(&shared, T0, true, &cpu(&values));
        let mut m = screen(&shared);
        let at = |m: &mut Monitor, vk| {
            assert!(key(m, vk));
            m.list.selected.unwrap()
        };
        for i in 1..=100 {
            assert_eq!(at(&mut m, VK_DOWN), i);
        }
        assert_eq!(at(&mut m, VK_DOWN), 100, "it stops at the end");
        assert_eq!(at(&mut m, VK_UP), 99);
        assert_eq!(at(&mut m, VK_HOME), 1);
        assert_eq!(at(&mut m, VK_UP), 1);
        assert_eq!(at(&mut m, VK_NEXT), 10);
        assert_eq!(at(&mut m, VK_END), 100);
        assert_eq!(at(&mut m, VK_PRIOR), 91);
        // The app ends: the next key goes on from its place.
        let mut apps = cpu(&values);
        apps.remove(90);
        settle(&mut m);
        tick(&mut m, T0 + 1, &apps);
        assert_eq!(at(&mut m, VK_DOWN), 92);
        // Headings are passed over.
        m.on_event(&Event::Action(SORT_BY + 2));
        update(&mut m);
        assert_eq!(m.list.lines[0], Line::Head(AppKind::Background));
        assert_eq!(at(&mut m, VK_HOME), 1);
        assert_eq!(m.list.at, 1);
        // The keys are left alone while something else has the focus.
        m.on_event(&Event::Focus(Some(0x110)));
        assert!(!on_event(
            &mut m,
            &Event::Key {
                vk: VK_END.0,
                ctrl: false,
                shift: false
            }
        ));
    }

    #[test]
    fn search_with_keys() {
        let shared = shared(100);
        second(&shared, T0, true, &cpu(&[5; 100]));
        let mut m = screen(&shared);
        m.list.scroll = 700.0;
        typed(&mut m, "app 09");
        assert_eq!(order(&m), (90..=99).collect::<Vec<_>>());
        assert_eq!(m.list.scroll, 0.0);
        typed(&mut m, "x");
        assert!(order(&m).is_empty());
        assert!(!key(&mut m, VK_DOWN), "there is no row to go to");
        // It holds for the rows of the next second too.
        settle(&mut m);
        tick(&mut m, T0 + 1, &cpu(&[6; 100]));
        assert!(order(&m).is_empty() && m.list.rows.len() == 100);
        assert!(key(&mut m, VK_ESCAPE));
        assert_eq!(order(&m).len(), 100);
        assert!(
            !key(&mut m, VK_ESCAPE),
            "Esc is left to others when there is no text"
        );
        assert_eq!(m.focus, Some(SEARCH_ID));
        typed(&mut m, r"S\APP7.");
        assert_eq!(order(&m).len(), 1, "by path");
        assert!(key(&mut m, VK_DOWN));
        assert_eq!(m.focus, Some(LIST_ROWS.start + 7));
        assert!(m.on_event(&Event::Action(CLEAR)));
        assert_eq!(order(&m).len(), 100);
    }

    #[test]
    fn mini_graphs_follow_the_ring() {
        let shared = shared(2);
        // Memory is named once, use only when there is some.
        for i in 0..300 {
            let mut apps = Vec::new();
            if i % 60 == 0 {
                apps.push(entry(1, &[(A_MEM, 500), (A_PROCS, 2)]));
            }
            if i >= 290 {
                apps.push(entry(
                    2,
                    &[(A_CPU, 400), (A_DISK_R, 100), (A_MEM, 70), (A_PROCS, 1)],
                ));
            }
            second(&shared, T0 + i, i % 60 == 0, &apps);
        }
        let mut m = screen(&shared);
        let points = |m: &Monitor, app| {
            let mut pts = m.list.minis.points(app);
            pts.retain(|p| p.n > 0);
            pts
        };
        let all = points(&m, 2);
        assert_eq!((all.len(), all[0].t, all[0].n), (60, T0, 5));
        assert_eq!((all[57].avg, all[58].avg, all[59].avg), (0.0, 400.0, 400.0));
        show(&mut m, |v| v.measure = Measure::Mem);
        assert!(points(&m, 1).iter().all(|p| p.avg == 500.0));
        assert_eq!((points(&m, 2)[57].avg, points(&m, 2)[59].avg), (0.0, 70.0));

        // Rows added one by one give what a fresh read gives. App 1 ends on the way.
        for i in 300..420 {
            let mut apps = vec![entry(2, &[(A_CPU, i as u64)])];
            if i == 350 {
                apps.push(entry(1, &[(A_PROCS, 0)]));
            }
            second(&shared, T0 + i, false, &apps);
            m.on_event(&Event::Tick);
            update(&mut m);
        }
        let kept = (points(&m, 1), points(&m, 2));
        assert_eq!(kept.0.len(), 60);
        assert_eq!((kept.0[0].avg, kept.0[59].avg), (500.0, 0.0));
        reload_minis(&mut m);
        assert_eq!(kept.1, points(&m, 2));
        // A second whose apps could not be read is not zero use.
        let mut blind = row(T0 + 420, 1, true, &[]);
        blind.apps.clear();
        for i in 420..440 {
            blind.t = T0 + i;
            lock(&shared.live).ring.push_back(blind.clone());
        }
        m.on_event(&Event::Tick);
        update(&mut m);
        assert_eq!(points(&m, 2).last().unwrap().t, T0 + 415);
    }

    #[test]
    fn mini_graphs_leave_out_unknown_seconds() {
        let shared = shared(1);
        for i in 0..100 {
            second(
                &shared,
                T0 + i,
                true,
                &[entry(1, &[(A_NET_RX, 10), (A_PROCS, 1)])],
            );
        }
        let mut m = screen(&shared);
        show(&mut m, |v| v.measure = Measure::Net);
        lock(&shared.live).unknown.net = true;
        for i in 100..150 {
            tick(&mut m, T0 + i, &[entry(1, &[(A_PROCS, 1)])]);
        }
        let last = |m: &Monitor| {
            let pts = m.list.minis.points(1);
            pts.iter().rfind(|p| p.n > 0).unwrap().t
        };
        assert_eq!(last(&m), T0 + 95);
        lock(&shared.live).unknown.net = false;
        tick(&mut m, T0 + 150, &[entry(1, &[(A_PROCS, 1)])]);
        assert_eq!(last(&m), T0 + 150);
    }

    #[test]
    fn a_moment_from_the_ring() {
        let shared = shared(3);
        for i in 0..100 {
            let apps = match i {
                0 | 60 => cpu(&[10, 20, 30]),
                70 => vec![entry(3, &[(A_CPU, 77)])],
                80 => vec![entry(3, &[(A_PROCS, 0)])],
                _ => Vec::new(),
            };
            second(&shared, T0 + i, i % 60 == 0, &apps);
        }
        lock(&shared.live).now = cpu(&[1, 2]);
        let mut m = screen(&shared);
        assert_eq!(order(&m), [2, 1]);
        show(&mut m, |v| v.pinned = Some(T0 + 70));
        assert_eq!(order(&m), [3, 1, 2]);
        assert_eq!(values(&m), [Some(77), Some(0), Some(0)]);
        let running: Vec<bool> = m.list.rows.iter().map(|r| r.running).collect();
        assert_eq!(running, [false, true, true]);
        assert!(spoken(&m.list.rows[0], Measure::Cpu).ends_with("1 process, not running now"));
        // It stays while time goes on, and the memory of unnamed apps is there.
        tick(&mut m, T0 + 100, &cpu(&[5, 6]));
        assert_eq!(values(&m), [Some(77), Some(0), Some(0)]);
        show(&mut m, |v| v.measure = Measure::Mem);
        assert_eq!(values(&m), [Some(3000), Some(2000), Some(1000)]);
        show(&mut m, |v| (v.measure, v.pinned) = (Measure::Cpu, None));
        assert_eq!(values(&m), [Some(6), Some(5)]);
        // Without a writer there is nothing else to look in.
        show(&mut m, |v| v.pinned = Some(T0 - 5000));
        assert!(order(&m).is_empty());
    }

    #[test]
    fn a_moment_from_the_database() {
        let shared = shared(3);
        second(&shared, T0, true, &cpu(&[1, 2]));
        let rx = with_writer(&shared);
        let mut m = screen(&shared);
        show(&mut m, |v| {
            (v.measure, v.pinned) = (Measure::Disk, Some(T0 - 9000));
        });
        let ask = |level, t| Query::Moment { level, t };
        let (q, first) = query(&rx);
        assert_eq!(q, ask(Level::S1, T0 - 9000));
        // Another moment is chosen before the answer comes.
        show(&mut m, |v| v.pinned = Some(T0 - 8000));
        let (_, second) = query(&rx);
        let used = entry(3, &[(A_DISK_R, 6000), (A_DISK_W, 60)]);
        let reply = |v: Entry| Reply::Moment(Some((row(T0 - 8040, 60, true, &[v]), vec![v])));
        assert!(!on_reply(&mut m, first, reply(entry(1, &[]))), "stale");
        assert!(!on_reply(&mut m, 12345, reply(entry(1, &[]))));
        assert_eq!(m.list.moment, Some((second, Level::S1)));
        // Seconds are gone: the minute is asked for.
        assert!(!on_reply(&mut m, second, Reply::Moment(None)));
        let (q, third) = query(&rx);
        assert_eq!(q, ask(Level::M1, T0 - 8000));
        assert!(on_reply(&mut m, third, reply(used)));
        update(&mut m);
        assert_eq!((order(&m), values(&m)), (vec![3], vec![Some(101)]));
        assert!(!on_reply(&mut m, third, reply(entry(1, &[]))), "only once");
        // Nothing on any level, and an answer after the way back to live.
        show(&mut m, |v| v.pinned = Some(T0 - 7000));
        for _ in 0..3 {
            let (_, id) = query(&rx);
            on_reply(&mut m, id, Reply::Moment(None));
        }
        update(&mut m);
        assert!(order(&m).is_empty() && m.list.moment.is_none());
        show(&mut m, |v| v.pinned = Some(T0 - 6000));
        let (_, late) = query(&rx);
        show(&mut m, |v| v.pinned = None);
        assert!(!on_reply(&mut m, late, reply(used)));
        update(&mut m);
        assert_eq!(order(&m), [1, 2]);
    }

    #[test]
    fn mini_graphs_of_a_long_range() {
        let shared = shared(2);
        for i in 0..100 {
            let mb = entry(1, &[(A_DISK_R, 1000), (A_PROCS, 1)]);
            second(&shared, T0 + i, true, &[mb]);
        }
        let rx = with_writer(&shared);
        let mut m = screen(&shared);
        show(&mut m, |v| {
            (v.measure, v.range) = (Measure::Disk, Range::Live(10_800));
        });
        let (q, id) = query(&rx);
        let to = T0 + 100;
        let rows = |level, from| Query::Rows {
            level,
            from,
            to,
            max_rows: 120,
        };
        assert_eq!(q, rows(Level::M1, to - 10_800));
        // A drag: nothing is sent before the answer to the first, which is then not used.
        for secs in [20_000, 30_000, 40_000] {
            show(&mut m, |v| v.range = Range::Live(secs));
        }
        assert!(asked(&rx).is_none());
        assert!(!on_reply(&mut m, 999, Reply::Rows(Vec::new())));
        assert!(!on_reply(
            &mut m,
            id,
            Reply::Rows(vec![row(T0, 60, true, &[])])
        ));
        let (q, id) = query(&rx);
        assert_eq!(q, rows(Level::M1, to - 40_000));
        assert_eq!(values(&m), [Some(1000)], "the values stay the live ones");
        // Minutes with 6000 bytes each, half of the last one recorded, then the live ring.
        let stored = (1..=600).map(|i| {
            let n = if i == 1 { 30 } else { 60 };
            row(T0 - 60 * i, n, true, &[entry(2, &[(A_DISK_W, 6000)])])
        });
        let mut stored: Vec<Row> = stored.collect();
        stored.reverse();
        assert!(on_reply(&mut m, id, Reply::Rows(stored)));
        let two = m.list.minis.points(2);
        let near = |t: i64| *two.iter().rfind(|p| p.n > 0 && p.t <= t).unwrap();
        assert_eq!(near(T0 - 20_000).avg, 100.0);
        let one = m.list.minis.points(1);
        assert!(one.iter().rfind(|p| p.n > 0).unwrap().avg > 100.0);
        assert!(
            (T0 - 36_667..=T0 - 36_000).contains(&two[1].t),
            "a gap before it"
        );
        // No row is missing between two that follow each other.
        let data: Vec<&Pt> = two.iter().filter(|p| p.n > 0).collect();
        assert!(data
            .windows(2)
            .all(|w| w[0].t + i64::from(w[0].n) == w[1].t));
        // Memory is named once a minute. What was named before the stored rows end counts too.
        show(&mut m, |v| v.measure = Measure::Mem);
        let (_, id) = query(&rx);
        lock(&shared.live).ring.clear();
        for i in 0..100 {
            let named = [entry(1, &[(A_MEM, 700), (A_PROCS, 1)])];
            let apps = if i % 60 == 0 { &named[..] } else { &[] };
            second(&shared, T0 + i, i % 60 == 0, apps);
        }
        let minute = row(T0 - 30, 60, true, &[entry(1, &[(A_MEM, 700)])]);
        assert!(on_reply(&mut m, id, Reply::Rows(vec![minute])));
        let one = m.list.minis.points(1);
        let data: Vec<f64> = one.iter().filter(|p| p.n > 0).map(|p| p.avg).collect();
        assert!(
            !data.is_empty() && data.iter().all(|v| *v == 700.0),
            "{data:?}"
        );
        // Ticks add to it and ask nothing.
        tick(&mut m, T0 + 100, &cpu(&[1, 2]));
        assert!(asked(&rx).is_none());

        // A range long ago stays as it is.
        show(&mut m, |v| v.range = Range::Fixed(T0 - 5000, T0 - 4700));
        let (q, id) = query(&rx);
        assert!(matches!(
            q,
            Query::Rows {
                level: Level::S1,
                ..
            }
        ));
        on_reply(&mut m, id, Reply::Rows(Vec::new()));
        let (q, id) = query(&rx);
        assert!(matches!(
            q,
            Query::Rows {
                level: Level::M1,
                ..
            }
        ));
        on_reply(&mut m, id, Reply::Failed);
        tick(&mut m, T0 + 101, &cpu(&[1, 2]));
        tick(&mut m, T0 + 102, &cpu(&[1, 2]));
        assert!(asked(&rx).is_none());
        assert!(m.list.minis.columns.is_empty());
        // After a failure it asks again, a while later.
        m.list.failed = Instant::now().checked_sub(RETRY * 2);
        tick(&mut m, T0 + 103, &cpu(&[1, 2]));
        assert!(asked(&rx).is_some() && m.list.failed.is_none());
    }

    #[test]
    fn groups_follow_the_windows() {
        let shared = shared(3);
        lock(&shared.apps).intern("System");
        second(&shared, T0, true, &cpu(&[10, 20, 30, 40]));
        let mut m = screen(&shared);
        m.on_event(&Event::Action(SORT_BY + 2));
        let see = |m: &mut Monitor, ids: &[u32]| {
            lock(&m.list.jobs).windowed = Some(ids.iter().copied().collect());
            assert!(m.on_event(&Event::QueryDone));
            assert!(!m.on_event(&Event::QueryDone));
            update(m);
        };
        see(&mut m, &[3, 4]);
        use Line::{Head, Row};
        let lines = [
            Head(AppKind::App),
            Row(0),
            Head(AppKind::Background),
            Row(1),
            Row(2),
            Head(AppKind::Windows),
            Row(3),
        ];
        assert_eq!(
            (m.list.lines.as_slice(), order(&m)),
            (&lines[..], vec![3, 1, 2, 4])
        );
        // An app that is gone stays in the group it was in.
        lock(&shared.live).now = cpu(&[10]);
        show(&mut m, |v| v.pinned = Some(T0));
        see(&mut m, &[]);
        assert_eq!(order(&m), [3, 1, 2, 4]);
    }

    #[test]
    fn icons_are_loaded_apart_and_dropped_with_the_screen() {
        let shared = shared(1);
        let jobs = Mutex::new(Jobs {
            want: vec![(1, "a".into(), 2), (2, "none".into(), 2)],
            loaders: 1,
            ..Jobs::default()
        });
        fn load(path: &str, px: u32) -> Option<Vec<u8>> {
            (path != "none").then(|| vec![7; (px * px * 4) as usize])
        }
        load_icons(&jobs, &shared, load);
        let mut m = screen(&shared);
        m.list.jobs = Arc::new(jobs);
        assert!(m.on_event(&Event::QueryDone));
        assert_eq!(m.list.icons[&1].bgra.as_ref().unwrap().len(), 16);
        assert!(m.list.icons[&2].bgra.is_none());
        assert_eq!(lock(&m.list.jobs).loaders, 0);
        // There are never more than a fixed number, and the oldest go first.
        m.list.frame = 1;
        lock(&m.list.jobs).done = (10..10 + MAX_ICONS as u32).map(|i| (i, 2, None)).collect();
        m.on_event(&Event::QueryDone);
        assert_eq!(m.list.icons.len(), MAX_ICONS);
        assert!(!m.list.icons.contains_key(&1));
        // A thread that comes back after the screen is gone keeps nothing.
        let jobs = m.list.jobs.clone();
        *lock(&jobs) = Jobs {
            want: vec![(1, "a".into(), 2)],
            busy: vec![3],
            loaders: MAX_LOADERS,
            ..Jobs::default()
        };
        m.list
            .want_icons(&shared, vec![(3, "c".into(), 2), (4, "d".into(), 2)]);
        assert_eq!(
            lock(&jobs).want,
            [(4, "d".to_string(), 2)],
            "3 is on its way"
        );
        drop(m);
        load_icons(&jobs, &shared, load);
        let jobs = Arc::into_inner(jobs).unwrap().into_inner().unwrap();
        assert!(jobs.want.is_empty() && jobs.done.is_empty() && jobs.closed);
    }

    #[test]
    fn the_scroll_bar_can_be_dragged() {
        let shared = shared(100);
        second(&shared, T0, true, &cpu(&[5; 100]));
        let mut m = screen(&shared);
        let (track, top, h) = m.list.bar(LIST).unwrap();
        assert_eq!((top, h), (500.0, 40.0));
        let x = track.x + 5.0;
        assert!(m.on_event(&Event::MouseDown { x, y: 510.0 }));
        assert_eq!(m.list.scroll, 0.0);
        assert!(m.on_event(&Event::MouseMove { x: 0.0, y: 690.0 }));
        assert_eq!(m.list.scroll, 1800.0);
        m.on_event(&Event::MouseMove { x, y: 9000.0 });
        assert_eq!(m.list.scroll, 3600.0);
        m.on_event(&Event::MouseUp { x, y: 9000.0 });
        assert!(!m.on_event(&Event::MouseMove { x, y: 510.0 }));
        // The wheel stops at both ends.
        let wheel = |delta| Event::Wheel {
            x: 100.0,
            y: 600.0,
            delta,
        };
        m.on_event(&wheel(-3.0));
        assert_eq!(m.list.scroll, 3600.0);
        m.on_event(&wheel(1.0));
        assert_eq!(m.list.scroll, 3500.0);
        assert!(!m.on_event(&Event::Wheel {
            x: 100.0,
            y: 100.0,
            delta: 1.0
        }));
    }

    // --- Pictures ---

    const DEFAULT: (f32, f32) = (853.0, 959.0);
    const SMALLEST: (f32, f32) = (640.0, 600.0);
    const LARGE: (f32, f32) = (1920.0, 1040.0);

    /// Name, publisher, a file whose icon is used, has a window.
    const APPS: [(&str, &str, &str, bool); 16] = [
        ("Harbor Browser", "Harbor Labs LLC", "", true),
        ("Notepad", "Microsoft Corporation", "notepad.exe", true),
        ("Windows Explorer", "Microsoft Windows", "explorer.exe", true),
        ("Field Notes", "", "", true),
        ("Registry Editor", "Microsoft Corporation", "regedit.exe", true),
        ("Quick Assist and Remote Support Session Host for Enterprise Desktops With a Very Long Name",
            "The Company That Has a Long Name Too, Incorporated in the State of Somewhere, Ltd.", "", true),
        ("\u{97F3}\u{697D}\u{30D7}\u{30EC}\u{30FC}\u{30E4}\u{30FC}", "\u{682A}\u{5F0F}\u{4F1A}\u{793E}", "", true),
        ("Sync Agent", "Cloud Nine GmbH", "hh.exe", false),
        ("Updater", "Harbor Labs LLC", "", false),
        ("Audio Console", "Soundworks", "winhlp32.exe", false),
        ("Backup Service", "Northwind Traders", "", false),
        ("System", "", "", false),
        ("Memory Compression", "", "", false),
        ("Service Host", "Microsoft Corporation", "", false),
        ("Desktop Window Manager", "Microsoft Corporation", "", false),
        ("Search Indexer", "Microsoft Corporation", "", false),
    ];

    /// A busy PC with `n` apps, 300 seconds of history and icons that are loaded already.
    fn busy(n: u32) -> Monitor {
        let shared = Shared::new(None);
        let app = |id: u32| APPS[(id as usize - 1) % APPS.len()];
        {
            let mut reg = lock(&shared.apps);
            for id in 1..=n {
                let (name, publisher, exe, _) = app(id);
                let path = match (name, exe) {
                    ("System" | "Memory Compression", _) if id <= 16 => name.to_string(),
                    (_, "") if (id - 1) % 16 >= 11 => format!(r"C:\Windows\System32\svc{id}.exe"),
                    (_, exe) => format!(r"C:\Apps\{id}\{exe}"),
                };
                assert_eq!(reg.intern(&path), id);
                let name = if id <= 16 {
                    name.into()
                } else {
                    format!("{name} {id}")
                };
                reg.set_info(id, &name, publisher);
            }
        }
        let mut seed = 5u64;
        let mut noise = move || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(12_345);
            (seed >> 40) as f64 / (1u64 << 24) as f64
        };
        for i in 0..300 {
            let apps: Vec<Entry> = (1..=n)
                .map(|id| {
                    let size = 1.0 / f64::from((id * 7) % 16 + 1);
                    let on = noise() < 0.3 + size && i > 40;
                    let burst = if (150..200).contains(&i) && id % 5 == 1 {
                        9.0
                    } else {
                        1.0
                    };
                    let use_of = |top: f64| if on { (top * size * burst) as u64 } else { 0 };
                    entry(
                        id,
                        &[
                            (A_CPU, use_of(700.0 * noise())),
                            (A_MEM, (900_000.0 * size + 20_000.0 * noise()) as u64),
                            (A_DISK_R, use_of(9_000_000.0 * noise() * noise())),
                            (A_DISK_W, use_of(500_000.0 * noise())),
                            (A_GPU, use_of(400.0 * noise() * noise())),
                            (A_NET_RX, use_of(90_000.0 * noise() * noise())),
                            (A_NET_TX, use_of(9_000.0 * noise())),
                            (A_PROCS, u64::from(id * 7 % 16)),
                        ],
                    )
                })
                .map(|mut e| {
                    e.v[A_PROCS] = e.v[A_PROCS].max(1);
                    e
                })
                .collect();
            second(&shared, T0 + i, true, &apps);
        }
        let mut m = Monitor::new(shared);
        for scale in [100, 150] {
            for id in 1..=n {
                let (name, _, exe, window) = app(id);
                if window {
                    m.list.windowed.insert(id);
                }
                let px = 16 * scale / 100;
                let real = apps::icon_bgra(&format!(r"C:\Windows\{exe}"), px);
                let color = [id * 90 % 199, id * 50 % 191, id * 140 % 211, 255].map(|c| c as u8);
                let made = || color.repeat((px * px) as usize);
                let bgra = real.or((name.len() % 3 != 0).then(made));
                let icon = Icon { px, bgra, used: 0 };
                // Those for 150% are taken by the pictures at that scale.
                SCALED.with(|s| s.borrow_mut().insert((id, scale), icon));
            }
        }
        m
    }

    thread_local! {
        static SCALED: std::cell::RefCell<HashMap<(u32, u32), Icon>> = Default::default();
    }

    fn contrast() -> Theme {
        let (black, white) = (Color(0xFF00_0000), Color(0xFFFF_FFFF));
        let mut t = resolve(Mode::Dark, Accent::Teal);
        for c in [
            &mut t.bg_top,
            &mut t.bg_bottom,
            &mut t.nav,
            &mut t.nav_pill,
            &mut t.tab_idle,
            &mut t.period_button,
            &mut t.panel,
            &mut t.card,
            &mut t.tile,
            &mut t.search,
            &mut t.value_pill,
            &mut t.on_accent,
        ] {
            *c = black;
        }
        (t.text, t.text_secondary, t.focus) = (white, white, white);
        t.accent = Color(0xFF1A_EBFF);
        t
    }

    /// Draws the screen as the window does, without title and navigation bar, and checks that
    /// everything is inside and no two widgets overlap. Returns the widgets.
    fn picture(name: &str, m: &mut Monitor, size: (f32, f32), zoom: u32, t: &Theme) -> Ui {
        let s = zoom as f32 / 100.0;
        let (w, h) = size;
        let mut g = Gfx::offscreen((w * s) as u32, (h * s) as u32, 96.0 * s).expect("gfx");
        let mut ui = Ui::default();
        SCALED.with(|all| {
            for (k, i) in all.borrow().iter().filter(|(k, _)| k.1 == zoom) {
                let (px, bgra, used) = (i.px, i.bgra.clone(), 0);
                m.list.icons.insert(k.0, Icon { px, bgra, used });
            }
        });
        let r = rect(0.0, 44.0, w, h - 116.0);
        for frame in 0..2 {
            ui.focus = if frame == 0 { m.focus } else { ui.focus };
            ui.keyboard = m.focus.is_some();
            g.begin(t.bg_bottom);
            let all = [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)];
            g.gradient_fill(&all, t.bg_top, t.bg_bottom);
            g.rrect(rect(0.0, h - 72.0, w, 72.0), 0.0, Some(t.nav), None);
            ui.begin();
            g.push_clip(r);
            m.draw(&mut g, &mut ui, r, t);
            m.draw_over(&mut g, &mut ui, r, t);
            g.pop_clip();
            if let Some(menu) = ui.menu.take() {
                menu.draw(&mut g, &mut ui, size, t);
                ui.menu = Some(menu);
            } else if let Some(f) = ui.focused().map(|f| f.rect) {
                let ring = rect(f.x - 2.0, f.y - 2.0, f.w + 4.0, f.h + 4.0);
                g.rrect(ring, 8.0, None, Some((t.focus, 2.0)));
            }
            assert!(!g.end(), "{name}: lost target");
        }
        for (i, a) in ui.widgets.iter().enumerate().filter(|_| ui.menu.is_none()) {
            let (ar, what) = (a.rect, format!("{name}: {a:?}"));
            assert!(
                ar.x >= 0.0 && ar.x + ar.w <= w && !a.name.is_empty(),
                "{what}"
            );
            assert!(ar.y >= r.y && ar.y + ar.h <= r.y + r.h + 0.01, "{what}");
            for b in &ui.widgets[i + 1..] {
                assert_ne!(a.id, b.id, "{what}");
                let apart = ar.x + ar.w <= b.rect.x + 0.01
                    || b.rect.x + b.rect.w <= ar.x + 0.01
                    || ar.y + ar.h <= b.rect.y + 0.01
                    || b.rect.y + b.rect.h <= ar.y + 0.01
                    || b.id < LIST_IDS.start && b.id != SEARCH_ID; // the pinned moment is on the graph
                assert!(apart, "{what} over {b:?}");
            }
        }
        let path = out_dir().join(format!("list-{name}.bmp"));
        g.save_bmp(&path);
        println!("{}", path.display());
        ui
    }

    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn list_visual() {
        let light = resolve(Mode::Light, Accent::Teal);
        let dark = resolve(Mode::Dark, Accent::Teal);
        let sort = |m: &mut Monitor, i: u32| assert!(m.on_event(&Event::Action(SORT_BY + i)));
        for (i, name) in ["value", "publisher", "type"].iter().enumerate() {
            for (theme, t) in [("light", &light), ("dark", &dark)] {
                let mut m = busy(130);
                sort(&mut m, i as u32);
                picture(&format!("{theme}-{name}"), &mut m, DEFAULT, 100, t);
                picture(&format!("{theme}-{name}-150"), &mut m, DEFAULT, 150, t);
                picture(&format!("{theme}-{name}-small"), &mut m, SMALLEST, 100, t);
                picture(&format!("{theme}-{name}-max"), &mut m, LARGE, 100, t);
            }
        }
        let mut m = busy(130);
        m.on_event(&Event::Action(SORT));
        picture("light-menu", &mut m, DEFAULT, 100, &light);
        m.on_event(&Event::Action(SORT));
        picture("dark-menu-small", &mut m, SMALLEST, 100, &dark);
        for (measure, name) in [
            (Measure::Mem, "memory"),
            (Measure::Disk, "disk"),
            (Measure::Gpu, "gpu"),
            (Measure::Net, "net"),
            (Measure::Procs, "processes"),
        ] {
            show(&mut m, |v| v.measure = measure);
            assert_eq!(m.view.measure, measure);
            picture(&format!("light-{name}"), &mut m, DEFAULT, 100, &light);
            picture(
                &format!("light-{name}-small"),
                &mut m,
                SMALLEST,
                100,
                &light,
            );
        }
        // Unknown values, of all apps and of some.
        lock(&m.shared.live).unknown.net = true;
        lock(&m.shared.live).unknown.gpu_apps = (1..20).collect();
        m.on_event(&Event::Tick);
        show(&mut m, |v| v.measure = Measure::Net);
        picture("light-unknown-net", &mut m, DEFAULT, 100, &light);
        show(&mut m, |v| v.measure = Measure::Gpu);
        m.list.scroll = 9999.0;
        picture("light-unknown-gpu-end", &mut m, DEFAULT, 100, &light);

        let mut m = busy(130);
        sort(&mut m, 2);
        typed(&mut m, "micro");
        picture("light-search", &mut m, DEFAULT, 100, &light);
        key(&mut m, VK_CONTROL);
        picture("dark-search-paused-small", &mut m, SMALLEST, 100, &dark);
        m.on_event(&Event::KeyUp { vk: VK_CONTROL.0 });
        m.list.clear_search();
        typed(&mut m, "long");
        show(&mut m, |v| v.measure = Measure::Net);
        picture("light-long", &mut m, DEFAULT, 100, &light);
        picture("light-long-small", &mut m, SMALLEST, 100, &light);
        picture("dark-long-max", &mut m, LARGE, 100, &dark);
        typed(&mut m, " nothing like it");
        picture("light-search-empty", &mut m, DEFAULT, 100, &light);
        picture("contrast-search-empty", &mut m, DEFAULT, 100, &contrast());

        // Keys through the whole list: the row with the focus is always there, and whole.
        let mut m = busy(130);
        sort(&mut m, 2);
        m.on_event(&Event::Focus(None));
        picture("light-first", &mut m, DEFAULT, 100, &light);
        let mut g = Gfx::offscreen(853, 959, 96.0).unwrap();
        let mut ui = Ui::default();
        let keys = std::iter::repeat_n(VK_DOWN, 130).chain([VK_PRIOR, VK_HOME, VK_END, VK_UP]);
        for vk in keys {
            let ev = Event::Key {
                vk: vk.0,
                ctrl: false,
                shift: false,
            };
            assert!(m.on_event(&ev));
            g.begin(light.bg_top);
            ui.begin();
            m.draw(&mut g, &mut ui, rect(0.0, 44.0, 853.0, 843.0), &light);
            assert!(!g.end());
            m.on_event(&Event::Focus(ui.focus));
            let row = ui.focused().expect("a row that is drawn");
            assert_eq!((row.role, row.rect.h), (Role::ListItem, ROW_H), "{vk:?}");
            assert!(row.selected);
        }
        picture("light-focus-end", &mut m, DEFAULT, 100, &light);
        picture("dark-focus-end-150", &mut m, DEFAULT, 150, &dark);
        picture("contrast-focus", &mut m, DEFAULT, 100, &contrast());
        m.list.scroll = 0.0;
        picture("contrast-top", &mut m, SMALLEST, 100, &contrast());

        picture(
            "light-waiting",
            &mut Monitor::new(shared(0)),
            DEFAULT,
            100,
            &light,
        );
        // A pinned moment with apps that have ended since.
        let mut m = busy(16);
        lock(&m.shared.live).now.truncate(5);
        m.on_event(&Event::Tick);
        show(&mut m, |v| v.pinned = Some(T0 + 170));
        picture("light-pinned", &mut m, DEFAULT, 100, &light);
        show(&mut m, |v| v.pinned = Some(T0 - 170));
        picture("light-pinned-nothing", &mut m, DEFAULT, 100, &light);
    }

    /// Time of a tick and of a frame. Run it in a release build.
    #[test]
    #[ignore = "measures"]
    fn list_speed() {
        let light = resolve(Mode::Light, Accent::Teal);
        for (n, size) in [(130, DEFAULT), (300, DEFAULT), (300, LARGE)] {
            let mut m = busy(n);
            let mut g = Gfx::offscreen(size.0 as u32, size.1 as u32, 96.0).unwrap();
            let mut ui = Ui::default();
            let r = rect(0.0, 44.0, size.0, size.1 - 116.0);
            let now = lock(&m.shared.live).now.clone();
            let (mut ticks, mut frames, mut keys, mut whole) = (vec![], vec![], vec![], vec![]);
            let us = |from: Instant| from.elapsed().as_secs_f64() * 1e6;
            for i in 0..200 {
                second(&m.shared, T0 + 300 + i, i % 60 == 0, &now);
                g.begin(light.bg_top);
                ui.begin();
                m.on_event(&Event::Tick);
                let start = Instant::now();
                update(&mut m);
                ticks.push(us(start));
                let start = Instant::now();
                m.draw(&mut g, &mut ui, r, &light);
                whole.push(us(start));
                let list = m.layout.list;
                let start = Instant::now();
                draw(&mut m, &mut g, &mut ui, list, &light);
                frames.push(us(start));
                g.end();
                m.focus = Some(SEARCH_ID);
                let start = Instant::now();
                m.on_event(&Event::Char('a'));
                keys.push(us(start));
                m.list.clear_search();
            }
            println!(
                "{n} apps at {size:?}: tick {:.0} \u{B5}s, list {:.0} \u{B5}s of {:.0} \u{B5}s per frame, key {:.0} \u{B5}s",
                median(ticks), median(frames), median(whole), median(keys)
            );
        }
    }

    /// The way from the messages of a real window to the list and back.
    #[test]
    #[ignore = "opens a window"]
    fn list_in_a_window() {
        use std::sync::atomic::Ordering::Relaxed;

        use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            SendMessageW, WM_CHAR, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP,
        };

        use crate::ui::window::{scale_of, with_ui, Window, WM_WIDGET};
        use crate::ui::WM_TICK;

        let shared = shared(100);
        let values: Vec<u64> = (1..=100).map(|i| 1000 - i).collect();
        second(&shared, T0, true, &cpu(&values));
        let hwnd: HWND = Window::open(shared.clone(), None).unwrap();
        shared.ui_hwnd.store(hwnd.0 as isize, Relaxed);
        let send = |msg: u32, w: usize, l: isize| {
            // SAFETY: plain call to a window of this thread.
            unsafe { SendMessageW(hwnd, msg, Some(WPARAM(w)), Some(LPARAM(l))) };
            pump();
        };
        let rows = || {
            with_ui(hwnd, |ui| {
                let rows = ui.widgets.iter().filter(|w| w.role == Role::ListItem);
                rows.map(|w| w.id - LIST_ROWS.start).collect::<Vec<_>>()
            })
            .unwrap()
        };
        let focus = || with_ui(hwnd, |ui| ui.focused().map(|w| (w.id, w.rect))).unwrap();
        pump();
        assert_eq!(rows()[..3], [1, 2, 3]);
        for i in 1..=60 {
            send(WM_KEYDOWN, VK_DOWN.0.into(), 0);
            assert_eq!(
                focus().unwrap().0,
                LIST_ROWS.start + i,
                "drawn, with the focus"
            );
        }
        send(WM_KEYDOWN, VK_HOME.0.into(), 0);
        assert_eq!(focus().unwrap().0, LIST_ROWS.start + 1);

        // Ctrl down: a new second changes nothing.
        let mut other = values.clone();
        other.reverse();
        send(WM_KEYDOWN, VK_CONTROL.0.into(), 0);
        second(&shared, T0 + 1, true, &cpu(&other));
        std::thread::sleep(HOLD);
        send(WM_TICK, 0, 0);
        assert_eq!(rows()[..3], [1, 2, 3]);
        send(WM_KEYUP, VK_CONTROL.0.into(), 0);
        // The row with the focus went to the end, and the view with it.
        assert_eq!(rows().last(), Some(&1));
        assert_eq!(focus().unwrap().0, LIST_ROWS.start + 1);
        send(WM_KEYDOWN, VK_HOME.0.into(), 0);
        assert_eq!(rows()[..3], [100, 99, 98]);

        // A click picks the app that is drawn there, and keeps it.
        let at = with_ui(hwnd, |ui| ui.get(LIST_ROWS.start + 98).map(|w| w.rect));
        let (at, scale) = (at.unwrap().unwrap(), scale_of(hwnd).unwrap());
        let px = |v: f32| (v * scale) as isize;
        let point = px(at.y + 20.0) << 16 | px(at.x + 100.0);
        send(WM_LBUTTONDOWN, 1, point);
        send(WM_LBUTTONUP, 0, point);
        assert_eq!(focus().unwrap(), (LIST_ROWS.start + 98, at));

        // Typing in the search box, and the sort menu.
        send(WM_WIDGET, SEARCH_ID as usize, 1);
        for c in "APP 07".bytes() {
            send(WM_CHAR, c.into(), 0);
        }
        assert_eq!(rows()[0], 79);
        send(WM_KEYDOWN, VK_ESCAPE.0.into(), 0);
        assert_eq!(rows()[0], 100);
        send(WM_WIDGET, SORT as usize, 0);
        let menu = with_ui(hwnd, |ui| {
            let items = ui
                .active()
                .iter()
                .map(|w| (w.id, w.name.clone(), w.selected));
            items.collect::<Vec<_>>()
        })
        .unwrap();
        assert_eq!(
            (menu.len(), menu[0].1.as_str(), menu[0].2),
            (4, "CPU", true)
        );
        send(WM_WIDGET, menu[2].0 as usize, 0);
        assert_eq!(rows()[0], 1, "by type and name");
        shared.ui_hwnd.store(0, Relaxed);
        Window::close(hwnd);
        pump();
        // Nothing holds on to the state behind the window once its threads are done.
        let begun = Instant::now();
        while Arc::strong_count(&shared) > 1 {
            assert!(begun.elapsed() < Duration::from_secs(5), "a thread stays");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
