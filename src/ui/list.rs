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
//! the app, wherever its row goes. The same holds while a menu or a dialog is open. When the
//! pointer leaves the list, or the menu closes and the pointer is elsewhere, the rows are put in
//! order at once; when the pointer only rests, with the next second.
//!
//! **Actions.** A row and its menu button have the ID of the app in their own, so what is clicked
//! is the app that was drawn there. What happens then is up to `actions.rs`.
//!
//! **Thread.** The search for windows can take long, so it has a thread of its own. It gets no
//! reference to the screen, nobody waits for it, and it ends with the window.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet, VecDeque};
use std::mem::take;
use std::ops::Range as Lines;
use std::sync::atomic::Ordering::Acquire;
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::Win32::UI::Input::KeyboardAndMouse::{
    VIRTUAL_KEY, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_NEXT, VK_PRIOR,
    VK_UP,
};

use crate::apps::{self, AppKind, AppMeta, Registry};
use crate::control::{self, Activity, Prio};
use crate::dump;
use crate::facts::Sign;
use crate::lang;
use crate::model::*;
use crate::pack;
use crate::recorder::{lock, Query, Reply, Shared, Unknown, WriterMsg};
use crate::ui::actions::{why_not, Verb};
use crate::ui::dialog;
use crate::ui::fmt;
use crate::ui::gfx::{Align, Font, Gfx, Rect};
use crate::ui::graph::{self, Pt, Scale};
use crate::ui::kit::{self, edge, faded, font, mix, rect, Look};
use crate::ui::monitor::{worth, Monitor, Part, View, DEVICE, LIST_IDS, LIST_PROCS, LIST_ROWS};
use crate::ui::parts::{self, COUNT, HEADING, INDENT, NAME, SMALL, TEXT};
use crate::ui::procs::{self, Procs, FEW, LINE_H};
use crate::ui::screens::{Cmd, Panel};
use crate::ui::scroll::Scroll;
use crate::ui::theme::{Color, Theme};
use crate::ui::timebar::{app_text, app_value, from_ring, Range};
use crate::ui::widgets::{
    high_contrast_theme, inside, Event, Menu, MenuItem, Role, TextBox, Ui, Widget, SEARCH_ID,
};
use crate::ui::WM_QUERY_DONE;

pub mod own;
pub mod table;

/// Height of a row at every window size.
pub const ROW_H: f32 = parts::ROW_H;

const SORT: u32 = LIST_IDS.start;
const CLEAR: u32 = SORT + 1;
const PAUSED: u32 = SORT + 2;
const NOTE: u32 = SORT + 3;
const BAR: u32 = SORT + 4;
/// Shows or hides the apps that use next to nothing.
const QUIET: u32 = SORT + 5;
/// Actions of the sort menu, in the order of `SORTS`.
const SORT_BY: u32 = SORT + 8;
/// Group headings, plus the `AppKind`.
const HEAD: u32 = SORT + 16;
/// Buttons of the open row. `PRIORITY` is also the owner of its menu: see `actions.rs`.
const END: u32 = SORT + 24;
const SUSPEND: u32 = SORT + 25;
pub const PRIORITY: u32 = SORT + 26;
const DETAILS: u32 = SORT + 27;
pub const ALL_PROCS: u32 = SORT + 28;
/// The button in place of the rows when the search finds nothing.
const RESET: u32 = SORT + 29;
/// The memory dump of a process of the open row, and the button that stops it.
const DUMP: u32 = SORT + 30;
const DUMP_STOP: u32 = SORT + 31;
/// The line above a list about one device, and its button.
const HEADLINE: u32 = SORT + 32;
const SHOW_ALL: u32 = SORT + 33;
/// The check box that leaves out the programs of Windows, and the line that stands for them.
const HIDE: u32 = SORT + 34;
const WINDOWS: u32 = SORT + 35;
const SORTS: [SortBy; 4] = [
    SortBy::Measure,
    SortBy::Publisher,
    SortBy::AppType,
    SortBy::Priority,
];

/// How long rows keep their place after the list was used.
///
/// The next second puts them in order, so they are held for 2 seconds on average.
const HOLD: Duration = Duration::from_millis(1500);
/// A pointer that moves less than this is at rest: a mouse nobody touches can tremble.
const TREMBLE: f32 = 3.0;
/// Columns of a mini graph.
const COLUMNS: i64 = 60;
/// What the live ring has.
const RING_SECS: i64 = 300;
/// The database is asked again this long after it gave no answer.
const RETRY: Duration = Duration::from_secs(10);
/// How long the use of a microphone and the like is shown after it ended, in seconds.
const RECENT: i64 = 3600;
/// Setting for all lists: "0" once the programs of Windows are listed like all others.
const HIDE_KEY: &str = "hide_windows";
const HIDE_TEXT: &str = n!("Hide Windows programs");

/// One list row.
#[derive(Clone, PartialEq, Debug)]
pub struct RowVm {
    pub app: u32,
    pub name: String,
    /// `AppMeta::by`: who has signed it, or else "Unsigned" or the company it claims.
    pub publisher: String,
    /// `publisher` is a warning.
    pub unsigned: bool,
    pub path: String,
    /// By `apps::kind`.
    pub kind: AppKind,
    /// What is in force for it now, also in a list of the past.
    pub state: control::State,
    /// As in `Shared::activity`.
    pub activity: [i64; 4],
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
    /// The CPU priority that was set, from high to low. Apps without one go last.
    Priority,
}

/// One line of the list.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Line {
    Head(AppKind),
    /// Index in `State::rows`.
    Row(usize),
    /// The buttons of the open row, which is this index.
    Actions(usize),
    /// How far the memory dump of one of its processes is.
    Dump,
    /// A process of the open row: its place in `State::procs`, and how far it is indented.
    Proc(usize, u8),
    /// Shows all processes of the open row, of which there are this many, or few again.
    MoreProcs(usize),
    /// Stands for this many apps that use next to nothing.
    Quiet(usize),
    /// Stands for the programs of Windows. When they are shown, they follow it.
    Windows,
}

impl Line {
    fn height(self) -> f32 {
        match self {
            Line::Proc(..) => LINE_H,
            _ => ROW_H,
        }
    }
}

/// What the list keeps between frames: `Monitor::list`.
#[derive(Default)]
pub struct State {
    snap: Snap,
    /// The list is about one device.
    own: Option<own::Own>,
    /// All apps of `snap`, in order.
    rows: Vec<RowVm>,
    /// What the search leaves of `rows`, with the headings.
    lines: Vec<Line>,
    /// Where each of `lines` begins, and where the last one ends.
    tops: Vec<f32>,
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
    /// Where the pointer was when it last moved over the list. `None`: it is elsewhere.
    pointer: Option<(f32, f32)>,
    /// A menu or a dialog is open.
    asking: bool,
    /// The rows were not put in order when they were last made.
    held: bool,

    scroll: Scroll,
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
    /// The app whose row is open, and its processes.
    open: Option<u32>,
    procs: Procs,
    all_procs: bool,
    /// Where the button for the priority was last drawn.
    anchor: Rect,
    /// Apps that use next to nothing are listed too.
    show_quiet: bool,
    /// The setting `HIDE_KEY`, as the lines were made with it.
    hide: bool,
    /// The programs of Windows are shown all the same, until the setting changes.
    show_windows: bool,
    /// They use the most, so their line stands above all others.
    windows_first: bool,
    /// What the bars are a share of, in the unit of the values. `None`: not known, so no bars.
    whole: Option<u64>,
    /// An app with a value below this is quiet. 0: none is.
    quiet_below: u64,
    /// `Shared::rules_gen` when the rows were last marked.
    rules_gen: u32,
    /// A frame was drawn since the last tick; none is while the window is minimized.
    drawn: bool,

    pub table: table::State,
    looker: Looker,
    /// Apps with a window now, and all that had one since this window was opened.
    windowed: HashSet<u32>,
    /// `windowed` is known.
    looked: bool,
    had_window: HashSet<u32>,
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
            SortBy::Priority => (r.state.prio.map(|p| p as u64), 0, String::new()),
        };
        (Reverse(value), group, text, r.name.to_lowercase())
    });
}

/// Rows whose name, publisher or path contains `query`, without case.
pub fn filter<'a>(rows: &'a [RowVm], query: &str) -> Vec<&'a RowVm> {
    let query = query.to_lowercase();
    rows.iter().filter(|r| matches(r, &query)).collect()
}

/// `query` is in small letters.
fn matches(r: &RowVm, query: &str) -> bool {
    let has = |s: &str| s.to_lowercase().contains(query);
    query.is_empty() || has(&r.name) || has(&r.publisher) || has(&r.path)
}

/// The lines that are at least partly in view.
fn visible_rows(scroll: f32, height: f32, tops: &[f32]) -> Lines<usize> {
    let count = tops.len().saturating_sub(1);
    let from = tops.partition_point(|top| *top <= scroll).max(1) - 1;
    let to = tops.partition_point(|top| *top < scroll + height);
    from.min(count)..to.clamp(from.min(count), count)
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

impl Second {
    /// With a chosen device the apps are those that used it, for the seconds that is known.
    fn new(row: &Row, view: &View) -> Second {
        if own::device(view).is_some() {
            let (apps, n) = own::apps(&row.by_dev, view)
                .map_or_else(Default::default, |(a, n)| (pack::encode(&a, true), n));
            return Second {
                t: row.t,
                n,
                gpu_known: true,
                energy_known: true,
                apps,
            };
        }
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
    /// `secs` of the range were recorded.
    fn new(span: (i64, i64), secs: i64, step: i64) -> Minis {
        Minis {
            width: ((secs + COLUMNS - 1) / COLUMNS).max(step),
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

/// The stretches of the range that have values, as far as the graph knows them, and their seconds.
fn recorded(m: &Monitor) -> (Vec<(i64, i64)>, i64) {
    let mut parts = vec![m.visible()];
    if !m.timebar.waiting() {
        let axis = m.axis();
        let known = axis.parts().iter().filter(|p| !p.empty);
        parts = known.map(|p| (p.from, p.to)).collect();
    }
    let secs = parts.iter().map(|p| p.1.saturating_sub(p.0));
    let secs = secs.fold(0, i64::saturating_add);
    (parts, secs)
}

/// The graph has got new points from the database. Only now it is known where nothing was
/// recorded, on which the mini graphs shall not spend their columns.
pub fn points_changed(m: &mut Monitor) {
    if recorded(m).0 != [m.visible()] {
        reload_minis(m);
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
            let level = level_for(recorded(m).1);
            // The seconds may be gone already where the graph has minutes.
            let least = m.timebar.level;
            ask_rows(
                m,
                if least.secs() > level.secs() {
                    least
                } else {
                    level
                },
            );
        }
    }
}

fn ask_rows(m: &mut Monitor, level: Level) {
    let (parts, secs) = recorded(m);
    let max_rows = 2 * COLUMNS as u32;
    let id = if let Some(device) = own::device(&m.view) {
        // Times without a recording have no rows, so they need no question of their own.
        let (from, to) = m.visible();
        let query = Query::DevRows {
            level,
            from,
            to,
            device,
            width: Minis::new((from, to), secs, level.secs()).width,
        };
        m.ask(Part::List, query)
    } else if let [(from, to)] = parts[..] {
        let query = Query::Rows {
            level,
            from,
            to,
            max_rows,
        };
        m.ask(Part::List, query)
    } else {
        let job = Box::new(move |db: &mut crate::db::Db| {
            let mut out = Vec::new();
            for (from, to) in parts {
                let share = (to - from) as f64 / secs.max(1) as f64;
                let rows = (share * f64::from(max_rows)).ceil() as u32;
                out.extend(db.rows(level, from, to, rows.max(1))?);
            }
            Ok(Reply::Rows(out))
        });
        m.ask_db(Part::List, job)
    };
    m.list.ask_again = false;
    m.list.asked = id.map(|id| (id, level));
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
        let ring: Vec<Second> = ring.map(|r| Second::new(r, &m.view)).collect();
        let seen = live.ring.back().map(|r| r.t);
        (ring, seen, is_off(measure, &live.unknown))
    };
    let mut minis = Minis::new(span, recorded(m).1, level.secs());
    let rows: Vec<Second> = rows.iter().map(|r| Second::new(r, &m.view)).collect();
    minis.feed(&rows, measure, level == Level::S1, i64::MIN, false);
    minis.feed(&ring, measure, true, after, off);
    minis.slide(span);
    minis.seen = Some(seen.unwrap_or(i64::MIN));
    m.list.minis = minis;
}

// --- Rows ---

/// Brings the rows up to date. Called for each frame, but does something only after a change.
fn update(m: &mut Monitor) {
    m.list.take_hide(&m.shared);
    if m.shared.rules_gen.load(Acquire) != m.list.rules_gen {
        // At once, also while the list is paused: it is what the user has just asked for.
        m.list.mark(&m.shared);
    }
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
        table::take_now(m);
    }
    if take(&mut m.list.changed) {
        own::take_now(m);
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
            fresh.extend(newer.map(|r| Second::new(r, &m.view)));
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
        m.list.set_moment(&m.view, t, Some((&row, apps)));
    } else {
        ask_moment(m, Level::S1, t);
    }
}

fn ask_moment(m: &mut Monitor, level: Level, t: i64) {
    let id = m.ask(Part::List, Query::Moment { level, t });
    m.list.moment = id.map(|id| (id, level));
    if id.is_none() {
        m.list.set_moment(&m.view, t, None);
    }
}

fn unsigned(meta: &AppMeta) -> bool {
    matches!(meta.sign, Sign::None | Sign::Bad)
}

fn new_row(app: u32, reg: &Registry) -> RowVm {
    let meta = reg.meta(app).cloned().unwrap_or_default();
    RowVm {
        app,
        kind: apps::kind(&meta, false),
        publisher: meta.by().into(),
        unsigned: unsigned(&meta),
        name: meta.name,
        path: meta.path,
        state: control::State::default(),
        activity: [0; 4],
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
    fn set_moment(&mut self, view: &View, t: i64, moment: Option<(&Row, Vec<Entry>)>) {
        let own = own::device(view).map(|_| {
            let (none, no_apps) = (Row::default(), Vec::new());
            let (row, all) = moment.as_ref().map_or((&none, &no_apps), |m| (m.0, &m.1));
            own::of_moment(view, row, all)
        });
        let (sys, apps) = moment.map_or(Default::default(), |(r, apps)| (r.sys.clone(), apps));
        self.snap.at = Some(t);
        self.snap.apps = apps;
        self.snap.secs = sys.n;
        self.own = own.map(|(apps, secs, own)| {
            (self.snap.apps, self.snap.secs) = (apps, secs);
            own
        });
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
        let used = self.asking || self.used.is_some_and(|t| t.elapsed() < HOLD);
        let hold = used && !resort && !self.rows.is_empty();
        self.held = hold;
        let snap = &self.snap;
        let known = self.own.as_ref().is_none_or(|o| !o.no_now);
        let all_run = snap.at.is_none() && self.own.is_none();
        let table = Some(&self.table).filter(|t| t.on);
        let set = |row: &mut RowVm, e: &Entry| {
            row.value = match table {
                Some(table) => table.row_value(e.id),
                None => value_of(measure, e, snap).filter(|_| known),
            };
            row.procs = e.v[A_PROCS].try_into().unwrap_or(u32::MAX);
            row.running = all_run || snap.running.contains(&e.id);
        };
        if hold {
            let now: HashMap<u32, &Entry> = snap.apps.iter().map(|e| (e.id, e)).collect();
            for row in &mut self.rows {
                match now.get(&row.app) {
                    Some(e) => set(row, e),
                    None => (row.value, row.procs, row.running) = (Some(0), 0, false),
                }
            }
            self.mark(shared);
            let saving = self.procs.dump.is_some();
            self.weigh(shared, measure, true);
            if let Some(app) = self.open.filter(|_| saving != self.procs.dump.is_some()) {
                self.relist_around(app);
            }
            return;
        }
        let before = self.spot().filter(|_| self.follow);
        let before = before.map(|at| self.top(at));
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
                        (&mut row.name, meta.name.as_str()),
                        (&mut row.publisher, meta.by()),
                    ] {
                        if to != from {
                            *to = from.into();
                        }
                    }
                    row.unsigned = unsigned(meta);
                    row.kind = self.kind_of(e.id, meta, row.running);
                    if row.kind == AppKind::Background && self.table.has_window(e.id) {
                        row.kind = AppKind::App;
                    }
                }
                self.rows.push(row);
            }
        }
        self.mark(shared);
        self.weigh(shared, measure, false);
        match self.table.on {
            true => self.table.sort_rows(&mut self.rows),
            false => sort_rows(&mut self.rows, self.by),
        }
        self.relist();
        if let (Some(from), Some(to)) = (before, self.spot()) {
            self.scroll.y += self.top(to) - from;
        }
    }

    /// Takes what is in force for the apps, and what they use.
    fn mark(&mut self, shared: &Shared) {
        self.rules_gen = shared.rules_gen.load(Acquire);
        let none = control::State::default();
        {
            let rules = lock(&shared.rules);
            for row in &mut self.rows {
                let new = rules.apps.get(&row.app).unwrap_or(&none);
                if row.state != *new {
                    row.state = new.clone();
                }
            }
        }
        self.procs.mark(shared);
        let activity = lock(&shared.activity);
        for row in &mut self.rows {
            row.activity = activity.get(&row.app).copied().unwrap_or_default();
        }
    }

    /// What the bars are a share of, which apps are quiet, and the processes of the open row,
    /// which stay in their place with `hold`.
    fn weigh(&mut self, shared: &Shared, measure: Measure, hold: bool) {
        let known = self.rows.iter().filter_map(|r| r.value);
        let whole = match measure {
            // On the Temp tab the values are those of the CPU: see `app_value`.
            Measure::Cpu | Measure::Gpu | Measure::Temp => Some(10_000),
            Measure::Mem => {
                let live = lock(&shared.live);
                live.ring.back().and_then(|r| r.sys.v[S_MEM_TOTAL])
            }
            Measure::Disk | Measure::Net | Measure::Procs | Measure::Power => {
                let lost = self.own.as_ref().map_or(0, |o| o.lost);
                Some(known.sum::<u64>() + lost)
            }
        };
        self.whole = whole.filter(|w| *w > 0);
        self.quiet_below = match measure {
            Measure::Cpu | Measure::Gpu | Measure::Temp => 10,
            Measure::Mem => self.whole.map_or(0, |w| w / 100),
            Measure::Disk | Measure::Net | Measure::Power => 1,
            Measure::Procs => 0,
        };
        if self.own.is_some() {
            self.quiet_below = 0; // each of them has used it
        }
        if !hold {
            let measure = match self.table.on {
                true => self.table.lead_measure(),
                false => Some(measure),
            };
            self.windows_first = measure.is_some_and(|m| self.windows_lead(m));
        }
        if let Some(app) = self.open {
            table::fill(self, shared, app, hold);
        }
    }

    /// What an app is here. One that has ended keeps the window it had.
    fn kind_of(&self, app: u32, meta: &AppMeta, running: bool) -> AppKind {
        let had = !running && self.had_window.contains(&app);
        apps::kind(meta, had || self.windowed.contains(&app))
    }

    /// `kind_of` for an app of the time the list shows.
    pub fn kind_now(&self, app: u32, meta: &AppMeta) -> AppKind {
        let running = self.snap.at.is_none() || self.snap.running.contains(&app);
        self.kind_of(app, meta, running)
    }

    /// Whether Windows itself uses more than any app, and so much that it matters.
    fn windows_lead(&self, measure: Measure) -> bool {
        let worth = match measure {
            Measure::Procs => return false, // it always has the most
            Measure::Mem => 0,
            Measure::Power => 150,
            _ if self.own.as_ref().is_some_and(|o| o.sums) => 0,
            _ => worth(measure),
        };
        let (mut all, mut windows, mut most) = (0, 0, 0);
        for row in &self.rows {
            let v = row.value.unwrap_or(0);
            all += v;
            match row.kind {
                // Packed memory is that of all apps.
                AppKind::Windows if row.path != apps::COMPRESSED => windows += v,
                AppKind::Windows => {}
                _ => most = v.max(most),
            }
        }
        all >= worth && windows > most
    }

    /// The row is one of those that the line `Line::Windows` stands for. The open row stays where
    /// it was opened.
    fn is_left_out(&self, row: &RowVm) -> bool {
        self.hide
            && row.kind == AppKind::Windows
            && (self.show_windows || self.open != Some(row.app))
    }

    /// How many programs of Windows are left out, and what they use together. `None`: not known.
    fn left_out(&self) -> (usize, Option<u64>) {
        let rows = self.rows.iter().filter(|r| self.is_left_out(r));
        let values = rows.clone().filter_map(|r| r.value);
        (rows.count(), values.reduce(|a, b| a + b))
    }

    /// Takes the setting, which another list may have changed.
    fn take_hide(&mut self, shared: &Shared) {
        let hide = hides_windows(shared);
        if hide != self.hide {
            (self.hide, self.show_windows) = (hide, false);
            match self.open {
                Some(app) => self.relist_around(app),
                None => self.relist(),
            }
        }
    }

    /// Makes the lines from the rows, after the rows, the search or what is open have changed.
    /// Quiet apps are left out unless they are searched for, but never all apps. The programs of
    /// Windows are one line at the end, or at the top while they lead. The table by name is in three
    /// groups, and there they are the last one.
    fn relist(&mut self) {
        self.table.status_due = true;
        let mut lines = take(&mut self.lines);
        lines.clear();
        let (below, open) = (self.quiet_below, self.open);
        let quiet =
            |r: &RowVm| below > 0 && Some(r.app) != open && r.value.is_none_or(|v| v < below);
        let query = self.search.text.trim();
        let fold = query.is_empty() && !self.rows.iter().all(quiet);
        let mut folded = 0;
        let mut head = None;
        let mut windows = Vec::new();
        let by_type = self.table.by_type();
        let mut last = None; // where the group of Windows begins
        let small = query.to_lowercase();
        for (i, hit) in self.rows.iter().enumerate() {
            if !matches(hit, &small) && !self.table.finds(hit.app, &small) {
                continue;
            }
            if query.is_empty() && self.is_left_out(hit) {
                windows.push(i);
                continue;
            }
            if fold && quiet(hit) {
                folded += 1;
                if !self.show_quiet {
                    continue;
                }
            }
            let grouped = by_type || self.by == SortBy::AppType && !self.table.on;
            if grouped && head != Some(hit.kind) {
                head = Some(hit.kind);
                if hit.kind == AppKind::Windows {
                    last = Some(lines.len());
                }
                // An open one stands below the line for all of them, which is the heading then.
                let one_line = by_type && hit.kind == AppKind::Windows && self.hide;
                if !one_line || !query.is_empty() {
                    lines.push(Line::Head(hit.kind));
                }
            }
            self.push_row(i, &mut lines);
        }
        if folded > 0 {
            lines.push(Line::Quiet(folded));
        }
        if !windows.is_empty() {
            let mut part = vec![Line::Windows];
            for i in windows.into_iter().filter(|_| self.show_windows) {
                self.push_row(i, &mut part);
            }
            let at = match (by_type, self.windows_first) {
                (true, _) => last.unwrap_or(lines.len()),
                (_, true) => 0,
                _ => lines.len(),
            };
            lines.splice(at..at, part);
        }
        self.tops.clear();
        self.tops.push(0.0);
        let mut end = 0.0;
        self.tops.extend(lines.iter().map(|line| {
            end += match line {
                Line::Dump => ROW_H,
                _ if self.table.on => table::ROW_H,
                _ => line.height(),
            };
            end
        }));
        self.lines = lines;
        if let Some(at) = self.line_of(self.selected) {
            self.at = at;
        }
    }

    /// Adds the line of a row, and those below it if it is open.
    fn push_row(&self, i: usize, lines: &mut Vec<Line>) {
        lines.push(Line::Row(i));
        if Some(self.rows[i].app) != self.open {
            return;
        }
        if !self.table.on {
            lines.push(Line::Actions(i));
        }
        if self.procs.dump.is_some() {
            lines.push(Line::Dump);
        }
        if self.table.on {
            let all = self.procs.lines.iter().map(|p| p.depth).enumerate();
            let some = self.procs.lines.len() > 1;
            lines.extend(all.filter(|_| some).map(|(i, d)| Line::Proc(i, d)));
            return;
        }
        let n = self.procs.shown(false).len();
        let most = if self.all_procs { usize::MAX } else { FEW };
        let shown = self.procs.shown(self.all_procs && n > FEW);
        let shown = shown.into_iter().take(most);
        lines.extend(shown.map(|(i, depth)| Line::Proc(i, depth)));
        if n > FEW {
            lines.push(Line::MoreProcs(n));
        }
    }

    fn line_of(&self, app: Option<u32>) -> Option<usize> {
        self.stops().find(|s| Some(s.1) == app).map(|s| s.0)
    }

    /// Where a line begins.
    fn top(&self, line: usize) -> f32 {
        self.tops.get(line).copied().unwrap_or_default()
    }

    /// Line and app of each row.
    fn stops(&self) -> impl DoubleEndedIterator<Item = (usize, u32)> + '_ {
        let row = |(at, line): (usize, &Line)| match line {
            Line::Row(i) => Some((at, self.rows[*i].app)),
            _ => None,
        };
        self.lines.iter().enumerate().filter_map(row)
    }

    fn select(&mut self, app: u32) {
        self.selected = Some(app);
        self.table.picked = None;
        if let Some(at) = self.line_of(self.selected) {
            self.at = at;
        }
        self.reveal = true;
    }

    /// Moves the selection by a key. False when it is none of those keys or there are no rows.
    fn step(&mut self, vk: VIRTUAL_KEY, list: Rect, entering: bool) -> bool {
        let stops: Vec<(usize, u32)> = self.stops().collect();
        let page = ((list.h / ROW_H) as usize).saturating_sub(1).max(1);
        let here = stops.iter().position(|s| Some(s.1) == self.selected);
        let lines: Vec<usize> = stops.iter().map(|s| s.0).collect();
        let Some(to) = self.goal(vk, &lines, here, page, entering) else {
            return false;
        };
        self.select(stops[to].1);
        self.grab = Some(LIST_ROWS.start + stops[to].1);
        self.follow = true;
        self.used = Some(Instant::now());
        true
    }

    /// Which of the rows that begin at `lines` a key leads to from `here`. `None` when it is none
    /// of those keys or there are no rows.
    fn goal(
        &self,
        vk: VIRTUAL_KEY,
        lines: &[usize],
        here: Option<usize>,
        page: usize,
        entering: bool,
    ) -> Option<usize> {
        let last = lines.len().checked_sub(1)?;
        let first_seen = self.tops.partition_point(|top| *top < self.scroll.y);
        // Without a selection a key goes to where the list is, or to where the app was.
        let near = |line: usize| lines.iter().position(|l| *l >= line).unwrap_or(last);
        Some(match (vk, here) {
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
            _ => return None,
        })
    }

    /// True when the search text has changed.
    fn searched(&mut self, before: &str) -> bool {
        let changed = self.search.text != before;
        if changed {
            self.scroll.y = 0.0;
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

    /// The pointer is at a place of the list, `Some`, or elsewhere. True when the rows were held
    /// for it and are let go now.
    fn point(&mut self, at: Option<(f32, f32)>) -> bool {
        let Some((x, y)) = at else {
            return self.pointer.take().is_some() && self.let_go();
        };
        let far = |old: (f32, f32)| (x - old.0).abs().max((y - old.1).abs()) >= TREMBLE;
        if self.pointer.is_none_or(far) {
            (self.pointer, self.used) = (at, Some(Instant::now()));
        }
        false
    }

    /// Puts the rows in order with the next frame, if they were held. True when there is one.
    fn let_go(&mut self) -> bool {
        self.used = None;
        // Ctrl goes on holding them.
        let go = self.held && !self.asking && !self.paused;
        self.changed |= go;
        go
    }

    /// Height of all lines.
    fn height(&self) -> f32 {
        self.top(self.lines.len())
    }

    /// The mouse is dragging the scroll bar.
    pub fn dragged(&self) -> bool {
        self.scroll.dragged() || self.table.dragged()
    }
}

// --- Events ---

/// The app of a row.
fn app_of(id: u32) -> Option<u32> {
    LIST_ROWS.contains(&id).then(|| id - LIST_ROWS.start)
}

/// The ID of the process of a line in the open row.
fn pid_of(id: u32) -> Option<u32> {
    LIST_PROCS.contains(&id).then(|| id - LIST_PROCS.start)
}

impl State {
    /// The line of a process, and where it is in a list at `r`.
    fn proc_line(&self, pid: u32, r: Rect) -> Option<(usize, Rect)> {
        let here = |l: &Line| matches!(l, Line::Proc(i, _) if self.procs.lines.get(*i).is_some_and(|p| p.key.pid == pid));
        let at = self.lines.iter().position(here)?;
        let y = r.y + self.top(at) - self.scroll.y;
        let w = r.w - INDENT - PAD;
        Some((at, rect(r.x + INDENT, y, w, LINE_H)))
    }

    /// An arrow key on a process: to the next one, or out of the open row at its ends.
    fn step_proc(&mut self, vk: VIRTUAL_KEY, at: usize, list: Rect) -> bool {
        let to = if vk == VK_UP { at - 1 } else { at + 1 };
        let Some(Line::Proc(i, _)) = self.lines.get(to).copied() else {
            self.selected = self.open;
            if vk == VK_DOWN {
                return self.step(vk, list, false);
            }
            let Some(app) = self.open else {
                return false;
            };
            self.select(app);
            self.grab = Some(LIST_ROWS.start + app);
            return true;
        };
        self.grab = self
            .procs
            .lines
            .get(i)
            .map(|p| LIST_PROCS.start + p.key.pid);
        self.scroll.set(list, self.height());
        self.scroll.reveal(self.top(to), self.top(to + 1));
        self.used = Some(Instant::now());
        true
    }

    /// Makes the lines again and keeps the row of `app` where it is on the screen.
    fn relist_around(&mut self, app: u32) {
        let from = self.line_of(Some(app)).map(|at| self.top(at));
        self.relist();
        if let (Some(from), Some(to)) = (from, self.line_of(Some(app))) {
            self.scroll.y = (self.scroll.y + self.top(to) - from).max(0.0);
        }
        self.used = Some(Instant::now());
    }
}

/// True when the screen must be redrawn. For a `Key`, also that nobody else shall use it.
pub fn on_event(m: &mut Monitor, ev: &Event) -> bool {
    if let Some(used) = table::on_event(m, ev) {
        return used;
    }
    let (list, focus) = (m.layout.list, m.focus);
    let s = &mut m.list;
    match *ev {
        Event::Tick => {
            s.old = true;
            if take(&mut s.drawn) {
                s.looker.look(&m.shared);
            }
            false // the next frame does the work, and there is one if there is a new row
        }
        Event::QueryDone => {
            let ruled = m.shared.rules_gen.load(Acquire) != s.rules_gen;
            s.take_results(&m.shared) | ruled
        }
        Event::Action(SHOW_ALL) => {
            s.grab = Some(DEVICE);
            let device = None;
            m.set_view(View { device, ..m.view })
        }
        Event::Action(SORT) => {
            s.menu = true;
            true
        }
        Event::Action(CLEAR | RESET) => {
            s.grab = Some(SEARCH_ID);
            s.clear_search()
        }
        Event::Action(id) if LIST_ROWS.contains(&id) => {
            // Opens the row in place, or closes it. One is open at a time.
            let app = id - LIST_ROWS.start;
            s.open = (s.open != Some(app)).then_some(app);
            s.all_procs = false;
            s.procs = Procs::default();
            if let Some(app) = s.open {
                s.procs.update(&m.shared, app, false);
            }
            s.selected = Some(app);
            s.relist_around(app);
            true
        }
        Event::Action(QUIET) => {
            s.show_quiet = !s.show_quiet;
            s.relist();
            true
        }
        Event::Action(HIDE) => {
            hide_windows(&m.shared, !hides_windows(&m.shared));
            true // the next frame takes it, and every other list
        }
        Event::Action(WINDOWS) => {
            s.show_windows = !s.show_windows;
            s.relist();
            if let Some(at) = s.lines.iter().position(|l| *l == Line::Windows) {
                // At the lower end of the list one would not see that something has opened.
                let end = (at + 4).min(s.lines.len());
                s.scroll.set(list, s.height());
                s.scroll.reveal(s.top(at), s.top(end));
            }
            true
        }
        // Something leads to this app: its row is opened, wherever it is and if it is left out.
        Event::Filter(app) => {
            s.search.clear();
            s.open = Some(app);
            s.all_procs = false;
            s.procs = Procs::default();
            s.procs.update(&m.shared, app, false);
            s.relist();
            s.select(app);
            true
        }
        Event::Action(DUMP_STOP) => {
            dump::cancel();
            true
        }
        Event::Action(a @ (END | SUSPEND | PRIORITY | DETAILS | ALL_PROCS)) => {
            let Some(app) = s.open else {
                return false;
            };
            let paused = s.rows.iter().any(|r| r.app == app && r.state.paused);
            m.commands.push(match a {
                END => Cmd::Act(app, Verb::Kill),
                SUSPEND if paused => Cmd::Act(app, Verb::Resume),
                SUSPEND => Cmd::Act(app, Verb::Suspend),
                PRIORITY => Cmd::AppMenu {
                    app,
                    owner: PRIORITY,
                    anchor: s.anchor,
                },
                DETAILS => Cmd::Open(Panel::App(app)),
                _ => {
                    s.all_procs = !s.all_procs;
                    s.relist_around(app);
                    return true;
                }
            });
            true
        }
        Event::Action(id) if LIST_PROCS.contains(&id) => {
            let Some((_, line)) = pid_of(id).and_then(|pid| s.proc_line(pid, list)) else {
                return false;
            };
            let found = pid_of(id).and_then(|pid| s.procs.find(pid));
            let cmd = found.and_then(|p| p.open(id, procs::button(line)));
            m.commands.extend(cmd);
            true
        }
        Event::Context { id, x, y } if LIST_PROCS.contains(&id) => {
            let found = pid_of(id).and_then(|pid| s.procs.find(pid));
            let cmd = found.and_then(|p| p.open(id, rect(x, y, 0.0, 0.0)));
            m.commands.extend(cmd);
            true
        }
        Event::Context { id, x, y } => {
            let Some(app) = app_of(id) else {
                return false;
            };
            m.commands.push(Cmd::AppMenu {
                app,
                owner: LIST_ROWS.start + app,
                anchor: rect(x, y, 0.0, 0.0),
            });
            true
        }
        Event::Action(a) => {
            let Some(by) = a.checked_sub(SORT_BY).and_then(|i| SORTS.get(i as usize)) else {
                return false;
            };
            s.by = *by;
            s.scroll.y = 0.0;
            s.follow = false;
            s.changed = true;
            s.resort = true;
            true
        }
        Event::Focus(id) => {
            let app = id.and_then(app_of);
            if let Some(app) = app {
                // Not when a menu that the mouse has opened gives the focus back.
                s.follow |= s.selected != Some(app);
                s.select(app);
            }
            app.is_some()
        }
        Event::Key { vk, ctrl, shift } => {
            let vk = VIRTUAL_KEY(vk);
            if vk == VK_CONTROL {
                return !std::mem::replace(&mut s.paused, true);
            }
            if !ctrl {
                s.paused = false; // its release was not seen
            }
            let process = focus.and_then(pid_of);
            if let Some((at, _)) = process.and_then(|pid| s.proc_line(pid, list)) {
                match vk {
                    VK_UP | VK_DOWN => return s.step_proc(vk, at, list),
                    VK_DELETE => {
                        let found = process.and_then(|pid| s.procs.find(pid));
                        m.commands.extend(found.and_then(|p| p.end(shift)));
                        return true;
                    }
                    _ => {}
                }
            }
            let in_search = focus == Some(SEARCH_ID);
            // The arrow keys also go on from the buttons of the open row.
            let in_rows = focus.is_none_or(|id| {
                app_of(id).is_some()
                    || [QUIET, WINDOWS].contains(&id)
                    || (END..=ALL_PROCS).contains(&id)
                    || id == DUMP_STOP
            });
            if vk == VK_ESCAPE {
                return s.clear_search();
            }
            let into = in_search && matches!(vk, VK_DOWN | VK_NEXT);
            if in_rows || into {
                return s.step(vk, list, into);
            }
            in_search && s.typed(&m.shared, ev)
        }
        Event::Char(_) => focus == Some(SEARCH_ID) && s.typed(&m.shared, ev),
        Event::KeyUp { vk } => {
            let was = vk == VK_CONTROL.0 && take(&mut s.paused);
            s.old |= was;
            was
        }
        Event::Wheel { x, y, .. } => {
            let over = y >= m.layout.search.y && y < list.y + list.h && x >= 0.0;
            if over {
                s.used = Some(Instant::now());
                s.follow = false;
                s.scroll.on_event(ev);
            }
            over
        }
        Event::MouseDown { x, y } => {
            // The row under the pointer has just got the focus. It must not move away from it.
            s.reveal = false;
            s.follow = false;
            if inside(parts::row(list), x, y) {
                (s.pointer, s.used) = (Some((x, y)), Some(Instant::now()));
            }
            s.scroll.on_event(ev)
        }
        Event::MouseMove { x, y } => {
            let dragged = s.scroll.on_event(ev);
            s.follow &= !dragged;
            let over = dragged || inside(parts::row(list), x, y);
            s.point(over.then_some((x, y))) | dragged
        }
        Event::MouseLeave => s.scroll.on_event(ev) | s.point(None),
        Event::MouseUp { .. } => s.scroll.on_event(ev),
        _ => false,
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
            (Reply::Moment(Some((row, apps))), _) => {
                m.list.set_moment(&m.view, t, Some((&row, apps)))
            }
            // Seconds are kept for a short time only, and a coarser row may cover the gap.
            (Reply::Moment(None), Some(next)) => {
                ask_moment(m, next, t);
                return m.list.changed;
            }
            (reply, _) => {
                m.list.set_moment(&m.view, t, None);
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
            (Reply::Rows(rows), _) => {
                fill_minis(m, &rows, level);
                // These rows are what a list about one device is made from.
                m.list.changed |= m.list.own.is_some();
                m.list.resort |= m.list.own.is_some();
            }
            (reply, _) => {
                fill_minis(m, &[], level);
                m.list.note_failure(&reply);
            }
        }
        return true;
    }
    let new = m.list.table.take_facts();
    m.list.table.status_due |= new;
    // Rows can be ordered by it.
    m.list.changed |= new && m.list.table.sorts_facts();
    new
}

/// `m.view` has changed from `old`, whoever changed it.
pub fn view_changed(m: &mut Monitor, old: &View) {
    let view = m.view;
    let other = own::device(&view) != own::device(old);
    if view.measure != old.measure || other {
        m.list.minis = Minis::default();
        m.list.changed = true;
        m.list.resort = true;
        m.list.follow = false;
    }
    if other || table::is_on(&view) != table::is_on(old) {
        (m.list.old, m.list.scroll.y) = (true, 0.0);
    }
    if other || (view.measure, view.range) != (old.measure, old.range) {
        reload_minis(m);
    }
    if other || view.pinned != old.pinned {
        m.list.moment = None;
        m.list.resort = true;
        match view.pinned {
            Some(t) => load_moment(m, t),
            None => m.list.old = true,
        }
    }
}

impl State {
    fn typed(&mut self, shared: &Shared, ev: &Event) -> bool {
        let before = self.search.text.clone();
        let used = self.search.on_event(ev);
        let changed = self.searched(&before);
        if changed {
            self.table_find(shared);
        }
        changed || used
    }
}

// --- Looking for windows ---

/// Has a thread look which apps have a window. It ends when this is dropped.
#[derive(Default)]
pub struct Looker(Option<SyncSender<()>>);

impl Looker {
    pub fn started(&self) -> bool {
        self.0.is_some()
    }

    /// `WM_QUERY_DONE` is posted when `Shared::windowed` has changed.
    pub fn look(&mut self, shared: &Arc<Shared>) {
        if self.0.is_none() {
            let (tx, rx) = sync_channel(1);
            let shared = shared.clone();
            let run = move || {
                let mut last = None;
                while rx.recv().is_ok() {
                    let windows = apps::windows_now();
                    let ids: HashSet<u32> = {
                        let live = lock(&shared.live);
                        let with = live.procs.iter();
                        let with = with.filter(|p| windows.contains_key(&p.0.pid));
                        with.map(|p| *p.1).collect()
                    };
                    // Titles are only in the table, which takes them with the next second.
                    *lock(&shared.windows) = windows;
                    if last.as_ref() != Some(&ids) {
                        *lock(&shared.windowed) = Some(ids.clone());
                        last = Some(ids);
                        shared.post(WM_QUERY_DONE);
                    }
                }
            };
            let thread = thread::Builder::new().name("app windows".into());
            self.0 = thread.spawn(run).ok().map(|_| tx);
        }
        if let Some(look) = &self.0 {
            let _ = look.try_send(()); // full when it is still at it
        }
    }
}

impl State {
    /// Takes what a thread has found. True when it is something new.
    fn take_results(&mut self, shared: &Shared) -> bool {
        let Some(ids) = lock(&shared.windowed).clone() else {
            return false;
        };
        let first = !std::mem::replace(&mut self.looked, true);
        if !first && ids == self.windowed {
            return false;
        }
        self.resort |= first;
        self.had_window.extend(&ids);
        self.windowed = ids;
        self.changed = !self.paused;
        self.old |= self.paused;
        true
    }
}

// --- The programs of Windows ---

/// Whether the lists leave out the programs of Windows. They do until the user wants something
/// else: nobody ends one by mistake then.
pub fn hides_windows(shared: &Shared) -> bool {
    lock(&shared.settings)
        .get(HIDE_KEY)
        .is_none_or(|v| v != "0")
}

pub fn hide_windows(shared: &Shared, on: bool) {
    store(shared, HIDE_KEY, if on { "1" } else { "0" });
}

pub(super) fn store(shared: &Shared, key: &str, value: &str) {
    // It holds for this run also when it cannot be stored.
    lock(&shared.settings).insert(key.into(), value.into());
    if let Some(writer) = shared.writer.get() {
        let _ = writer.send(WriterMsg::Setting(key.into(), value.into()));
    }
}

/// The check box for it, 28 high, with its right end at `right`. Its text takes two lines where `room`
/// is too small. Returns its left end.
pub fn draw_hide(
    g: &mut Gfx,
    ui: &mut Ui,
    id: u32,
    (right, y, room): (f32, f32, f32),
    on: bool,
    t: &Theme,
) -> f32 {
    let text = lang::get(HIDE_TEXT);
    let mut w = g.text_width(text, TEXT).ceil() + 29.0;
    if w > room {
        w = parts::half_width(g, text, font(12, 400)) + 29.0;
    }
    let at = rect(right - w, y, w, 28.0);
    kit::check(g, ui, id, at, text, on, t);
    at.x
}

/// What stands for `n` of them.
pub fn windows_text(n: usize) -> String {
    tn!(n, "Windows, {n} program", "Windows, {n} programs")
}

// --- Drawing ---

fn measure_name(measure: Measure) -> &'static str {
    match measure {
        Measure::Cpu | Measure::Temp => "CPU", // see `app_value`
        Measure::Mem => t!("Memory"),
        Measure::Disk => t!("Disk"),
        Measure::Gpu => "GPU",
        Measure::Net => t!("Net"),
        Measure::Procs => t!("Processes"),
        Measure::Power => t!("Power"),
    }
}

fn sort_name(by: SortBy, measure: Measure) -> &'static str {
    match by {
        SortBy::Measure => measure_name(measure),
        SortBy::Publisher => t!("Publisher"),
        SortBy::AppType => t!("App type"),
        SortBy::Priority => t!("CPU priority"),
    }
}

fn group_name(kind: AppKind) -> &'static str {
    match kind {
        AppKind::App => t!("Apps"),
        AppKind::Background => t!("Background processes"),
        AppKind::Windows => "Windows", // lang: no
    }
}

/// Between the right edge of the list and the values, where the search line has its own.
const PAD: f32 = 8.0;
/// Below this width the list saves room.
const NARROW: f32 = 700.0;

/// The rows, in `r`. The search and sort line above them is `Monitor::layout.search`.
pub fn draw(m: &mut Monitor, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
    m.list.drawn = true;
    if !m.list.looker.started() {
        // The first frame does not wait for a tick.
        m.list.old = true;
        m.list.looker.look(&m.shared);
    }
    let asks = dialog::CHECK..dialog::BUTTON + 0x10;
    let asking = ui.menu.is_some() || ui.focus.is_some_and(|id| asks.contains(&id));
    if std::mem::replace(&mut m.list.asking, asking) && !asking {
        // Over the list, the next click may follow at once.
        match m.list.pointer {
            Some(_) => m.list.used = Some(Instant::now()),
            None => _ = m.list.let_go(),
        }
    }
    update(m);
    let r = table::arrange(m, g, r);
    let search = m.layout.search;
    let (view, waiting) = (m.view, m.list.moment.is_some());
    own::draw_head(m, g, ui, r, t);
    let s = &mut m.list;
    if let Some(id) = s.grab.take() {
        ui.focus = Some(id);
        ui.keyboard |= id != SEARCH_ID;
    }
    s.draw_search(g, ui, search, view.measure, t);
    // A row that something has led to can still be on its way from the history.
    if !waiting && take(&mut s.reveal) {
        if let Some(at) = s.spot() {
            // With the heading, if it is the first row.
            let first = s.stops().next().is_some_and(|f| f.0 == at);
            let top = if first { 0.0 } else { s.top(at) };
            s.scroll.set(r, s.height());
            // With its buttons and processes, if it is open.
            let mut end = at + 1;
            while !s.table.on
                && (s.lines.get(end)).is_some_and(|l| {
                    matches!(
                        l,
                        Line::Actions(_) | Line::Dump | Line::Proc(..) | Line::MoreProcs(_)
                    )
                })
            {
                end += 1;
            }
            s.scroll.reveal(top, s.top(end));
        }
    }
    s.scroll.set(r, s.height());
    table::draw_head(m, g, ui, r, t);
    let s = &mut m.list;
    if s.lines.is_empty() {
        let query = s.search.text.trim();
        let found_none = tf!("No app matches \u{201C}{query}\u{201D}", query = query);
        let (what, button) = if !s.rows.is_empty() {
            ((found_none.as_str(), ""), Some((RESET, t!("Clear search"))))
        } else if waiting || s.own.is_some() && s.asked.is_some() {
            ((t!("Reading history"), ""), None)
        } else if let Some(own) = s
            .own
            .as_ref()
            .filter(|_| view.pinned.is_none() || s.failed.is_none())
        {
            (own::nothing(own, &view), None)
        } else if view.pinned.is_some() && s.failed.is_some() {
            let more = t!("Its file cannot be used now. This tries again by itself.");
            ((t!("The history cannot be read"), more), None)
        } else if view.pinned.is_some() {
            let more = t!("The PC may have been off, or recording was paused.");
            ((t!("No apps were recorded at this time"), more), None)
        } else {
            ((t!("Waiting for values from Windows"), ""), None)
        };
        parts::say(g, ui, NOTE, r, what, button, t);
        return;
    }
    let shared = m.shared.clone();
    if m.list.table.on {
        table::draw_rows(m, g, ui, r, t);
        m.list.scroll.draw(g, ui, BAR, t);
        return;
    }
    let s = &mut m.list;
    s.draw_rows(g, ui, r, (view.measure, &shared), t);
    s.scroll.draw(g, ui, BAR, t);
}

/// Where the things at the right of a row go.
struct Columns {
    /// The bar with the share of the whole: its left end and its width.
    bar: (f32, f32),
    /// Right end of the value.
    right: f32,
}

/// The columns of a list in `r`.
fn columns(g: &mut Gfx, r: Rect, measure: Measure) -> Columns {
    // The widest value that is common: the bars stay in one column when values change.
    let room = match measure {
        Measure::Cpu | Measure::Gpu | Measure::Temp => "88.8%",
        Measure::Mem => "888 MB",                   // lang: no
        Measure::Disk | Measure::Net => "888 MB/s", // lang: no
        Measure::Procs => "888",
        Measure::Power => "~88.8 W",
    };
    let w = if r.w < NARROW { 64.0 } else { 130.0 };
    let right = r.x + r.w - PAD;
    let room = g.text_width(room, font(13, 700)).ceil() + 1.0;
    Columns {
        bar: (right - room - 16.0 - w, w),
        right,
    }
}

impl State {
    fn draw_search(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, measure: Measure, t: &Theme) {
        let name = match self.table.on {
            true => t!("Columns").into(),
            false => tf!("Sort by: {name}", name = sort_name(self.by, measure)),
        };
        let paused_w = g.text_width(t!("Paused"), COUNT).ceil() + 35.0;
        // What the field needs at least, and the pill beside it.
        let search = g.text_width(t!("Search"), parts::TEXT).ceil() + 49.0;
        let least = search
            + if self.paused {
                paused_w + parts::GAP
            } else {
                0.0
            };
        let hide_w = parts::half_width(g, lang::get(HIDE_TEXT), font(12, 400)) + 29.0;
        // The words before the order go when there is no room, and the check box takes two lines.
        let mut text = name.as_str();
        if !self.table.on && r.w - kit::choice_width(g, text) - 24.0 - hide_w < least {
            text = sort_name(self.by, measure);
        }
        let w = kit::choice_width(g, text);
        let sort = rect(r.x + r.w - w, r.y + 2.0, w, 28.0);
        let place = (sort.x - 12.0, sort.y, sort.x - 24.0 - r.x - least);
        let mut end = draw_hide(g, ui, HIDE, place, self.hide, t) - 12.0;
        let paused = self.paused.then(|| {
            let w = paused_w;
            let pill = rect(end - w, r.y + 4.0, w, 24.0);
            g.rrect(pill, 12.0, Some(t.accent), None);
            let icon = rect(pill.x + 9.0, pill.y + 6.0, 12.0, 12.0);
            g.icon("pause", icon, t.on_accent);
            let at = rect(icon.x + 16.0, pill.y, w - 25.0, pill.h);
            g.text(t!("Paused"), at, COUNT, t.on_accent, Align::Left);
            end = pill.x - parts::GAP;
            pill
        });
        let field = rect(r.x, r.y, (end - r.x).max(0.0), r.h);
        let mut hint = t!("Search");
        let long = t!("Search name, publisher or PID");
        if self.table.on && g.text_width(long, parts::TEXT) <= field.w - 48.0 {
            hint = long;
        }
        let words = ("magnifier", hint, t!("Search apps"));
        parts::field(g, ui, SEARCH_ID, field, &self.search, words, CLEAR, t);
        if let Some(at) = paused {
            ui.add(Widget::new(
                PAUSED,
                Role::Text,
                at,
                t!("The list is paused"),
            ));
        }
        if self.table.on {
            return self.table.draw_choice(g, ui, sort, t);
        }
        kit::choice(g, ui, SORT, sort, text, name.as_str(), t);
        if take(&mut self.menu) {
            let item = |(i, by): (usize, &SortBy)| {
                let action = SORT_BY + i as u32;
                MenuItem::new(sort_name(*by, measure), action).checked(*by == self.by)
            };
            let mut items: Vec<MenuItem> = SORTS.iter().enumerate().map(item).collect();
            items.push(MenuItem::separator());
            items.push(MenuItem::note(t!("Hold Ctrl to pause the list")));
            ui.open_menu(Menu {
                owner: SORT,
                anchor: sort,
                items,
            });
        }
    }

    /// The open row and what is below it belong together: one ground for all of it.
    fn draw_open_ground(&self, g: &mut Gfx, r: Rect, t: &Theme) {
        let Some(at) = self.open.and_then(|app| self.line_of(Some(app))) else {
            return;
        };
        let end = (at + 1..self.lines.len()).find(|i| {
            let line = self.lines[*i];
            line.height() == ROW_H
                && !matches!(line, Line::Actions(_) | Line::Dump | Line::MoreProcs(_))
        });
        let end = end.unwrap_or(self.lines.len());
        let y = parts::snap(g, r.y + self.top(at) - self.scroll.y);
        let ground = rect(
            r.x - parts::BLEED,
            y + 1.0,
            r.w + parts::BLEED + 5.0,
            self.top(end) - self.top(at) + 6.0,
        );
        g.rrect(ground, 8.0, Some(faded(t.text, 0.04)), edge(t));
    }

    /// Draws the lines in view.
    fn draw_rows(
        &mut self,
        g: &mut Gfx,
        ui: &mut Ui,
        r: Rect,
        (measure, shared): (Measure, &Shared),
        t: &Theme,
    ) {
        let columns = columns(g, r, measure);
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(0, |d| d.as_secs() as i64);
        // Below the name of the row.
        let indent = r.x + INDENT;
        g.push_clip(rect(r.x - parts::BLEED, r.y, r.w + 2.0 * parts::BLEED, r.h));
        self.draw_open_ground(g, r, t);
        for at in visible_rows(self.scroll.y, r.h, &self.tops) {
            let line = self.lines[at];
            let h = line.height();
            let y = parts::snap(g, r.y + self.top(at) - self.scroll.y);
            let all = rect(r.x, y, r.w, h);
            let top = y.max(r.y);
            let seen = parts::row(rect(r.x, top, r.w, (y + h).min(r.y + r.h) - top));
            if seen.h <= 0.0 {
                continue;
            }
            // A button, where it is in view.
            let cut = |a: Rect| {
                let top = a.y.max(r.y);
                rect(a.x, top, a.w, (a.y + a.h).min(r.y + r.h) - top)
            };
            match line {
                Line::Head(kind) => {
                    let name = group_name(kind);
                    let at = rect(r.x, y, r.w, ROW_H);
                    g.text(name, at, HEADING, t.text_secondary, Align::Left);
                    ui.add(Widget::new(HEAD + kind as u32, Role::Text, seen, name));
                }
                Line::Row(i) => {
                    let row = &self.rows[i];
                    let id = LIST_ROWS.start + row.app;
                    let chosen = ui.focus == Some(id) && self.open != Some(row.app);
                    parts::ground(g, ui, id, all, chosen, t);
                    let uses = activity_icons(&row.activity, now);
                    // Only where it is not said by the line above it.
                    let marked = self.hide
                        && row.kind == AppKind::Windows
                        && (!self.show_windows || !self.search.text.trim().is_empty());
                    let line = (row, &uses[..], marked);
                    let sums = self.own.as_ref().is_some_and(|o| o.sums);
                    let unit = (measure, sums);
                    draw_row(g, ui, all, &columns, line, (unit, self.whole), t);
                    ui.add(Widget {
                        action: id,
                        value: spoken(row, &uses, unit),
                        selected: self.selected == Some(row.app),
                        ..Widget::new(id, Role::ListItem, seen, row.name.clone())
                    });
                    set_expanded(ui, self.open == Some(row.app));
                }
                Line::Actions(i) => {
                    let row = &self.rows[i];
                    let pause = if row.state.paused {
                        (t!("Resume"), Verb::Resume)
                    } else {
                        (t!("Suspend"), Verb::Suspend)
                    };
                    let set = Verb::Priority(Some(Prio::Normal));
                    // One that is set can be taken away.
                    let fixed = |why: Option<String>| why.filter(|_| row.state.prio.is_none());
                    let buttons = [
                        (END, t!("End", "verb"), why_not(shared, row.app, Verb::Kill)),
                        (SUSPEND, pause.0, why_not(shared, row.app, pause.1)),
                        (
                            PRIORITY,
                            t!("Priority"),
                            fixed(why_not(shared, row.app, set)),
                        ),
                        (DETAILS, t!("Details"), None),
                    ];
                    let mut x = indent;
                    let mut reason = None;
                    for (id, text, why) in buttons {
                        let w = kit::button_width(g, text);
                        let at = rect(x, y + 4.0, w, 28.0);
                        kit::button(g, ui, id, at, text, Look::Plain, why.is_none(), t);
                        if let Some(widget) = ui.widgets.last_mut() {
                            widget.name = format!("{text}: {}", row.name);
                            widget.value = why.clone().unwrap_or_default();
                            widget.rect = cut(at);
                            if id == PRIORITY {
                                widget.expanded = Some(false);
                                self.anchor = at;
                            }
                        }
                        reason = reason.or(why);
                        x += w + 8.0;
                    }
                    // Why a button is gray, or else how the app did in the time shown.
                    let room = rect(x + 8.0, y, (columns.right - x - 8.0).max(0.0), ROW_H);
                    if let Some(why) = reason {
                        parts::lines(g, &why, room, SMALL, t.text_secondary);
                    } else if x <= columns.bar.0 {
                        let blind = self.snap.unknown.gpu_apps.contains(&row.app);
                        if measure != Measure::Gpu || !blind {
                            let area = rect(columns.bar.0, y + 6.0, columns.bar.1, 23.0);
                            draw_mini(g, area, &self.minis.points(row.app), measure, t);
                        }
                    }
                }
                Line::Dump => {
                    if let Some(status) = &self.procs.dump {
                        let at = rect(indent, y, (columns.right - indent).max(0.0), h);
                        let from = ui.widgets.len();
                        procs::draw_dump(g, ui, (DUMP, DUMP_STOP), at, status, t);
                        for widget in &mut ui.widgets[from..] {
                            widget.rect = cut(widget.rect);
                        }
                    }
                }
                Line::Proc(i, depth) => {
                    let Some(p) = self.procs.lines.get(i) else {
                        continue;
                    };
                    let id = LIST_PROCS.start + p.key.pid;
                    let at = rect(indent, y, (columns.right - indent).max(0.0), h);
                    procs::draw(g, ui, id, (at, cut(at)), (p, depth), (measure, false), t);
                }
                Line::MoreProcs(n) => {
                    let text = if self.all_procs {
                        t!("Show fewer").to_string()
                    } else {
                        tf!("Show all {n} processes", n = n)
                    };
                    let w = parts::plain_width(g, &text);
                    // Its text begins where those above it do.
                    let at = rect(indent - 8.0, y + 2.0, w, 28.0);
                    parts::plain(g, ui, ALL_PROCS, at, &text, None, text.clone(), t);
                    if let Some(widget) = ui.widgets.last_mut() {
                        widget.rect = cut(at);
                    }
                }
                Line::Quiet(n) => {
                    let text = match self.show_quiet {
                        true => tn!(n, "Hide {n} quiet app", "Hide {n} quiet apps"),
                        false => tn!(n, "Show {n} quiet app", "Show {n} quiet apps"),
                    };
                    let look = (TEXT, t.text_secondary);
                    let end = r.x + r.w;
                    draw_fold(g, ui, (QUIET, self.show_quiet), all, (&text, end), look, t);
                    ui.add(Widget {
                        action: QUIET,
                        ..Widget::new(QUIET, Role::Button, seen, text)
                    });
                    set_expanded(ui, self.show_quiet);
                }
                Line::Windows => {
                    let (n, sum) = self.left_out();
                    let sums = self.own.as_ref().is_some_and(|o| o.sums);
                    let unit = (measure, sums);
                    let look = match self.windows_first {
                        true => (NAME, t.text),
                        false => (TEXT, t.text_secondary),
                    };
                    let text = windows_text(n);
                    let words = (text.as_str(), columns.bar.0 - 8.0);
                    draw_fold(g, ui, (WINDOWS, self.show_windows), all, words, look, t);
                    draw_value(g, all, &columns, sum, (unit, self.whole), look.1, t);
                    let value = sum.map_or(t!("unknown").into(), |v| unit_text(unit, v));
                    ui.add(Widget {
                        action: WINDOWS,
                        value: format!("{} {value}", measure_name(measure)),
                        ..Widget::new(WINDOWS, Role::Button, seen, text)
                    });
                    set_expanded(ui, self.show_windows);
                }
            }
        }
        g.pop_clip();
    }
}

/// A line that stands for other rows: an arrow that says whether they are shown, and its text, which
/// has room up to `end`.
fn draw_fold(
    g: &mut Gfx,
    ui: &Ui,
    (id, open): (u32, bool),
    r: Rect,
    (text, end): (&str, f32),
    (font, ink): (Font, Color),
    t: &Theme,
) {
    parts::ground(g, ui, id, r, ui.focus == Some(id), t);
    let icon = if open {
        "alt_arrow_down"
    } else {
        "alt_arrow_right"
    };
    g.icon(
        icon,
        rect(r.x + 3.0, r.y + r.h / 2.0 - 7.0, 14.0, 14.0),
        ink,
    );
    let x = r.x + INDENT;
    let at = rect(x, r.y, (end - x).max(0.0), r.h);
    parts::lines(g, text, at, font, ink);
}

/// Whether the last widget is open in place. `Ui::add` takes `expanded` for that of a menu.
fn set_expanded(ui: &mut Ui, open: bool) {
    if let Some(w) = ui.widgets.last_mut() {
        w.expanded = Some(open);
    }
}

/// A word within what a screen reader says: in small letters in English, where no noun needs a
/// capital.
pub fn lower(word: &str) -> String {
    match lang::now() {
        lang::Lang::English => word.to_lowercase(),
        _ => word.into(),
    }
}

/// What is in force for an app, in words for `draw_marks` and for a screen reader.
pub fn state_marks(state: &control::State) -> Vec<&'static str> {
    let prio = state.prio.map(|p| match p {
        Prio::Low => t!("Low priority"),
        Prio::BelowNormal => t!("Below normal priority"),
        Prio::Normal => t!("Normal priority"),
        Prio::AboveNormal => t!("Above normal priority"),
        Prio::High => t!("High priority"),
    });
    [
        state.paused.then_some(match state.partly {
            true => t!("Partly suspended"),
            false => t!("Suspended"),
        }),
        // `Some(false)` is only wanted: another program took it out of Windows.
        (state.disabled == Some(true)).then_some(t!("Disabled")),
        (state.blocked == Some(true)).then_some(t!("No network")),
        [state.disabled, state.blocked]
            .contains(&Some(false))
            .then_some(t!("Rule removed")),
        prio,
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// One thing an app uses or has used a short time ago.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Use {
    pub icon: &'static str,
    /// For a screen reader.
    pub text: &'static str,
    /// It is in use now.
    pub now: bool,
}

/// What an app uses now or has used in the last hour, of the things that are worth a mark in
/// every list: nearly every app uses the network, so that is only in the details and in the filter
/// of the Apps page. `last` is its entry in `Shared::activity`, `now` in Unix seconds.
pub fn activity_icons(last: &[i64; 4], now: i64) -> Vec<Use> {
    let all = [
        (
            Activity::Mic,
            "microphone",
            [t!("uses the microphone"), t!("used the microphone")],
        ),
        (
            Activity::Camera,
            "camera",
            [t!("uses the camera"), t!("used the camera")],
        ),
        (
            Activity::Location,
            "map_point",
            [t!("uses your location"), t!("used your location")],
        ),
    ];
    let one = |(kind, icon, text): (Activity, &'static str, [&'static str; 2])| {
        let last = last[kind as usize];
        let current = last == i64::MAX;
        (current || last > 0 && now.saturating_sub(last) <= RECENT).then_some(Use {
            icon,
            text: text[usize::from(!current)],
            now: current,
        })
    };
    all.into_iter().filter_map(one).collect()
}

/// Draws `words` one after the other from `x` on, with their middle at `mid`. Those that would
/// go past `end` become a number. Returns where it ends, which is `x` when there are none.
pub fn draw_marks(g: &mut Gfx, (x, mid): (f32, f32), end: f32, words: &[&str], t: &Theme) -> f32 {
    let mut at = x;
    for (i, word) in words.iter().enumerate() {
        let left = words.len() - i;
        let more = format!("+{left}");
        // Room for the number, unless this is the last one.
        let rest = if left > 1 { 34.0 } else { 0.0 };
        let fits = at + parts::mark_width(g, word) + rest <= end;
        let text = if fits { word } else { more.as_str() };
        if fits || at + parts::mark_width(g, text) <= end {
            at = parts::mark(g, (at, mid), text, t) + MARK_GAP;
        }
        if !fits {
            break;
        }
    }
    if at > x {
        at - MARK_GAP
    } else {
        x
    }
}

const MARK_GAP: f32 = 6.0;

/// Width that `draw_activity` needs.
pub fn activity_width(uses: &[Use]) -> f32 {
    uses.len() as f32 * 28.0
}

/// Draws the icons with their right end at `right` and their middle at `mid`. What is in use now
/// has the accent and a circle around it.
pub fn draw_activity(g: &mut Gfx, (right, mid): (f32, f32), uses: &[Use], t: &Theme) {
    let snap = |v: f32| (v * g.scale()).round() / g.scale();
    let (mut x, y) = (snap(right - activity_width(uses)), snap(mid - 8.0));
    for one in uses {
        let ink = if one.now { t.accent } else { t.text_secondary };
        if one.now {
            let ring = rect(x + 1.0, y - 5.0, 26.0, 26.0);
            g.rrect(ring, 13.0, Some(faded(t.accent, 0.14)), edge(t));
        }
        g.icon(one.icon, rect(x + 6.0, y, 16.0, 16.0), ink);
        x += 28.0;
    }
}

/// Width that `draw_marks` needs for all of `words`.
pub fn marks_width(g: &mut Gfx, words: &[&str]) -> f32 {
    let all: f32 = words
        .iter()
        .map(|w| parts::mark_width(g, w) + MARK_GAP)
        .sum();
    (all - MARK_GAP).max(0.0)
}

/// The marks and icons of a row for a screen reader, each after a comma.
pub fn spoken_marks(state: &control::State, uses: &[Use]) -> String {
    let mut out = String::new();
    for mark in state_marks(state) {
        out = format!("{out}, {}", lower(mark));
    }
    for one in uses {
        out = match one.now {
            true => tf!("{out}, {what} now", out = out, what = one.text),
            false => tf!("{out}, {what} in the last hour", out = out, what = one.text),
        };
    }
    out
}

/// The value of a row. With `sums` it is not per second.
fn unit_text((measure, sums): (Measure, bool), v: u64) -> String {
    if sums {
        fmt::bytes(v)
    } else {
        app_text(measure, v)
    }
}

/// What a screen reader says after the name.
fn spoken(row: &RowVm, uses: &[Use], unit: (Measure, bool)) -> String {
    let measure = unit.0;
    let value = row
        .value
        .map_or(t!("unknown").into(), |v| unit_text(unit, v));
    let mut out = format!("{} {value}", measure_name(measure));
    if !row.publisher.is_empty() {
        out = format!("{out}, {}", row.publisher);
    }
    if row.kind == AppKind::Windows {
        out += t!(", part of Windows");
    }
    if measure != Measure::Procs && row.procs > 0 {
        out = tn!(
            n = row.procs,
            "{out}, {n} process",
            "{out}, {n} processes",
            out = out
        );
    }
    if !row.running {
        out += t!(", not running now");
    }
    out + &spoken_marks(&row.state, uses)
}

/// The graph of an app in the time shown, small.
fn draw_mini(g: &mut Gfx, area: Rect, points: &[Pt], measure: Measure, t: &Theme) {
    if points.is_empty() {
        return;
    }
    // Pale, so that the names and values stand out.
    let mut pale = t.clone();
    if !high_contrast_theme(t) {
        pale.accent = mix(t.bg_bottom, t.accent, 0.6);
    }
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
    graph::draw(
        g,
        area,
        points,
        &Scale {
            kb: None,
            top,
            mid: None,
        },
        kind,
        1,
        &pale,
    );
}

/// The value at the right end of a line, and its share of the whole as a bar.
fn draw_value(
    g: &mut Gfx,
    r: Rect,
    columns: &Columns,
    value: Option<u64>,
    (unit, whole): ((Measure, bool), Option<u64>),
    ink: Color,
    t: &Theme,
) {
    let level = value.map_or(0, |v| match unit {
        (_, true) => 0,
        (measure, _) => heat(measure, v),
    });
    let text = value.map_or("\u{2013}".into(), |v| unit_text(unit, v));
    let value_font = font(13, [400, 500, 700][level]);
    let (bar_x, bar_w) = columns.bar;
    let at = rect(bar_x + bar_w, r.y, columns.right - bar_x - bar_w, r.h);
    g.text(&text, at, value_font, ink, Align::Right);

    // Share of the whole. Nothing where one of the two is not known.
    if let (Some(v), Some(whole)) = (value, whole) {
        let track = rect(bar_x, parts::snap(g, r.y + r.h / 2.0 - 2.0), bar_w, 4.0);
        g.rrect(track, 2.0, Some(faded(t.text, 0.08)), edge(t));
        let part = (v as f32 / whole as f32).clamp(0.0, 1.0) * bar_w;
        if v > 0 {
            // What is there is seen.
            let fill = rect(bar_x, track.y, part.max(2.0), 4.0);
            g.rrect(fill, 2.0, Some(t.accent), None);
        }
    }
}

/// Icon, name, what is out of the ordinary, the share of the whole as a bar, and the value. The
/// rest is in the open row and in the details. `marked` says that it is a program of Windows.
/// Returns whether there was room for the activity icons and for "Unsigned" or "Windows".
fn draw_row(
    g: &mut Gfx,
    ui: &mut Ui,
    r: Rect,
    columns: &Columns,
    (row, uses, marked): (&RowVm, &[Use], bool),
    unit: ((Measure, bool), Option<u64>),
    t: &Theme,
) -> (bool, bool) {
    let mid = r.y + r.h / 2.0;
    draw_value(g, r, columns, row.value, unit, t.text, t);

    // From the left: the name, then what is in force and "Unsigned". The icons are at the right.
    // In a narrow list they go first when there is no room, then "Unsigned".
    let x = r.x + INDENT;
    let mut end = columns.bar.0 - 16.0;
    let icons = activity_width(uses);
    let wide = r.w >= NARROW;
    if wide && !uses.is_empty() {
        draw_activity(g, (end, mid), uses, t);
        end -= icons + 8.0;
    }
    let words = state_marks(&row.state);
    // With the gap before them.
    let marks = match words.len() {
        0 => 0.0,
        _ => (marks_width(g, &words) + 10.0).min((end - x) * 0.5),
    };
    let word = match (row.unsigned, marked) {
        (true, _) => Some(t!("Unsigned")),
        (_, true) => Some(group_name(AppKind::Windows)),
        _ => None,
    };
    let tag = word.map_or(0.0, |word| parts::mark_width(g, word) + 10.0);
    let room = (end - x - marks - tag).max(0.0);
    let line = rect(r.x, r.y, INDENT + room, r.h);
    let app = (row.app, row.path.as_str(), row.name.as_str());
    let mut x = parts::app(g, ui, line, app, (NAME, t.text), t);
    if !words.is_empty() {
        x = draw_marks(g, (x + 10.0, mid), end, &words, t);
    }
    let word = word.filter(|_| x + tag <= end);
    if let Some(word) = word {
        x = parts::mark(g, (x + 10.0, mid), word, t);
    }
    let icons_shown = wide || x + 8.0 + icons <= end;
    if !wide && icons_shown {
        draw_activity(g, (end, mid), uses, t);
    }
    (icons_shown, word.is_some())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::mpsc::{channel, Receiver};

    use windows::Win32::UI::Input::KeyboardAndMouse::VK_RIGHT;

    use super::*;
    use crate::facts;
    use crate::ui::actions::Flow;
    use crate::ui::axis::Axis;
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
            unsigned: false,
            state: control::State::default(),
            activity: [0; 4],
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
    pub(crate) fn second(shared: &Shared, t: i64, full: bool, apps: &[Entry]) {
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
            WriterMsg::Query(Query::Bounds | Query::BoundsOf { .. } | Query::Graph { .. }, _) => {
                None
            }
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
    fn marks_and_icons_say_what_is_true_now() {
        let mut state = control::State::default();
        assert_eq!(state_marks(&state), [""; 0]);
        // Wanted, but Windows does not have it.
        (state.disabled, state.blocked) = (Some(false), Some(false));
        assert_eq!(state_marks(&state), ["Rule removed"]);
        (state.disabled, state.blocked) = (Some(true), Some(true));
        (state.paused, state.prio) = (true, Some(Prio::High));
        let all = ["Suspended", "Disabled", "No network", "High priority"];
        assert_eq!(state_marks(&state), all);

        assert_eq!(activity_icons(&[0; 4], T0), []);
        // The network is not worth a mark. Microphone now, location an hour ago, camera before.
        let last = [i64::MAX, i64::MAX, T0 - RECENT - 1, T0 - RECENT];
        let uses: Vec<_> = activity_icons(&last, T0)
            .iter()
            .map(|u| (u.icon, u.now))
            .collect();
        assert_eq!(uses, [("microphone", true), ("map_point", false)]);

        let mut row = vm("Notes", "Unsigned", AppKind::App, Some(0));
        row.state = state;
        let said = spoken(&row, &activity_icons(&last, T0), (Measure::Cpu, false));
        assert!(
            said.contains(", Unsigned, 1 process, suspended, disabled, no network, high priority")
        );
        let uses = "uses the microphone now, used your location in the last hour";
        assert!(said.ends_with(uses), "{said}");
    }

    #[test]
    fn rows_have_the_signer_and_what_is_in_force() {
        let shared = shared(3);
        second(&shared, T0, true, &cpu(&[30, 20, 10]));
        for (id, sign) in [(1, Sign::Valid), (2, Sign::Bad)] {
            let facts = facts::Facts {
                name: "App".into(),
                company: "Claimed".into(),
                signer: "Signer".into(),
                sign,
                ..facts::Facts::default()
            };
            lock(&shared.apps).set_facts(id, &facts);
        }
        let mut m = screen(&shared);
        let by = |m: &Monitor| -> Vec<_> {
            let rows = m.list.rows.iter();
            rows.map(|r| (r.publisher.clone(), r.unsigned)).collect()
        };
        let want = [
            ("Signer", false),
            ("Unsigned", true),
            ("Some Company", false),
        ];
        assert_eq!(by(&m), want.map(|w| (w.0.to_string(), w.1)));

        // A change shows with the answer, before the next second, and also while Ctrl is held or
        // the rows keep their place.
        let prio = |app, prio| {
            let state = control::State {
                prio,
                ..control::State::default()
            };
            lock(&shared.rules).apps.insert(app, state);
            shared.rules_gen.fetch_add(1, Acquire);
        };
        let shown = |m: &Monitor| -> Vec<_> { m.list.rows.iter().map(|r| r.state.prio).collect() };
        key(&mut m, VK_CONTROL);
        prio(3, Some(Prio::Low));
        assert!(m.on_event(&Event::QueryDone));
        update(&mut m);
        assert_eq!(shown(&m), [None, None, Some(Prio::Low)]);
        assert!(!m.on_event(&Event::QueryDone));
        m.on_event(&Event::KeyUp { vk: VK_CONTROL.0 });

        prio(2, Some(Prio::High));
        m.on_event(&Event::Action(SORT_BY + 3));
        update(&mut m);
        assert_eq!(order(&m), [2, 3, 1]);
        lock(&shared.rules).apps.clear();
        shared.rules_gen.fetch_add(1, Acquire);
        update(&mut m);
        assert_eq!(shown(&m), [None; 3]);
    }

    /// Draws as the window does, without one.
    fn drawn(m: &mut Monitor, g: &mut Gfx, ui: &mut Ui) {
        let t = resolve(Mode::Light, Accent::Teal);
        g.begin(t.bg_bottom);
        ui.begin();
        m.draw(g, ui, rect(0.0, 44.0, 853.0, 843.0), &t);
        assert!(!g.end());
    }

    #[test]
    fn the_menu_is_for_the_app_that_was_drawn_there() {
        let shared = shared(9);
        let up = |n: u64| cpu(&(1..=9).map(|i| n + i * 10).collect::<Vec<_>>());
        let down = |n: u64| cpu(&(1..=9).map(|i| n - i * 10).collect::<Vec<_>>());
        second(&shared, T0, true, &up(100));
        let mut m = Monitor::new(shared.clone());
        let mut flow = Flow::new(&shared);
        let mut g = Gfx::offscreen(853, 959, 96.0).unwrap();
        let mut ui = Ui::default();
        drawn(&mut m, &mut g, &mut ui);
        for i in 0..2 {
            settle(&mut m);
            m.on_event(&Event::Tick);
            drawn(&mut m, &mut g, &mut ui);
            // What the user sees and points at.
            let line = m.layout.list.y + 2.5 * ROW_H;
            let id = ui.hit(300.0, line).unwrap();
            let app = id - LIST_ROWS.start;
            let before = order(&m);
            assert_eq!(before[2], app);

            // Then the order is turned around, before the click arrives.
            let t = T0 + 1 + 2 * i as i64;
            second(&shared, t, true, &down(900));
            m.on_event(&Event::Tick);
            settle(&mut m);
            update(&mut m);
            assert_ne!(order(&m)[2], app);
            m.on_event(&Event::Context {
                id,
                x: 300.0,
                y: line,
            });
            let cmds = take(&mut m.commands);
            let [Cmd::AppMenu {
                app: of,
                owner,
                anchor,
            }] = cmds[..]
            else {
                panic!("{cmds:?}");
            };
            assert_eq!((of, owner), (app, LIST_ROWS.start + app));
            let menu = flow.menu(of, owner, anchor).unwrap();
            let name = format!("App {app:03}");
            assert_eq!(menu.items[0], MenuItem::note(name));

            // While it is open, the rows stay where they are.
            drawn(&mut m, &mut g, &mut ui);
            let now = order(&m);
            ui.open_menu(menu);
            settle(&mut m);
            second(&shared, t + 1, true, &up(100));
            m.on_event(&Event::Tick);
            drawn(&mut m, &mut g, &mut ui);
            assert_eq!(order(&m), now);
            ui.close_menu();
            // The same for a dialog, which always has the focus.
            ui.focus = Some(dialog::BUTTON);
            settle(&mut m);
            m.on_event(&Event::Tick);
            drawn(&mut m, &mut g, &mut ui);
            assert_eq!(order(&m), now);
            ui.focus = None;
        }
        // A click opens the row in place, and closes it again. It asks for nothing.
        let app = order(&m)[0];
        m.on_event(&Event::Action(LIST_ROWS.start + app));
        assert!(m.commands.is_empty());
        assert_eq!(m.list.open, Some(app));
        m.on_event(&Event::Action(LIST_ROWS.start + app));
        assert_eq!(m.list.open, None);
    }

    #[test]
    fn the_open_row_has_its_buttons() {
        let shared = shared(9);
        second(
            &shared,
            T0,
            true,
            &cpu(&[90, 80, 70, 60, 50, 40, 30, 20, 10]),
        );
        let mut m = Monitor::new(shared);
        let mut g = Gfx::offscreen(853, 959, 96.0).unwrap();
        let mut ui = Ui::default();
        m.on_event(&Event::Action(LIST_ROWS.start + 2));
        drawn(&mut m, &mut g, &mut ui);
        let row = ui.get(LIST_ROWS.start + 2).unwrap();
        assert_eq!(row.expanded, Some(true));
        for id in [END, SUSPEND, PRIORITY, DETAILS] {
            assert!(ui.get(id).unwrap().name.ends_with("App 002"), "{id:x}");
        }
        // The arrow keys go on from the row of the button.
        m.on_event(&Event::Focus(Some(END)));
        assert!(key(&mut m, VK_DOWN));
        assert_eq!(m.list.selected, Some(3));

        m.on_event(&Event::Action(DETAILS));
        assert_eq!(take(&mut m.commands), [Cmd::Open(Panel::App(2))]);
        m.on_event(&Event::Action(SUSPEND));
        assert_eq!(take(&mut m.commands), [Cmd::Act(2, Verb::Suspend)]);
    }

    #[test]
    fn a_process_has_its_own_menu_and_keys() {
        let shared = shared(3);
        second(&shared, T0, true, &cpu(&[90, 80, 70]));
        let pc = |pid: u32, parent, app, cpu| ProcNow {
            key: ProcKey { pid, start: 1 },
            parent,
            app,
            cpu,
            mem_kb: 1,
            more: None,
        };
        // App 2 was started by app 1 and has started 8 processes, one of them of app 3.
        let mut now = vec![pc(10, 0, 1, 0), pc(20, 10, 2, 0), pc(39, 20, 3, 700)];
        now.extend((21..28).map(|pid| pc(pid, 20, 2, 0)));
        lock(&shared.live).proc_now = now;
        let mut m = Monitor::new(shared);
        let mut g = Gfx::offscreen(853, 959, 96.0).unwrap();
        let mut ui = Ui::default();
        m.on_event(&Event::Action(LIST_ROWS.start + 2));
        drawn(&mut m, &mut g, &mut ui);
        let lines = |ui: &Ui| -> Vec<u32> {
            let ids = ui.widgets.iter().map(|w| w.id);
            ids.filter(|id| LIST_PROCS.contains(id))
                .map(|id| id - LIST_PROCS.start)
                .collect()
        };
        // Not what has started it, and the busiest child first.
        assert_eq!(lines(&ui), [20, 39, 21, 22, 23]);
        m.on_event(&Event::Action(ALL_PROCS));
        drawn(&mut m, &mut g, &mut ui);
        assert_eq!(lines(&ui)[..3], [10, 20, 39]);
        assert_eq!(lines(&ui).len(), 10);

        let of = |pid| LIST_PROCS.start + pid;
        let key_of = |pid| ProcKey { pid, start: 1 };
        m.on_event(&Event::Action(of(21)));
        let owner = of(21);
        assert!(
            matches!(m.commands[..], [Cmd::ProcMenu { app: 2, key, owner: o, .. }]
            if key == key_of(21) && o == owner)
        );
        m.commands.clear();
        // One of another app leads to that app, and cannot be ended from here.
        m.on_event(&Event::Action(of(39)));
        assert_eq!(take(&mut m.commands), [Cmd::Open(Panel::App(3))]);
        m.on_event(&Event::Focus(Some(of(39))));
        assert!(key(&mut m, VK_DELETE));
        assert!(m.commands.is_empty());
        m.on_event(&Event::Focus(Some(of(21))));
        assert!(key(&mut m, VK_DELETE));
        let verb = Verb::KillOne(key_of(21));
        assert_eq!(take(&mut m.commands), [Cmd::Act(2, verb)]);

        // While the memory of one is saved, that stands above them all, with its button.
        m.list.procs.dump = Some(dump::Status {
            pid: 21,
            written: 1 << 30,
            expected: 2 << 30,
        });
        m.list.relist();
        drawn(&mut m, &mut g, &mut ui);
        let (text, stop) = (ui.get(DUMP).unwrap(), ui.get(DUMP_STOP).unwrap());
        assert_eq!(text.name, "Saving the memory of ID 21");
        assert_eq!(text.value, "1.0 GB of about 2.0 GB");
        assert!(stop.rect.h == 28.0 && stop.rect.y < ui.get(of(10)).unwrap().rect.y);

        // The arrow keys go from line to line and out of the open row.
        for (from, vk, to) in [
            (21, VK_DOWN, of(22)),
            (22, VK_UP, of(21)),
            (10, VK_UP, LIST_ROWS.start + 2),
            (27, VK_DOWN, LIST_ROWS.start + 3),
        ] {
            m.on_event(&Event::Focus(Some(of(from))));
            assert!(key(&mut m, vk));
            assert_eq!(m.focus, Some(to), "{from}");
        }

        // One ends while the pointer is in the list: the lines stay.
        lock(&m.shared.live).proc_now.retain(|p| p.key.pid != 22);
        m.on_event(&Event::Tick);
        drawn(&mut m, &mut g, &mut ui);
        let line = ui.get(of(22)).unwrap();
        assert_eq!((line.value.as_str(), line.enabled), ("ended", false));
        settle(&mut m);
        m.on_event(&Event::Tick);
        drawn(&mut m, &mut g, &mut ui);
        assert!(ui.get(of(22)).is_none() && ui.get(of(23)).is_some());
    }

    #[test]
    fn quiet_apps_are_folded_and_still_found() {
        let shared = shared(4);
        second(&shared, T0, true, &cpu(&[500, 5, 0, 200]));
        let mut m = screen(&shared);
        assert_eq!(order(&m), [1, 4]);
        assert_eq!(m.list.lines.last(), Some(&Line::Quiet(2)));
        m.on_event(&Event::Action(QUIET));
        assert_eq!(order(&m), [1, 4, 2, 3]);
        m.on_event(&Event::Action(QUIET));
        typed(&mut m, "app 003");
        assert_eq!(order(&m), [3]);
    }

    /// Makes these apps programs of Windows, by path and signature.
    fn sign(shared: &Shared, ids: &[u32]) {
        let mut reg = lock(&shared.apps);
        for id in ids {
            let facts = facts::Facts {
                name: format!("Part {id:03}"),
                sign: Sign::Valid,
                signer: "Microsoft Windows".into(),
                ..facts::Facts::default()
            };
            reg.set_facts(*id, &facts);
        }
    }

    /// Apps 1 and 2 are the user's. 3 and 4 belong to Windows, 5 only stands in its folder and
    /// 6 is the kernel.
    fn with_windows() -> Arc<Shared> {
        let shared = shared(2);
        {
            let mut reg = lock(&shared.apps);
            for (id, file) in [(3, "svchost.exe"), (4, "notepad.exe"), (5, "svch0st.exe")] {
                let path = format!(r"{}\System32\{file}", apps::windows_dir());
                assert_eq!(reg.intern(&path), id);
            }
            reg.set_info(5, "Service Host", "Microsoft Windows");
            assert_eq!(reg.intern("System"), 6);
        }
        sign(&shared, &[3, 4]);
        shared
    }

    /// The window as the user sees it: the lines, a row as its app.
    fn lines(m: &Monitor) -> Vec<String> {
        let line = |l: &Line| match l {
            Line::Row(i) => m.list.rows[*i].app.to_string(),
            other => format!("{other:?}"),
        };
        m.list.lines.iter().map(line).collect()
    }

    fn act(m: &mut Monitor, action: u32) {
        assert!(m.on_event(&Event::Action(action)));
        update(m);
    }

    #[test]
    fn programs_of_windows_are_one_line() {
        let shared = with_windows();
        second(&shared, T0, true, &cpu(&[500, 5, 300, 2, 100, 40]));
        let mut m = screen(&shared);
        assert_eq!(lines(&m), ["1", "5", "Quiet(1)", "Windows"]);
        assert_eq!(m.list.left_out(), (3, Some(342)));
        act(&mut m, WINDOWS);
        let open = ["1", "5", "Quiet(1)", "Windows", "3", "6", "4"];
        assert_eq!(lines(&m), open);
        assert_eq!(m.list.left_out(), (3, Some(342)), "the line stays as it is");
        act(&mut m, WINDOWS);

        // The sum follows the values and the measure, also while the rows keep their place.
        m.on_event(&Event::MouseMove { x: 100.0, y: 510.0 });
        tick(&mut m, T0 + 1, &cpu(&[500, 5, 100, 2, 100, 50]));
        assert_eq!(m.list.left_out().1, Some(152));
        show(&mut m, |v| v.measure = Measure::Mem);
        assert_eq!(m.list.left_out().1, Some(13_000));
        lock(&shared.live).unknown.net = true;
        m.list.old = true;
        show(&mut m, |v| v.measure = Measure::Net);
        assert_eq!(m.list.left_out(), (3, None), "unknown is not zero");
        // At an earlier time.
        show(&mut m, |v| (v.measure, v.pinned) = (Measure::Cpu, Some(T0)));
        assert_eq!(lines(&m), ["1", "5", "Quiet(1)", "Windows"]);
        assert_eq!(m.list.left_out(), (3, Some(342)));
    }

    #[test]
    fn windows_goes_first_when_it_uses_the_most() {
        let shared = with_windows();
        second(&shared, T0, true, &cpu(&[900, 5, 500, 2, 100, 600]));
        let mut m = screen(&shared);
        assert_eq!(lines(&m), ["Windows", "1", "5", "Quiet(1)"]);
        act(&mut m, WINDOWS);
        assert_eq!(lines(&m)[..5], ["Windows", "6", "3", "4", "1"]);
        act(&mut m, WINDOWS);
        // Not while the pointer is at work, and not for what is not worth a word.
        m.on_event(&Event::MouseMove { x: 100.0, y: 510.0 });
        tick(&mut m, T0 + 1, &cpu(&[20, 5, 500, 2, 10, 600]));
        assert_eq!(lines(&m)[0], "Windows");
        settle(&mut m);
        tick(&mut m, T0 + 2, &cpu(&[20, 5, 500, 2, 10, 600]));
        assert_eq!(lines(&m).last().unwrap(), "Windows");
        // Memory that is packed is not its own.
        show(&mut m, |v| v.measure = Measure::Mem);
        assert_eq!(lines(&m)[0], "Windows");
        let packed = lock(&shared.apps).intern(apps::COMPRESSED);
        assert_eq!(packed, 7);
        let mb = |id, mb: u64| entry(id, &[(A_MEM, mb << 10), (A_PROCS, 1)]);
        tick(&mut m, T0 + 3, &[mb(1, 900), mb(3, 500), mb(7, 4000)]);
        assert_eq!(lines(&m), ["1", "Windows"]);
        assert_eq!(m.list.left_out(), (2, Some(4500 << 10)));
    }

    #[test]
    fn a_window_keeps_a_program_of_windows_in_sight() {
        let shared = with_windows();
        second(&shared, T0, true, &cpu(&[500, 20, 300, 20, 100, 40]));
        let mut m = screen(&shared);
        assert_eq!(order(&m), [1, 5, 2]);
        *lock(&shared.windowed) = Some(HashSet::from([4]));
        assert!(m.on_event(&Event::QueryDone));
        update(&mut m);
        assert_eq!(order(&m), [1, 5, 2, 4]);
        // It has ended since: at a time when it ran it is still what the user had opened.
        *lock(&shared.windowed) = Some(HashSet::new());
        m.on_event(&Event::QueryDone);
        lock(&shared.live).now = cpu(&[500]);
        show(&mut m, |v| v.pinned = Some(T0));
        m.on_event(&Event::Tick);
        update(&mut m);
        assert_eq!(order(&m), [1, 5, 2, 4]);
        show(&mut m, |v| v.pinned = None);
        assert_eq!(order(&m), [1]);
    }

    #[test]
    fn the_switch_is_one_for_all_lists_and_is_stored() {
        let shared = with_windows();
        second(&shared, T0, true, &cpu(&[500, 20, 300, 20, 100, 40]));
        let rx = with_writer(&shared);
        let stored = || {
            rx.try_iter().find_map(|msg| match msg {
                WriterMsg::Setting(key, value) => Some((key, value)),
                _ => None,
            })
        };
        let (mut m, mut other) = (screen(&shared), screen(&shared));
        // While the pointer is on the list and a row of Windows is open below the line.
        m.on_event(&Event::MouseMove { x: 100.0, y: 510.0 });
        act(&mut m, WINDOWS);
        act(&mut m, LIST_ROWS.start + 3);
        assert_eq!(lines(&m)[3..6], ["Windows", "3", "Actions(1)"]);
        act(&mut m, HIDE);
        assert_eq!(stored(), Some((HIDE_KEY.into(), "0".into())));
        assert_eq!(lines(&m)[..3], ["1", "3", "Actions(1)"]);
        assert_eq!(order(&m), [1, 3, 5, 6, 2, 4]);
        update(&mut other);
        assert_eq!(order(&other), [1, 3, 5, 6, 2, 4]);
        assert_eq!(order(&screen(&shared)).len(), 6, "a new window has it too");
        // The open row stays until it is closed.
        act(&mut m, HIDE);
        assert_eq!(stored(), Some((HIDE_KEY.into(), "1".into())));
        assert_eq!(order(&m), [1, 3, 5, 2]);
        assert_eq!(m.list.left_out().0, 2);
        act(&mut m, LIST_ROWS.start + 3);
        assert_eq!(lines(&m), ["1", "5", "2", "Windows"]);
        // Also while Ctrl holds the list.
        key(&mut m, VK_CONTROL);
        act(&mut m, HIDE);
        assert_eq!(order(&m).len(), 6);
    }

    #[test]
    fn search_finds_what_is_left_out_and_says_whose_it_is() {
        let shared = with_windows();
        second(&shared, T0, true, &cpu(&[500, 20, 300, 20, 100, 40]));
        let mut m = Monitor::new(shared.clone());
        let mut g = Gfx::offscreen(853, 959, 96.0).unwrap();
        let mut ui = Ui::default();
        drawn(&mut m, &mut g, &mut ui);
        let line = ui.get(WINDOWS).unwrap();
        assert_eq!(line.name, "Windows, 3 programs");
        assert_eq!(
            (line.value.as_str(), line.expanded),
            ("CPU 3.6%", Some(false))
        );
        let switch = ui.get(HIDE).unwrap();
        assert_eq!((switch.role, switch.selected), (Role::Switch, true));
        assert!(switch.focusable());

        typed(&mut m, "svch");
        drawn(&mut m, &mut g, &mut ui);
        assert_eq!(lines(&m), ["3", "5"]);
        assert!(ui.get(WINDOWS).is_none());
        let said = |ui: &Ui, app| ui.get(LIST_ROWS.start + app).unwrap().value.clone();
        assert!(said(&ui, 3).contains("part of Windows"));
        assert!(
            !said(&ui, 5).contains("part of Windows"),
            "only looks like it"
        );
        m.on_event(&Event::Action(CLEAR));
        assert_eq!(lines(&m).last().unwrap(), "Windows");
    }

    #[test]
    fn what_leads_to_a_program_of_windows_shows_it() {
        let shared = with_windows();
        second(&shared, T0, true, &cpu(&[500, 20, 300, 20, 100, 40]));
        let rx = with_writer(&shared);
        let mut m = Monitor::new(shared.clone());
        let mut g = Gfx::offscreen(853, 959, 96.0).unwrap();
        let mut ui = Ui::default();
        drawn(&mut m, &mut g, &mut ui);
        typed(&mut m, "something else");
        // As the window does for the link of an event.
        let (t, measure) = (T0 - 9000, Measure::Cpu);
        m.on_event(&Event::Moment { t, measure });
        m.on_event(&Event::Filter(4));
        drawn(&mut m, &mut g, &mut ui);
        let ids = std::iter::from_fn(|| asked(&rx)).filter_map(|(q, id)| match q {
            Query::Moment { .. } => Some(id),
            _ => None,
        });
        // The history answers later. App 4 is so far down that it has to be scrolled to.
        let mut all = cpu(&[500, 20, 300, 0, 100, 40]);
        all.extend((10..60).map(|id| entry(id, &[(A_CPU, 60), (A_PROCS, 1)])));
        let row = row(t, 1, true, &all);
        let answers = ids.collect::<Vec<_>>();
        assert!(answers.into_iter().any(|id| {
            let reply = Reply::Moment(Some((row.clone(), all.clone())));
            m.on_reply(id, reply)
        }));
        drawn(&mut m, &mut g, &mut ui);
        assert!(order(&m).contains(&4) && !order(&m).contains(&3));
        let row = ui.get(LIST_ROWS.start + 4).expect("it is in view");
        assert_eq!(row.expanded, Some(true));
        assert!(row.selected);
    }

    #[test]
    fn columns_at_three_widths() {
        let t = resolve(Mode::Light, Accent::Teal);
        let mut g = Gfx::offscreen(1920, 100, 96.0).unwrap();
        let mut ui = Ui::default();
        let mut row = vm("Notes", "Some Company", AppKind::App, Some(120));
        row.activity = [0, i64::MAX, i64::MAX, i64::MAX];
        let uses = activity_icons(&row.activity, T0);
        let mut shown = |row: &RowVm, w: f32| {
            let r = rect(16.0, 0.0, w - 32.0, ROW_H);
            let c = columns(&mut g, r, Measure::Net);
            // Value, bar and what is left of them never meet, and stay inside.
            assert!(c.right <= r.x + r.w && c.bar.0 + c.bar.1 < c.right - 42.0);
            assert!(c.bar.0 > r.x + PAD + 150.0, "{w}");
            g.begin(t.bg_bottom);
            let line = (row, &uses[..], false);
            let out = draw_row(
                &mut g,
                &mut ui,
                r,
                &c,
                line,
                ((Measure::Net, false), Some(1000)),
                &t,
            );
            assert!(!g.end());
            out
        };
        // (the activity icons, "Unsigned")
        row.unsigned = true;
        for w in [640.0, 853.0, 1920.0] {
            assert_eq!(shown(&row, w), (true, true), "{w}");
        }
        // With little room the icons go first, then the tag, which is whole or not there. The
        // name and what is in force stay.
        row.state.paused = true;
        row.state.blocked = Some(true);
        row.name = "Notes for a Very Long Meeting of Everybody in the Whole Company".into();
        assert_eq!(shown(&row, 640.0), (false, true));
        assert_eq!(shown(&row, 1920.0), (true, true));
    }

    #[test]
    fn the_list_is_one_stop_for_tab() {
        let shared = shared(30);
        second(&shared, T0, true, &cpu(&[50; 30]));
        let mut m = Monitor::new(shared);
        let mut g = Gfx::offscreen(853, 959, 96.0).unwrap();
        let mut ui = Ui::default();
        drawn(&mut m, &mut g, &mut ui);
        let mut stops = Vec::new();
        loop {
            ui.focus_next();
            let id = ui.focus.unwrap();
            if stops.contains(&id) {
                break;
            }
            stops.push(id);
        }
        let of_list = stops.iter().filter(|id| app_of(**id).is_some());
        assert_eq!(of_list.count(), 1, "{stops:x?}");
    }

    #[test]
    fn lines_in_view() {
        let tops = |n: usize| (0..=n).map(|i| i as f32 * ROW_H).collect::<Vec<_>>();
        assert_eq!(visible_rows(0.0, 400.0, &tops(100)), 0..12);
        assert_eq!(visible_rows(60.0, 400.0, &tops(100)), 1..13);
        assert_eq!(visible_rows(0.0, 400.0, &tops(3)), 0..3);
        assert_eq!(visible_rows(9999.0, 400.0, &tops(3)), 3..3);
        assert_eq!(visible_rows(0.0, 0.0, &tops(3)), 0..0);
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
        assert!(spoken(&m.list.rows[2], &[], (Measure::Gpu, false))
            .starts_with("GPU unknown, Some Company"));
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
    fn rows_are_let_go_at_once() {
        let shared = shared(3);
        second(&shared, T0, true, &cpu(&[10, 20, 30]));
        let mut m = screen(&shared);
        let over = Event::MouseMove { x: 100.0, y: 510.0 };
        let beside = Event::MouseMove { x: 100.0, y: 100.0 };
        // The pointer leaves for another place of the page, or the window.
        for (i, leave) in [beside, Event::MouseLeave].into_iter().enumerate() {
            let t = T0 + 10 * i as i64;
            tick(&mut m, t + 1, &cpu(&[10, 20, 30]));
            assert!(!m.on_event(&over));
            tick(&mut m, t + 2, &cpu(&[99, 20, 30]));
            assert_eq!(order(&m), [3, 2, 1]);
            m.stale = false;
            assert!(m.on_event(&leave));
            assert!(
                m.stale,
                "all is drawn again, not only what follows the mouse"
            );
            update(&mut m);
            assert_eq!(order(&m), [1, 3, 2], "without waiting for the next second");
            assert!(!m.on_event(&leave), "only once");
        }

        // At rest, with the next second. A mouse that trembles is at rest.
        m.on_event(&over);
        settle(&mut m);
        let near = Event::MouseMove { x: 101.0, y: 509.0 };
        m.on_event(&near);
        assert!(m.list.used.is_none());
        tick(&mut m, T0 + 20, &cpu(&[10, 20, 30]));
        assert_eq!(order(&m), [3, 2, 1]);
        m.on_event(&Event::MouseMove { x: 104.0, y: 510.0 });
        assert!(m.list.used.is_some());

        // Ctrl goes on holding them.
        tick(&mut m, T0 + 21, &cpu(&[99, 20, 30]));
        key(&mut m, VK_CONTROL);
        m.on_event(&beside);
        update(&mut m);
        assert_eq!(order(&m), [3, 2, 1]);
        m.on_event(&Event::KeyUp { vk: VK_CONTROL.0 });
        update(&mut m);
        assert_eq!(order(&m), [1, 3, 2]);
    }

    #[test]
    fn a_menu_holds_the_rows_until_it_closes() {
        let shared = shared(3);
        second(&shared, T0, true, &cpu(&[10, 20, 30]));
        let mut m = screen(&shared);
        let mut g = Gfx::offscreen(853, 959, 96.0).unwrap();
        let mut ui = Ui::default();
        ui.open_menu(Menu::default());
        drawn(&mut m, &mut g, &mut ui);
        second(&shared, T0 + 1, true, &cpu(&[99, 20, 30]));
        m.on_event(&Event::Tick);
        settle(&mut m); // as long as it is open
        drawn(&mut m, &mut g, &mut ui);
        assert_eq!(order(&m), [3, 2, 1]);
        ui.close_menu();
        drawn(&mut m, &mut g, &mut ui);
        assert_eq!(order(&m), [1, 3, 2]);

        // With the pointer over the list the next click may follow at once.
        let over = Event::MouseMove { x: 100.0, y: 700.0 };
        m.on_event(&over);
        ui.open_menu(Menu::default());
        drawn(&mut m, &mut g, &mut ui);
        second(&shared, T0 + 2, true, &cpu(&[10, 20, 30]));
        m.on_event(&Event::Tick);
        ui.close_menu();
        drawn(&mut m, &mut g, &mut ui);
        assert_eq!(order(&m), [1, 3, 2]);
        settle(&mut m);
        m.on_event(&Event::Tick);
        drawn(&mut m, &mut g, &mut ui);
        assert_eq!(order(&m), [3, 2, 1]);
    }

    #[test]
    fn the_temp_tab_has_the_list_of_the_cpu_tab() {
        let shared = shared(3);
        second(&shared, T0, true, &cpu(&[5, 2000, 30]));
        let mut m = screen(&shared);
        let list = |m: &Monitor| (order(m), values(m), m.list.whole, m.list.lines.len());
        let of_cpu = list(&m);
        assert_eq!(of_cpu.2, Some(10_000));
        show(&mut m, |v| v.measure = Measure::Temp);
        assert_eq!(list(&m), of_cpu);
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
        values[1] = 10;
        settle(&mut m);
        tick(&mut m, T0 + 1, &cpu(&values));
        assert_eq!((m.list.selected, m.list.at), (Some(2), 99));
        // The view goes with it: a screen reader's focus stays on a row that is there.
        assert_eq!(m.list.scroll.y, 98.0 * ROW_H);
        // By mouse the list stays where it is.
        m.on_event(&Event::Focus(Some(LIST_ROWS.start + 5)));
        m.on_event(&Event::MouseDown { x: 100.0, y: 510.0 });
        assert_eq!((m.list.selected, m.list.reveal), (Some(5), false));
        values[4] = 9999;
        settle(&mut m);
        tick(&mut m, T0 + 2, &cpu(&values));
        assert_eq!((m.list.selected, m.list.at), (Some(5), 0));
        assert_eq!(m.list.scroll.y, 98.0 * ROW_H);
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
        assert_eq!(at(&mut m, VK_NEXT), 11);
        assert_eq!(at(&mut m, VK_END), 100);
        assert_eq!(at(&mut m, VK_PRIOR), 90);
        // The app ends: the next key goes on from its place.
        let mut apps = cpu(&values);
        apps.remove(89);
        settle(&mut m);
        tick(&mut m, T0 + 1, &apps);
        assert_eq!(at(&mut m, VK_DOWN), 91);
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
        m.list.scroll.y = 700.0;
        typed(&mut m, "app 09");
        assert_eq!(order(&m), (90..=99).collect::<Vec<_>>());
        assert_eq!(m.list.scroll.y, 0.0);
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
    fn mini_graphs_leave_out_breaks() {
        let shared = shared(1);
        second(&shared, T0, true, &cpu(&[1]));
        let rx = with_writer(&shared);
        let mut m = screen(&shared);
        // A day with an hour at its start and one at its end.
        let from = T0 - 86_400;
        show(&mut m, |v| v.range = Range::Fixed(from, T0));
        m.timebar = Default::default(); // its answer has come
        let part = |t: i64| (0..60).map(move |i| t + 60 * i);
        let times: Vec<i64> = part(from).chain(part(T0 - 3600)).collect();
        let pt = |t: &i64| Pt {
            t: *t,
            avg: 1.0,
            peak: 1.0,
            n: 60,
        };
        m.set_points(times.iter().map(pt).collect(), 60);
        let level = m.list.asked.unwrap();
        while m.list.asked == Some(level) {
            assert!(!on_reply(&mut m, level.0, Reply::Rows(Vec::new())));
        }
        let (id, _) = m.list.asked.unwrap();
        let jobs = rx
            .try_iter()
            .filter(|q| matches!(q, WriterMsg::Db(_, i) if *i == id));
        assert_eq!(jobs.count(), 1, "one question for both stretches");
        let rows = times.iter().map(|t| row(*t, 60, true, &cpu(&[500])));
        assert!(on_reply(&mut m, id, Reply::Rows(rows.collect())));
        let pts = m.list.minis.points(1);
        // All 60 columns are for the two hours: one for each 2 minutes.
        assert_eq!(pts.iter().filter(|p| p.n > 0).count(), 60);
        assert_eq!(Axis::of(&pts, 1, 130.0).unwrap().breaks().count(), 1);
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
        assert_eq!(order(&m), [3]); // the two that did nothing are folded
        assert_eq!(values(&m), [Some(77), Some(0), Some(0)]);
        let running: Vec<bool> = m.list.rows.iter().map(|r| r.running).collect();
        assert_eq!(running, [false, true, true]);
        assert!(spoken(&m.list.rows[0], &[], (Measure::Cpu, false))
            .ends_with("1 process, not running now"));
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
        hide_windows(&shared, false);
        let mut m = screen(&shared);
        m.on_event(&Event::Action(SORT_BY + 2));
        let see = |m: &mut Monitor, ids: &[u32]| {
            *lock(&m.shared.windowed) = Some(ids.iter().copied().collect());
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
    fn the_scroll_bar_can_be_dragged() {
        let shared = shared(100);
        second(&shared, T0, true, &cpu(&[5; 100]));
        let mut m = screen(&shared);
        m.list.scroll.set(LIST, 100.0 * ROW_H);
        let (track, top, h) = m.list.scroll.bar().unwrap();
        assert_eq!((top, h), (500.0, 400.0 * 400.0 / 3600.0));
        let x = track.x + 5.0;
        assert!(m.on_event(&Event::MouseDown { x, y: 510.0 }));
        assert_eq!(m.list.scroll.y, 0.0);
        assert!(m.on_event(&Event::MouseMove { x: 0.0, y: 690.0 }));
        assert_eq!(m.list.scroll.y.round(), 1620.0);
        m.on_event(&Event::MouseMove { x, y: 9000.0 });
        assert_eq!(m.list.scroll.y, 3200.0);
        m.on_event(&Event::MouseUp { x, y: 9000.0 });
        assert!(!m.on_event(&Event::MouseMove { x, y: 510.0 }));
        // The wheel stops at both ends.
        let wheel = |delta| Event::Wheel {
            x: 100.0,
            y: 600.0,
            delta,
        };
        m.on_event(&wheel(-3.0));
        assert_eq!(m.list.scroll.y, 3200.0);
        m.on_event(&wheel(1.0));
        assert_eq!(m.list.scroll.y, 3100.0);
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
    pub(crate) fn busy(n: u32) -> Monitor {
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
        {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
            let past = now.as_secs() as i64 - 600;
            let mut activity = lock(&shared.activity);
            let mut rules = lock(&shared.rules);
            for id in 1..=n {
                let used = |at: u32| match (id + at) % 5 {
                    0 => past,
                    1 if at < 2 => i64::MAX,
                    _ => 0,
                };
                activity.insert(id, [used(1), used(0), used(3), used(6)]);
                let state = control::State {
                    disabled: (id % 7 == 3).then_some(true),
                    blocked: (id % 6 == 1).then_some(true),
                    prio: (id % 5 == 2).then_some(Prio::BelowNormal),
                    paused: id % 6 == 0,
                    guard: None,
                    ..control::State::default()
                };
                rules.apps.insert(id, state);
            }
            let mut reg = lock(&shared.apps);
            for id in (1..=n).filter(|id| id % 4 == 0) {
                let facts = facts::Facts {
                    name: reg.meta(id).unwrap().name.clone(),
                    sign: Sign::None,
                    ..facts::Facts::default()
                };
                reg.set_facts(id, &facts);
            }
        }
        shared.rules_gen.fetch_add(1, Acquire);
        let mut m = Monitor::new(shared);
        for scale in [100, 150] {
            for id in 1..=n {
                let (name, _, exe, window) = app(id);
                if window {
                    m.list.windowed.insert(id);
                }
                let px = 20 * scale / 100;
                let real = apps::icon_bgra(&format!(r"C:\Windows\{exe}"), px);
                let color = [id * 90 % 199, id * 50 % 191, id * 140 % 211, 255].map(|c| c as u8);
                let made = || color.repeat((px * px) as usize);
                let bgra = real.or((name.len() % 3 != 0).then(made));
                let icon = (px, bgra);
                // Those for 150% are taken by the pictures at that scale.
                SCALED.with(|s| s.borrow_mut().insert((id, scale), icon));
            }
        }
        m
    }

    /// Side in pixels and picture, by app and scale in percent.
    type Scaled = HashMap<(u32, u32), (u32, Option<Vec<u8>>)>;

    thread_local! {
        static SCALED: std::cell::RefCell<Scaled> = Default::default();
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
                ui.icons.fill(k.0, i.0, i.1.clone());
            }
        });
        let r = rect(68.0, 44.0, w - 68.0, h - 44.0);
        for frame in 0..2 {
            ui.focus = if frame == 0 { m.focus } else { ui.focus };
            ui.keyboard = m.focus.is_some();
            g.begin(t.bg_bottom);
            let all = [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)];
            g.gradient_fill(&all, t.bg_top, t.bg_bottom);
            g.rrect(rect(0.0, 44.0, 68.0, h - 44.0), 0.0, Some(t.nav), None);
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
        for (theme, t) in [("light", &light), ("dark", &dark)] {
            let mut m = busy(130);
            m.on_event(&Event::Tick);
            picture(&format!("{theme}-closed"), &mut m, DEFAULT, 100, t);
            let app = order(&m)[1];
            let procs = (1..=7).map(|i| {
                (
                    crate::model::ProcKey {
                        pid: 4000 + i,
                        start: 0,
                    },
                    app,
                )
            });
            let now = procs.clone().map(|(key, app)| ProcNow {
                key,
                parent: 4001,
                app,
                cpu: 120,
                mem_kb: 90 << 10,
                more: None,
            });
            lock(&m.shared.live).proc_now.extend(now);
            lock(&m.shared.live).procs.extend(procs);
            m.on_event(&Event::Action(LIST_ROWS.start + app));
            picture(&format!("{theme}-open"), &mut m, DEFAULT, 100, t);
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
        m.list.scroll.y = 9999.0;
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
        m.list.scroll.y = 0.0;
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
        // It opens on the table of processes, which has rows of its own.
        send(
            WM_WIDGET,
            (crate::ui::monitor::TAB + Measure::Cpu as u32) as usize,
            0,
        );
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
            (5, "CPU", true)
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
