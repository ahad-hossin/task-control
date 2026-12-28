//! Monitor screen: layout, tabs, live graph, details line, banners, view state. T16.
//!
//! The time bar (`timebar.rs`) and the app list (`list.rs`) are parts of this screen with a file
//! of their own. What they share is here:
//!
//! - **State.** `Monitor::timebar`, `list` and `badges` hold what each part keeps between frames.
//! - **View.** `Monitor::view` says what is shown. Change it with `set_view` only: that loads the
//!   points again and then calls `timebar::view_changed` and `list::view_changed`.
//! - **Points.** `points` are the ones on the graph, kept up to date from the live ring at each
//!   tick. The ring holds 5 minutes; for more, the time bar asks the database and hands the
//!   answer to `set_points`. New rows are then added to that.
//! - **Time and place.** `visible` is the range asked for. `axis` says where each time is on the
//!   graph: long stretches without data are narrow. `x_at` and `time_at` use it; `time_at` gives
//!   nothing while the per-core view hides the graph.
//! - **Queries.** `ask` sends one and returns its request ID. The answer comes to `on_reply` of
//!   the part that asked, also when it is no longer wanted: compare the ID with the last one.
//! - **IDs.** Widgets and actions are numbered from `MONITOR_IDS`, `TIMEBAR_IDS` and `LIST_IDS`.
//!   `SEARCH_ID` belongs to the list, whose rows are numbered by app: see `LIST_ROWS`. A screen
//!   reader says the name of a widget and then its value, so a value goes into only one of them.
//!
//! **Drawing** goes banners, tabs, headline with the main control of the tab at its right end,
//! graph, `timebar::draw`, details line, `game::draw`, `list::draw`, `timebar::draw_over`. This is
//! also the order the Tab key follows.
//!
//! `draw_over` is a step of its own, `Monitor::draw_over`: while the mouse moves over the graph
//! only that step is repeated. For this, `on_event` sets `stale` for everything that may change
//! more than what `draw_over` draws.
//!
//! **Events.** `Tick` is handled by `Monitor` first, so both parts see the new row, then by the
//! time bar, then by the list. `Focus`, `KeyUp` and the mouse events go to the time bar and then
//! to the list, always to both. `Key` and `Char` go first to the part that has the focused
//! widget, the time bar if neither has, and to the other one only when that returns false.
//! `Action` goes only to the owner of its number. `QueryDone` goes only to the list, whose threads
//! use it to say that they have a result; answers to queries come to `on_reply`.

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::VecDeque;
use std::mem::take;
use std::ops::Range as Ids;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::UI::Input::KeyboardAndMouse::{
    VIRTUAL_KEY, VK_END, VK_HOME, VK_LEFT, VK_RIGHT,
};

use crate::apps::{AppKind, COMPRESSED};
use crate::lang;
use crate::model::*;
use crate::pack;
use crate::recorder::{lock, DbJob, Details, Notice, Query, Reply, Shared, DEV_DISK, DEV_GPU};
use crate::ui::axis::Axis;
use crate::ui::gfx::{Align, Font, Gfx, Rect};
use crate::ui::graph::{self, Pt, Scale};
use crate::ui::kit::{self, edge, faded, font, rect};
use crate::ui::parts::{self, MARGIN};
use crate::ui::screens::{Cmd, Page, Panel};
use crate::ui::theme::{Color, Theme};
use crate::ui::timebar::{app_value, from_ring, point_at, Range};
use crate::ui::widgets::{high_contrast_theme, Event, Menu, MenuItem, Role, Ui, Widget, SEARCH_ID};
use crate::ui::{
    badges, compare, fmt, game, list, overload, power, settings, strip, timebar, ways,
};

/// Widget IDs and action numbers of this file, and of each part.
pub const MONITOR_IDS: Ids<u32> = 0x100..0x1_0000;
pub const TIMEBAR_IDS: Ids<u32> = 0x1_0000..0x2_0000;
pub const LIST_IDS: Ids<u32> = 0x2_0000..0x4_0000;
pub const BADGE_IDS: Ids<u32> = 0x4_0000..0x5_0000;
pub const STRIP_IDS: Ids<u32> = 0x5_0000..0x6_0000;
pub const POWER_IDS: Ids<u32> = 0x6_0000..0x7_0000;
/// More of the list: the row of an app has this plus the app's ID, wherever it is in the list, so
/// that a screen reader stays with the app when the order changes.
pub const LIST_ROWS: Ids<u32> = 0x10_0000..0x800_0000;
/// The processes in the open row: this plus the ID of the process.
pub const LIST_PROCS: Ids<u32> = 0x800_0000..0x1000_0000;
/// The arrow of a row in the table of processes: this plus the app's ID.
pub const TWISTS: Ids<u32> = 0x7_0000..0x10_0000;

/// The graph. Its widget is there unless the per-core view is open.
pub const GRAPH: u32 = 0x100;
const CORES: u32 = 0x101;
pub const DEVICE: u32 = 0x102;
const DETAILS: u32 = 0x103;
pub const HEADLINE: u32 = 0x104;
const PAGE_FILE: u32 = 0x105;
pub(super) const TAB: u32 = 0x110;
const BANNER: u32 = 0x120;
const BANNER_CLOSE: u32 = 0x130;
/// Opens Settings, where something can be done about it.
const BANNER_FIX: u32 = 0x140;
const FIX_END: u32 = 0x150;
/// Actions of the device menu: all devices, or this plus the device ID.
const DEVICE_ALL: u32 = 0x1000;
/// One logical processor each in the per-core view.
const CORE: u32 = 0x8000;

/// What the ring can show without the database.
pub const LIVE: Range = Range::Live(300);

/// In tab order.
pub const TABS: [(Measure, &str); 8] = [
    (Measure::Procs, n!("Processes")),
    (Measure::Cpu, "CPU"),
    (Measure::Mem, n!("Memory")),
    (Measure::Disk, n!("Disk")),
    (Measure::Gpu, "GPU"),
    (Measure::Net, n!("Net")),
    (Measure::Temp, n!("Temp")),
    (Measure::Power, n!("Power")),
];

/// Seconds shown per processor.
const CORE_SECS: i64 = 60;
/// A device missing from this many rows in a row is gone. One missed read is not enough.
const GONE: u8 = 5;

thread_local! {
    /// The measures that have had a value in this run, by `Measure as usize`. Kept past the
    /// window, so a source that fails for a while does not lose its tab when it is reopened.
    static SEEN: Cell<[bool; 8]> = const { Cell::new([false; 8]) };
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct View {
    pub measure: Measure,
    pub range: Range,
    /// Pinned moment, Unix seconds.
    pub pinned: Option<i64>,
    /// Selected device ID; `None` is all devices.
    pub device: Option<u32>,
}

/// Screen rectangles in DIPs.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Layout {
    /// All banners together; as many as fit.
    pub banner: Rect,
    pub tabs: Rect,
    /// The value of the open tab and what it means. At its right end is the tab's main control,
    /// such as the choice of a disk, and before that "Return to live".
    pub headline: Rect,
    /// `graph::plot_rect` gives the part with the plot.
    pub graph: Rect,
    /// Scale of the temperature, left of the graph. Without width while there is none.
    pub strip: Rect,
    pub time_labels: Rect,
    /// Facts, on the line that the range buttons end.
    pub details: Rect,
    pub time_controls: Rect,
    /// Overview strip or own dates. Without height while neither is shown.
    pub overview: Rect,
    /// The game that is played. Without height while there is none to show.
    pub game: Rect,
    pub search: Rect,
    pub list: Rect,
}

/// The files that `Monitor` passes answers on to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Part {
    Timebar,
    List,
    Badges,
    Strip,
    Power,
    Ways,
    Compare,
    Headline,
}

/// System values and complete app list of one moment.
type Apps = Option<(SysVals, Vec<Entry>)>;

pub struct Monitor {
    pub shared: Arc<Shared>,
    /// Read it freely; change it with `set_view`.
    pub view: View,
    pub timebar: timebar::State,
    pub list: list::State,
    pub strip: strip::State,
    pub badges: badges::State,
    pub power: power::State,
    pub ways: ways::State,
    pub compare: compare::State,
    /// Rectangles of this frame, in the window's DIPs.
    pub layout: Layout,
    /// The widget with the keyboard focus.
    pub focus: Option<u32>,
    /// System values of the newest row.
    pub sys: SysVals,
    /// As in `Live::details`, except `cores`, which stays empty.
    pub details: Details,
    /// Where the newest row ends, or the time of opening before there is one.
    now: i64,
    /// Points in the visible range, in time order, between a marker at each end of it.
    pts: Vec<Pt>,
    /// Seconds per database row of `pts`.
    step: i64,
    /// Seconds that a new row may be away from the point it is added to.
    bucket: i64,
    /// Points, step and measure from before the view changed. They stay on the graph for as long
    /// as the time bar waits for the new ones.
    held: Option<(Vec<Pt>, i64, Measure)>,
    /// `t` of the newest row taken from the ring.
    seen: Option<i64>,
    dev_gen: Option<u32>,
    /// The selected device in the newest row.
    pub dev: Option<Entry>,
    /// Devices in use, and how many rows in a row each has been missing from.
    present: Vec<(u32, u8)>,
    /// Those with a temperature in the newest row.
    pub warm: Vec<u32>,
    device_menu: bool,
    facts_menu: bool,
    /// The complete app list of time `t`, for the headline. `None`: not to be had.
    apps_at: Option<(i64, Apps)>,
    apps_asked: Option<(u64, i64)>,
    cores_on: bool,
    cores: VecDeque<(i64, Vec<u16>)>,
    /// More than what `draw_over` draws may have changed since `draw`.
    pub(super) stale: bool,
    /// A frame was drawn since the last tick; none is while the window is minimized.
    drawn: bool,
    /// An arrow key was just pressed on a tab: the tab it moves to is opened.
    arrow: bool,
    /// The setting `tabs_hidden` as it was last seen.
    tabs_hidden: String,
    closed: Vec<Notice>,
    /// Ticks in a row without network use per app.
    net_off: u8,
    asked: Vec<(u64, Part)>,
    /// What this screen and its parts ask the window for.
    pub commands: Vec<Cmd>,
    overload: overload::State,
    pub game: game::State,
}

impl Monitor {
    pub fn new(shared: Arc<Shared>) -> Monitor {
        let clock = SystemTime::now().duration_since(UNIX_EPOCH);
        let mut m = Monitor {
            shared,
            view: View {
                measure: Measure::Cpu,
                range: LIVE,
                pinned: None,
                device: None,
            },
            timebar: Default::default(),
            list: Default::default(),
            strip: Default::default(),
            badges: Default::default(),
            compare: Default::default(),
            power: Default::default(),
            ways: Default::default(),
            layout: layout(853.0, 843.0, 0, false, false),
            focus: None,
            sys: SysVals::default(),
            details: Details::default(),
            now: clock.map_or(0, |d| d.as_secs() as i64),
            pts: Vec::new(),
            step: 1,
            bucket: 0,
            held: None,
            seen: None,
            dev_gen: None,
            dev: None,
            present: Vec::new(),
            warm: Vec::new(),
            device_menu: false,
            facts_menu: false,
            apps_at: None,
            apps_asked: None,
            cores_on: false,
            cores: VecDeque::new(),
            stale: true,
            drawn: true,
            arrow: false,
            closed: Vec::new(),
            net_off: GONE,
            tabs_hidden: String::new(),
            asked: Vec::new(),
            commands: Vec::new(),
            overload: overload::State::default(),
            game: Default::default(),
        };
        m.reload();
        game::tick(&mut m);
        let view = m.view;
        strip::view_changed(&mut m, &view);
        m
    }

    /// As a new window opens it: with the processes.
    pub fn open(shared: Arc<Shared>) -> Monitor {
        let mut m = Monitor::new(shared);
        m.open_tab(Measure::Procs);
        m
    }

    // --- For the time bar and the list ---

    /// Shows something else. False when that is what is shown already. Another measure starts
    /// with all devices, and what is gone gives way: a tab to CPU, a device to all of them.
    pub fn set_view(&mut self, mut view: View) -> bool {
        let old = self.view;
        if !shown(view.measure) {
            view.measure = Measure::Cpu;
        }
        list::table::only_now(self, &mut view);
        let there = |id: &u32| self.present.iter().any(|p| p.0 == *id);
        view.device = view
            .device
            .filter(|id| view.measure == old.measure && there(id));
        // Without the temperature of the CPU the tab opens with the first part that has one.
        if view.measure == Measure::Temp
            && old.measure != Measure::Temp
            && self.sys.v[S_CPU_TEMP].is_none()
        {
            view.device = self.warm.iter().copied().find(there);
        }
        if view == old {
            return false;
        }
        self.view = view;
        self.stale = true;
        if (view.range, view.pinned) != (old.range, old.pinned) {
            self.cores_on = false; // that view has no history
        }
        self.want_cores(true);
        if (view.measure, view.range, view.device) != (old.measure, old.range, old.device) {
            if self.held.is_none() || !self.timebar.waiting() {
                self.held = Some((take(&mut self.pts), self.step, old.measure));
            }
            self.reload();
        }
        timebar::view_changed(self, &old);
        self.let_go();
        list::view_changed(self, &old);
        badges::view_changed(self, &old);
        compare::view_changed(self, &old);
        strip::view_changed(self, &old);
        power::view_changed(self, &old);
        ways::view_changed(self, &old);
        true
    }

    /// Seconds per database row of `points`.
    pub(super) fn step(&self) -> i64 {
        self.picture().1
    }

    /// The visible time range asked for: from, and to, which is not part of it.
    pub fn visible(&self) -> (i64, i64) {
        match self.view.range {
            Range::Live(secs) => (self.now.saturating_sub(secs.max(1)), self.now),
            Range::Fixed(from, to) => (from, to.max(from.saturating_add(1))),
        }
    }

    /// Where the newest row ends.
    pub fn now(&self) -> i64 {
        self.now
    }

    /// The points on the graph, in its unit: 0.01% also for memory. One with `n` 0 only marks an
    /// end of the range. They are those of the view before while the time bar waits for an answer.
    pub fn points(&self) -> &[Pt] {
        self.picture().0
    }

    /// What is on the graph: points, seconds per database row, and what they measure.
    fn picture(&self) -> (&[Pt], i64, Measure) {
        match &self.held {
            Some((pts, step, measure)) if self.timebar.waiting() => (pts, *step, *measure),
            _ => (&self.pts, self.step, self.view.measure),
        }
    }

    /// Forgets the picture before once nothing is on its way that would replace it.
    fn let_go(&mut self) {
        if !self.timebar.waiting() {
            self.held = None;
        }
    }

    /// Points as `Db::graph` gives them for the current measure, in the unit of the graph.
    pub fn in_unit(&self, mut pts: Vec<Pt>) -> Vec<Pt> {
        if self.view.measure == Measure::Mem {
            // shortcut: the share is of the memory there is now; store the total per point if
            // history from before a memory upgrade has to be right.
            match self.sys.v[S_MEM_TOTAL].filter(|total| *total > 0) {
                Some(total) => {
                    for p in &mut pts {
                        p.avg = p.avg * 10_000.0 / total as f64;
                        p.peak = p.peak * 10_000.0 / total as f64;
                    }
                }
                None => pts.clear(),
            }
        }
        pts
    }

    /// Shows points that came from the database for the current view, as `Db::graph` gives them,
    /// in place of what the live ring has. `step` is `Level::secs`.
    ///
    /// Rows the database does not have yet are added from the ring, now and at each tick.
    pub fn set_points(&mut self, pts: Vec<Pt>, step: i64) {
        let pts = self.in_unit(pts);
        self.held = None;
        let have = pts.last().map_or(i64::MIN, end_of);
        self.pts = pts;
        self.step = step.max(1);
        let levels = [Level::S1, Level::M1, Level::M5];
        let level = levels.into_iter().find(|l| l.secs() >= step);
        self.set_bucket();
        let view = self.view;
        let shared = self.shared.clone();
        for row in lock(&shared.live).ring.iter().filter(|r| r.t >= have) {
            self.add(row, value(&view, row));
        }
        self.fit();
        strip::points_changed(self, level.unwrap_or(Level::M5));
        power::points_changed(self, level.unwrap_or(Level::M5));
        ways::points_changed(self, level.unwrap_or(Level::M5));
        list::points_changed(self);
    }

    /// The times on the graph, which begin at the left end of its plot.
    pub fn axis(&self) -> Axis {
        let (pts, step, _) = self.picture();
        let w = graph::plot_rect(self.layout.graph).w;
        Axis::of(pts, step, w).unwrap_or_else(|| Axis::plain(self.visible(), w))
    }

    /// Where time `t` is on the graph, in the window's DIPs. Outside the plot for other times.
    pub fn x_at(&self, t: i64) -> f32 {
        graph::plot_rect(self.layout.graph).x + self.axis().x(t) as f32
    }

    /// The time at `x` on the graph. `None` beside the plot and while there is no graph.
    pub fn time_at(&self, x: f32) -> Option<i64> {
        let axis = self.axis();
        let (from, to) = axis.range();
        let plot = graph::plot_rect(self.layout.graph);
        let part = f64::from((x - plot.x) / plot.w);
        let on = !self.per_core() && (0.0..=1.0).contains(&part);
        on.then(|| (axis.time(part * axis.width()) as i64).clamp(from, to - 1))
    }

    /// The stretches with data for a question about rows of `level`: from, to, and how many points
    /// fit on the graph.
    pub fn db_parts(&self, level: Level) -> Vec<(i64, i64, u32)> {
        let axis = self.axis();
        let parts = axis.parts().iter().filter(|p| !p.empty);
        // The step that a stretch begins in began before it.
        let floor = |t: i64| t - t.rem_euclid(level.secs());
        parts
            .map(|p| (floor(p.from), p.to, (p.right - p.left).max(1.0) as u32))
            .collect()
    }

    /// Asks the database. `None` when there is no writer.
    pub fn ask(&mut self, part: Part, query: Query) -> Option<u64> {
        let id = self.shared.ask(Page::Monitor.owner(), query)?;
        self.asked.push((id, part));
        Some(id)
    }

    /// The same with SQL of the part's own.
    pub fn ask_db(&mut self, part: Part, job: DbJob) -> Option<u64> {
        let id = self.shared.ask_db(Page::Monitor.owner(), job)?;
        self.asked.push((id, part));
        Some(id)
    }

    /// Runs what blocks on a thread of its own. Its answer comes as that of a question does.
    pub fn work(&mut self, part: Part, job: impl FnOnce() -> Reply + Send + 'static) -> u64 {
        let id = Shared::new_id(Page::Monitor.owner());
        self.asked.push((id, part));
        self.shared.work(id, job);
        id
    }

    // --- Values ---

    /// Reads the whole ring again, after the view has changed.
    fn reload(&mut self) {
        self.pts.clear();
        self.step = 1;
        self.bucket = 0;
        self.seen = None;
        self.dev = None;
        self.take_rows();
        self.fit();
    }

    /// Takes the rows that are new in the ring, and the values that are not stored. True when
    /// there is something new.
    fn take_rows(&mut self) -> bool {
        let shared = self.shared.clone();
        // Read before the list it belongs to, so that a change in between is seen next time.
        let gen = shared.dev_gen.load(Relaxed);
        let live = lock(&shared.live);
        let ring = &live.ring;
        // From the end: after a step back of the clock a time can be there twice.
        let known = self
            .seen
            .and_then(|t| ring.iter().rposition(|r| r.t == t))
            .map_or(0, |i| i + 1);
        let mut seen = SEEN.get();
        for (i, row) in ring.iter().enumerate().skip(known) {
            for (m, _) in TABS {
                seen[m as usize] |= total(m, &row.sys).is_some();
            }
            self.add(row, value(&self.view, row));
            if i + usize::from(GONE) >= ring.len() {
                let devs = pack::decode(&row.dev).map_or(Vec::new(), |d| d.1);
                self.note_devices(&devs);
                seen[Measure::Temp as usize] |= !self.warm.is_empty();
                let mine = |e: &&Entry| Some(e.id) == self.view.device;
                self.dev = devs.iter().find(mine).copied();
            }
        }
        SEEN.set(seen);
        let new = known < ring.len();
        if let Some(row) = ring.back().filter(|_| new) {
            self.sys.clone_from(&row.sys);
            self.seen = Some(row.t);
            self.now = row.t + 1;
        }
        let (from, to) = (&live.details, &mut self.details);
        to.uptime_s = from.uptime_s;
        to.cpu_mhz = from.cpu_mhz;
        to.mem_reserved_kb = from.mem_reserved_kb;
        to.mem_cached_kb = from.mem_cached_kb;
        to.page_files.clone_from(&from.page_files);
        to.disk_response_us = from.disk_response_us;
        to.gpu_power_pct = from.gpu_power_pct;
        for (to, from) in [
            (&mut to.gpu_name, &from.gpu_name),
            (&mut to.gpu_driver, &from.gpu_driver),
        ] {
            if to != from {
                to.clone_from(from);
            }
        }
        if self.dev_gen != Some(gen) {
            self.dev_gen = Some(gen);
            to.devices.clone_from(&from.devices);
        }
        self.net_off = if live.unknown.net {
            self.net_off.saturating_add(1)
        } else {
            0
        };
        if self.per_core() && !from.cores.is_empty() {
            let at = self.now;
            if self.cores.back().is_none_or(|c| c.0 != at) {
                self.cores.retain(|c| c.0 < at && c.0 > at - CORE_SECS);
                self.cores.push_back((at, from.cores.clone()));
            }
        }
        new
    }

    /// Adds a row to the points.
    fn add(&mut self, row: &Row, value: Option<f64>) {
        let mut pts = take(&mut self.pts);
        self.add_to(&mut pts, self.step, row.t, value);
        self.pts = pts;
    }

    /// Adds the value of the second `t` to `pts`, which have `step` seconds per database row, if
    /// it is in the range. They end where the second does: what was later is no longer true when
    /// the clock has moved back.
    pub fn add_to(&self, pts: &mut Vec<Pt>, step: i64, t: i64, value: Option<f64>) {
        if let Range::Fixed(from, to) = self.view.range {
            if !(from..to).contains(&t) {
                return;
            }
        }
        while pts.last().is_some_and(|p| p.n == 0 || p.t >= t) {
            pts.pop();
        }
        let Some(v) = value else { return };
        match pts.last_mut() {
            Some(p) if t - p.t < self.bucket && t <= end_of(p).saturating_add(step) => {
                let n = f64::from(p.n);
                p.avg = (p.avg * n + v) / (n + 1.0);
                p.peak = p.peak.max(v);
                p.n += 1;
            }
            _ => pts.push(Pt {
                t,
                avg: v,
                peak: v,
                n: 1,
            }),
        }
    }

    /// Cuts the points to the visible range and marks both ends of it.
    fn fit(&mut self) {
        let (from, to) = self.visible();
        self.pts.retain(|p| p.n > 0 && p.t < to && end_of(p) > from);
        if let Some(p) = self.pts.first_mut().filter(|p| p.t < from) {
            p.n = (end_of(p) - from).max(1) as u32;
            p.t = from;
        }
        let mark = |t| Pt { t, ..Pt::default() };
        self.pts.insert(0, mark(from));
        self.pts.push(mark(to));
        self.set_bucket();
        let mut pts = take(&mut self.pts);
        self.thin(&mut pts, self.step);
        self.pts = pts;
    }

    /// Joins points of the graph, or of a line over it, that are by far more than it is wide: while
    /// nothing is stored the ring fills a long range second by second.
    pub fn thin(&self, pts: &mut Vec<Pt>, step: i64) {
        if pts.len() > 2 * graph::plot_rect(self.layout.graph).w as usize {
            *pts = graph::thin(pts, self.bucket, step);
        }
    }

    /// Not more points than the graph is wide, where it has any.
    fn set_bucket(&mut self) {
        let w = graph::plot_rect(self.layout.graph).w;
        let axis = Axis::of(&self.pts, self.step, w);
        let some = self.pts.iter().any(|p| p.n > 0);
        self.bucket = axis.filter(|_| some).map_or(0, |a| a.per_px as i64);
    }

    fn note_devices(&mut self, devs: &[Entry]) {
        if devs.is_empty() {
            return; // the read failed, which says nothing about any of them
        }
        for p in &mut self.present {
            p.1 += 1;
        }
        for e in devs {
            match self.present.iter_mut().find(|p| p.0 == e.id) {
                Some(p) => p.1 = 0,
                None => self.present.push((e.id, 0)),
            }
        }
        self.present.retain(|p| p.1 < GONE);
        self.warm.clear();
        let warm = devs.iter().filter(|e| e.mask >> D_TEMP & 1 == 1);
        self.warm.extend(warm.map(|e| e.id));
    }

    /// IDs and names of the devices of the current tab.
    fn devices(&self) -> Vec<(u32, &str)> {
        let devs = self.details.devices.iter();
        let devs = devs.filter(|d| match self.view.measure {
            Measure::Disk => d.kind == DEV_DISK,
            Measure::Gpu => d.kind == DEV_GPU,
            Measure::Temp => self.warm.contains(&d.id),
            _ => false,
        });
        devs.filter(|d| self.present.iter().any(|p| p.0 == d.id))
            .map(|d| (d.id, d.name.as_str()))
            .collect()
    }

    pub(super) fn scale(&self, pts: &[Pt], measure: Measure) -> graph::Scale {
        match measure {
            Measure::Mem => graph::scale_memory(pts, self.sys.v[S_MEM_TOTAL]),
            _ => graph::scale(pts, measure),
        }
    }

    /// Value of the newest row for what the graph shows.
    fn current(&self) -> Option<u64> {
        match self.view.device {
            Some(_) => self.dev.and_then(|e| of_device(self.view.measure, &e)),
            None => total(self.view.measure, &self.sys),
        }
    }

    /// Used and total KiB for the bar of the Memory and GPU tabs.
    fn used_total(&self) -> Option<(Option<u64>, Option<u64>)> {
        let v = &self.sys.v;
        match (self.view.measure, self.view.device) {
            (Measure::Mem, _) => Some((v[S_MEM], v[S_MEM_TOTAL])),
            (Measure::Gpu, None) => Some((v[S_VRAM], v[S_VRAM_TOTAL])),
            (Measure::Gpu, Some(_)) => Some((
                self.dev.map(|e| e.v[D_VRAM]),
                self.dev.map(|e| e.v[D_VRAM_TOTAL]),
            )),
            _ => None,
        }
    }

    pub(super) fn per_core(&self) -> bool {
        self.cores_on && self.view.measure == Measure::Cpu
    }

    fn want_cores(&mut self, visible: bool) {
        let want = visible && self.per_core();
        self.shared.want_cores.store(want, Relaxed);
        let table = visible && list::table::is_on(&self.view);
        self.shared.want_procs.store(table, Relaxed);
        if !self.per_core() {
            self.cores.clear();
        }
    }

    // --- Events ---

    /// True when the screen must be redrawn.
    pub fn on_event(&mut self, ev: &Event) -> bool {
        self.stale |= match ev {
            // For the other parts, see `all`.
            Event::MouseMove { .. } => self.timebar.sliding() || self.list.dragged(),
            Event::QueryDone => false, // see there
            _ => true,
        };
        match *ev {
            Event::Tick => {
                if !take(&mut self.drawn) {
                    self.want_cores(false); // the next frame turns it on again
                }
                let before = self.now;
                // The history was cleared, or no row was taken for longer than the ring is.
                let ring = |t| lock(&self.shared.live).ring.iter().any(|r| r.t == t);
                let lost = self.seen.is_some_and(|t| !ring(t));
                let new = self.take_rows();
                let (from, to) = self.visible();
                if lost {
                    self.reload();
                    compare::forget(self);
                    timebar::load(self);
                } else if self.now < before && to.saturating_sub(from) <= 300 {
                    self.reload(); // what had slid out of the range may be in it again
                } else if new {
                    self.fit();
                }
                if new {
                    self.set_view(self.view); // the device or the tab may be gone
                }
                new | self.all(ev)
            }
            // Not `||`: the list also learns this way that one of its threads has a result.
            Event::QueryDone => {
                let found = list::on_event(self, ev);
                self.stale |= found;
                self.take_replies() | found
            }
            Event::Action(id) | Event::Context { id, .. } if part_of(id).is_some() => {
                part_of(id).is_some_and(|part| events_of(part)(self, ev))
            }
            Event::Action(a) => self.act(a),
            Event::Moment { t, measure } => {
                if measure == Measure::Procs {
                    list::table::unfold(self);
                }
                let to = t.saturating_add(300).min(self.now.max(t.saturating_add(1)));
                self.set_view(View {
                    measure,
                    range: Range::Fixed(to.saturating_sub(600), to),
                    pinned: Some(t),
                    device: None,
                })
            }
            Event::Focus(id) => {
                self.focus = id;
                let tab = id.filter(|_| take(&mut self.arrow)).and_then(tab_of);
                let opened = tab.is_some_and(|m| self.open_tab(m));
                opened | self.all(ev)
            }
            Event::Key { .. } | Event::Char(_) => {
                let has = self.focus.and_then(part_of);
                let mut parts = vec![Part::Timebar, Part::List];
                if let Some(has) = has {
                    parts.retain(|p| *p != has);
                    parts.insert(0, has);
                }
                if list::table::folded(self) {
                    parts = vec![Part::List];
                }
                let used = parts.into_iter().any(|part| events_of(part)(self, ev));
                if let Event::Key { vk, ctrl, shift } = *ev {
                    let along = [VK_LEFT, VK_RIGHT, VK_HOME, VK_END].contains(&VIRTUAL_KEY(vk));
                    self.arrow =
                        !used && !ctrl && !shift && along && self.focus.and_then(tab_of).is_some();
                }
                used
            }
            _ => self.all(ev),
        }
    }

    fn all(&mut self, ev: &Event) -> bool {
        let listed = list::on_event(self, ev);
        self.stale |= listed; // a move of the mouse can let the rows go
        let used = timebar::on_event(self, ev) | listed;
        // What these show is part of `draw`.
        let more = badges::on_event(self, ev)
            | strip::on_event(self, ev)
            | power::on_event(self, ev)
            | compare::on_event(self, ev);
        let more = more | (matches!(ev, Event::Tick) && ways::tick(self) | game::tick(self));
        self.stale |= more;
        used | more
    }

    fn act(&mut self, action: u32) -> bool {
        let view = self.view;
        match action {
            CORES => {
                let on = !self.cores_on;
                if on {
                    // It is live only, so a look at the past ends here.
                    let (range, pinned) = (LIVE, None);
                    self.set_view(View {
                        range,
                        pinned,
                        ..view
                    });
                }
                self.cores_on = on;
                self.want_cores(true);
            }
            DEVICE => self.device_menu = true,
            DETAILS => self.facts_menu = true,
            PAGE_FILE => self.commands.push(Cmd::Open(Panel::PageFile)),
            overload::END => self.commands.extend(self.overload.end()),
            overload::FULL => overload::keep_full(&self.shared),
            game::OPEN => self.commands.extend(game::open(self)),
            DEVICE_ALL..CORE => {
                let id = action - DEVICE_ALL;
                let device = (id != 0).then_some(id);
                return self.set_view(View { device, ..view });
            }
            BANNER_FIX..FIX_END => {
                let to = Panel::Setting(settings::Row::History);
                self.commands.push(Cmd::Open(to));
            }
            BANNER_CLOSE..BANNER_FIX => {
                let list = lock(&self.shared.notices);
                let these = list.iter().filter(|n| kind(n) == action - BANNER_CLOSE);
                self.closed.extend(these.cloned());
            }
            _ => return tab_of(action).is_some_and(|m| self.open_tab(m)),
        }
        true
    }

    fn open_tab(&mut self, measure: Measure) -> bool {
        self.set_view(View {
            measure,
            ..self.view
        })
    }

    /// Passes the answers that have arrived on to whoever asked. The window does the same with
    /// `on_reply`; this is for who cannot wait until it does.
    pub fn take_replies(&mut self) -> bool {
        let mine = |r: &mut (u64, Reply)| r.0 >> 56 == u64::from(Page::Monitor.owner());
        let mine: Vec<_> = lock(&self.shared.replies).extract_if(.., mine).collect();
        let mut redraw = false;
        for (id, reply) in mine {
            redraw |= self.on_reply(id, reply);
        }
        redraw
    }

    /// The answer to a request of this screen. True when the screen must be redrawn.
    pub fn on_reply(&mut self, id: u64, reply: Reply) -> bool {
        // Otherwise it was asked by a window that has been closed.
        let Some(at) = self.asked.iter().position(|a| a.0 == id) else {
            return false;
        };
        self.stale |= !self.timebar.asked_moment(id);
        let redraw = match self.asked.swap_remove(at).1 {
            Part::Timebar => timebar::on_reply(self, id, reply),
            Part::List => list::on_reply(self, id, reply),
            Part::Badges => badges::on_reply(self, id, reply),
            Part::Headline => match self.apps_asked.take_if(|a| a.0 == id) {
                Some((_, t)) => {
                    let found = match reply {
                        Reply::Moment(Some((row, apps))) => Some((row.sys, apps)),
                        _ => None,
                    };
                    self.apps_at = Some((t, found));
                    true
                }
                None => false,
            },
            Part::Strip => strip::on_reply(self, id, reply),
            Part::Power => power::on_reply(self, id, reply),
            Part::Ways => ways::on_reply(self, id, reply),
            Part::Compare => compare::on_reply(self, id, reply),
        };
        self.let_go();
        redraw
    }

    /// Kind and text of the notices that still hold and were not closed.
    fn banners(&mut self) -> Vec<(u32, String)> {
        let list = lock(&self.shared.notices);
        // One that comes back after it had ended is news again.
        self.closed.retain(|c| list.contains(c));
        let mut out: Vec<(u32, String)> = Vec::new();
        for n in list.iter().filter(|n| !self.closed.contains(n)) {
            // This one stays in the list when the source works again.
            let over = *n == Notice::SourceOff("net") && self.net_off < GONE;
            let kind = kind(n);
            if !over && out.iter().all(|b| b.0 != kind) {
                out.extend(banner_text(n).map(|text| (kind, text)));
            }
        }
        out
    }

    // --- Drawing ---

    /// Draws the screen into `r` and adds its widgets to `ui`. `draw_over` comes next.
    pub fn draw(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        self.drawn = true;
        self.hide_tabs();
        self.stale = false;
        self.want_cores(true);
        let shared = self.shared.clone();
        let top = self.overload.draw(&shared, g, ui, r, t);
        let r = rect(r.x, r.y + top, r.w, r.h - top);
        let banners = self.banners();
        let overview = timebar::overview_shown(self);
        let tabs = self.tabs(g, r.w - 2.0 * MARGIN);
        // More rows of tabs take their room from all that is below them.
        let more = (tabs.len().max(1) - 1) as f32 * TABS_STEP;
        let l = layout(r.w, r.h - more, banners.len(), overview, game::shown(self));
        let mut l = l.below_tabs(more);
        let folded = list::table::folded(self);
        if folded {
            l = list::table::without_graph(l, r.h);
        }
        let mut l = l.with(!self.per_core() && strip::has_scale(self));
        // The text under a wrong date needs a line of its own.
        let room = timebar::error_room(self).min(l.list.h);
        l.game.y += room;
        l.search.y += room;
        l.list.y += room;
        l.list.h -= room;
        let own = list::own::room(&self.view) + list::table::room(&self.view);
        let own = own.min(l.list.h);
        l.list.y += own;
        l.list.h -= own;
        self.layout = l.at(r.x, r.y);
        let l = self.layout;
        draw_banners(g, ui, l.banner, &banners, t);
        self.draw_tabs(g, ui, &tabs, t);
        let tip = match list::table::is_on(&self.view) {
            true => list::table::draw_line(self, g, ui, t),
            false => self.draw_headline(g, ui, t),
        };
        if folded {
            // The line above has it all.
        } else if self.per_core() {
            self.draw_cores(g, ui, t);
        } else {
            if self.view.measure == Measure::Power {
                power::draw_graph(self, g, l.graph, t);
            }
            self.draw_graph(g, ui, t);
            badges::draw(self, g, ui, l.graph, t);
        }
        if !folded {
            let left = timebar::draw(self, g, ui, l.time_controls, t);
            let facts = rect(
                l.details.x,
                l.details.y,
                (left - 12.0 - l.details.x).max(0.0),
                l.details.h,
            );
            self.draw_details(g, ui, facts, t);
            game::draw(self, g, ui, l.game, t);
        }
        list::draw(self, g, ui, l.list, t);
        if let Some((name, above)) = tip {
            let w = (g.text_width(&name, SMALL).ceil() + 17.0).min(l.headline.w);
            let at = rect(above.x + above.w - w, above.y + above.h + 4.0, w, 24.0);
            g.rrect(at, 6.0, Some(t.tooltip), edge(t));
            g.text(&name, at, SMALL, t.on_tooltip, Align::Center);
        }
    }

    /// Draws what lies on top.
    pub fn draw_over(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        timebar::draw_over(self, g, ui, r, t);
    }

    /// As `Screen::floats`.
    pub fn floats(&self) -> bool {
        timebar::floats(self)
    }

    /// As `Screen::over`.
    pub fn over(&self, r: Rect) -> Option<Rect> {
        timebar::over(self, r).filter(|_| !self.stale)
    }

    /// The user does not want this tab.
    fn hidden(&self, measure: Measure) -> bool {
        let key = settings::TAB_NAMES[measure as usize].0;
        self.tabs_hidden.split(',').any(|h| h == key)
    }

    /// Takes the choice of tabs. The open one gives way to the first that is left.
    fn hide_tabs(&mut self) {
        let hidden = lock(&self.shared.settings).get("tabs_hidden").cloned();
        let hidden = hidden.unwrap_or_default();
        if hidden == self.tabs_hidden {
            return;
        }
        self.tabs_hidden = hidden;
        if self.hidden(self.view.measure) {
            let left = TABS.iter().find(|(m, _)| shown(*m) && !self.hidden(*m));
            self.open_tab(left.map_or(Measure::Cpu, |t| t.0));
        }
    }

    /// The tabs in a row `w` wide: smaller where it is narrow, and on more rows where even that is
    /// not enough.
    fn tabs(&self, g: &mut Gfx, w: f32) -> Vec<Vec<Tab>> {
        // One that is hidden shows while it is open: an event can lead there.
        let open = self.view.measure;
        let all = TABS
            .iter()
            .filter(|(m, _)| *m == open || shown(*m) && !self.hidden(*m));
        let mut tabs = Vec::new();
        for pad in [12.0, 6.0, 4.0] {
            tabs = (all.clone())
                .map(|&(measure, name)| Tab::new(g, measure, lang::get(name), &self.sys, pad))
                .collect();
            if row_width(&tabs) <= w {
                return vec![tabs];
            }
        }
        let mut rows: Vec<Vec<Tab>> = vec![Vec::new()];
        for tab in tabs {
            let row = rows
                .last_mut()
                .filter(|row| row.is_empty() || row_width(row) + tab_gap(&tab) + tab.w <= w);
            match row {
                Some(row) => row.push(tab),
                None => rows.push(vec![tab]),
            }
        }
        rows
    }

    fn draw_tabs(&mut self, g: &mut Gfx, ui: &mut Ui, rows: &[Vec<Tab>], t: &Theme) {
        for (i, tabs) in rows.iter().enumerate() {
            let r = self.layout.tabs;
            let r = rect(r.x, r.y + i as f32 * TABS_STEP, r.w, r.h);
            self.draw_tab_row(g, ui, r, tabs, t);
        }
    }

    fn draw_tab_row(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, tabs: &[Tab], t: &Theme) {
        let mut x = r.x;
        for tab in tabs {
            let id = TAB + tab.measure as u32;
            let on = tab.measure == self.view.measure;
            let at = rect(x, r.y, tab.w, r.h);
            parts::tab_card(g, ui, id, at, on, t);
            let lit = on || ui.hot == Some(id);
            let ink = if lit { t.text } else { t.text_secondary };
            let name = rect(at.x + tab.pad, at.y + 4.0, at.w - 2.0 * tab.pad, 16.0);
            g.text(tab.name, name, SMALL, ink, Align::Left);
            let value = rect(name.x, at.y + 20.0, name.w, 18.0);
            g.text(&tab.value, value, VALUE, ink, Align::Left);
            ui.add(Widget {
                action: id,
                selected: on,
                value: tab_value(tab.measure, &self.sys).unwrap_or(t!("unknown").into()),
                ..Widget::new(id, Role::Tab, at, tab.name)
            });
            x += at.w + tab_gap(tab);
        }
    }

    /// True while the view shows something else than now.
    pub fn past(&self) -> bool {
        self.view.pinned.is_some() || matches!(self.view.range, Range::Fixed(..))
    }

    /// The system values and the complete app list of `t`, kept for the next frames.
    fn apps_at(&mut self, t: i64) -> Option<(&SysVals, &[Entry])> {
        if self.apps_at.as_ref().is_none_or(|a| a.0 != t) {
            let found = from_ring(self, t, true);
            match found {
                Some((row, apps)) => self.apps_at = Some((t, Some((row.sys, apps)))),
                // The ring no longer has it: ask the history, once per moment.
                None if self.past() => {
                    if self.apps_asked.is_none() {
                        let level = self.timebar.level;
                        let id = self.ask(Part::Headline, Query::Moment { level, t });
                        self.apps_asked = id.map(|id| (id, t));
                    }
                    return None;
                }
                None => self.apps_at = Some((t, None)),
            }
        }
        let (sys, apps) = self.apps_at.as_ref()?.1.as_ref()?;
        Some((sys, apps))
    }

    /// The value and the sentence of the headline.
    pub(super) fn headline(&mut self) -> (String, String) {
        let measure = self.view.measure;
        let time = |t: i64| fmt::axis_time(t, 600);
        let (value, at, when) = if let Some(p) = self.view.pinned {
            let point = point_at(&self.pts, self.step, p);
            let v = point.map(|pt| pt.avg.round() as u64);
            (v, Some(p), Some(tf!("at {time}", time = time(p))))
        } else if let Range::Fixed(from, to) = self.view.range {
            let (sum, n) = self.pts.iter().fold((0.0, 0u64), |a, p| {
                (a.0 + p.avg * f64::from(p.n), a.1 + u64::from(p.n))
            });
            let v = (n > 0).then(|| (sum / n as f64).round() as u64);
            let long = (to - from).max(601);
            let (from, to) = (fmt::axis_time(from, long), fmt::axis_time(to, long));
            let text = match v {
                Some(_) => tf!("on average from {from} to {to}", from = from, to = to),
                None => tf!("Nothing recorded from {from} to {to}", from = from, to = to),
            };
            (v, None, Some(text))
        } else {
            (self.current(), self.seen, None)
        };
        let mut top = None;
        let mut sum = None;
        // One device's use cannot be split by app, and these have no app values.
        let by_app = matches!(
            measure,
            Measure::Cpu | Measure::Mem | Measure::Disk | Measure::Gpu | Measure::Net
        );
        if let (true, None, Some(t)) = (by_app, self.view.device, at) {
            let shared = self.shared.clone();
            let found = self.apps_at(t).is_some();
            let kept = self.apps_at.as_ref().and_then(|a| a.1.as_ref());
            if let Some((sys, apps)) = kept.filter(|_| found) {
                let each = apps.iter().map(|e| (e.id, app_value(e, measure, sys.n)));
                sum = Some(each.clone().fold(0, |a: u64, e| a.saturating_add(e.1)));
                let names = lock(&shared.apps);
                let app = |id| names.meta(id).is_none_or(|m| m.path != COMPRESSED);
                let each = each.filter(|e| e.1 > 0 && app(e.0));
                let most = each.clone().max_by_key(|e| e.1);
                top = most.and_then(|(id, v)| Some((names.meta(id)?.name.clone(), v)));
                if let (Some((most, v)), true) = (most, list::hides_windows(&shared)) {
                    // They are one line in the list then, and one user here, unless one of them
                    // tells more.
                    let own = |id| {
                        let meta = names.meta(id);
                        meta.is_some_and(|m| self.list.kind_now(id, m) == AppKind::Windows)
                    };
                    let windows: u64 = each.filter(|e| own(e.0)).map(|e| e.1).sum();
                    let half = sum.unwrap_or(0).div_ceil(2);
                    if v < half && (windows >= half || windows > v && !own(most)) {
                        top = Some(("Windows".into(), windows)); // lang: no
                    }
                }
            }
        }
        let total = self.sys.v[S_MEM_TOTAL].map(|kb| fmt::bytes(kb.saturating_mul(1024)));
        let card = self.details.devices.iter().any(|d| d.kind == DEV_GPU);
        let layers = [S_E_CPU, S_E_GPU, S_E_EST, S_E_LOSS];
        let watts = match at.filter(|_| measure == Measure::Power && self.past()) {
            // Not those of now.
            Some(t) => self
                .apps_at(t)
                .map_or([None; 4], |(sys, _)| layers.map(|i| sys.v[i])),
            None => layers.map(|i| self.sys.v[i]),
        };
        let words = Words {
            measure,
            value,
            device: self.view.device.map(|id| self.device_kind(id)),
            top: top.as_ref().map(|t| (t.0.as_str(), t.1)),
            sum,
            memory: total.as_deref(),
            watts,
            card,
            when: when.as_deref(),
            moment: at.is_some(),
        };
        let text = sentence(&words);
        match value {
            Some(v) => (total_text(measure, v, &self.sys), text),
            None if at.is_none() && when.is_some() => (t!("Not known").into(), text),
            None => (text, String::new()),
        }
    }

    /// Points and step for the current measure, also while the graph shows those before.
    pub fn own_points(&self) -> &[Pt] {
        &self.pts
    }

    pub fn own_step(&self) -> i64 {
        self.step
    }

    pub fn sys_now(&self) -> &SysVals {
        &self.sys
    }

    /// Value, sentence and buttons. The buttons have their room first, then the value. Returns the
    /// whole name on the main control if that is cut there and under the pointer.
    fn draw_headline(&mut self, g: &mut Gfx, ui: &mut Ui, t: &Theme) -> Option<(String, Rect)> {
        let r = self.layout.headline;
        let (mut value, text) = self.headline();
        let ways = ways::headline(self);
        let control = self.control();
        let control = control.map(|c| (c.place(g, r, self.past()), c));
        let right = control.as_ref().map_or(r.x + r.w, |(at, _)| at.x - 8.0);
        let big = font(30, 500);
        let w = if let Some([sent, got]) = ways {
            let (sent, got) = (fmt::rate(sent), fmt::rate(got));
            // What follows stands still while the numbers change.
            let room = g.text_width(RATE, big).ceil() + 1.0;
            let mut x = r.x;
            for (i, text) in [&sent, &got].into_iter().enumerate() {
                draw_way(g, (x + 9.0, r.y + r.h / 2.0), i == 0, ways::tone(i, t));
                x += 26.0;
                let w = room.max(g.text_width(text, big).ceil() + 1.0);
                g.text(text, rect(x, r.y, w, r.h), big, t.text, Align::Left);
                x += w + 16.0;
            }
            value = tf!("Sent {sent}, received {got}", sent = sent, got = got);
            x - 16.0 - r.x
        } else {
            let w = g.text_width(&value, big).ceil() + 1.0;
            g.text(&value, rect(r.x, r.y, w, r.h), big, t.text, Align::Left);
            w
        };
        let back = if self.past() {
            timebar::return_width(g)
        } else {
            0.0
        };
        let end = if back > 0.0 || control.is_some() {
            right - back - 12.0 - r.x
        } else {
            r.w
        };
        let at = rect(
            r.x + w + 12.0,
            r.y + 4.0,
            (end - w - 12.0).max(0.0),
            r.h - 4.0,
        );
        let small = font(14, 400);
        // Two lines where one is too short for it.
        let place = match g.text_width(&text, small).ceil() > at.w {
            true => rect(at.x, r.y, at.w, r.h),
            false => at,
        };
        parts::lines(g, &text, place, small, t.text);
        let name = if text.is_empty() {
            value
        } else {
            format!("{value}. {text}")
        };
        // The list goes on showing now, which has to be said where the graph does not.
        if self.view.pinned.is_none() && matches!(self.view.range, Range::Fixed(..)) {
            let hint = t!("The list shows now. Click the graph for an earlier moment.");
            let used = g.text_width(&text, small).ceil() + 16.0;
            let at = rect(at.x + used, at.y, at.w - used, at.h);
            if g.text_width(hint, SMALL).ceil() <= at.w {
                g.text(hint, at, SMALL, t.text_secondary, Align::Left);
            }
        }
        let all = rect(r.x, r.y, end.max(0.0), r.h);
        ui.add(Widget::new(HEADLINE, Role::Text, all, name));
        if back > 0.0 {
            timebar::draw_return(g, ui, rect(right - back, r.y, back, r.h), t);
        }
        let (at, control) = control?;
        self.draw_control(g, ui, at, control, t)
    }

    fn draw_graph(&self, g: &mut Gfx, ui: &mut Ui, t: &Theme) {
        let r = self.layout.graph;
        let (pts, step, measure) = self.picture();
        if pts.iter().all(|p| p.n == 0) {
            let text = self.nothing(measure);
            g.text(&text, r, font(13, 400), t.text_secondary, Align::Center);
            ui.add(Widget::new(GRAPH, Role::Image, badges::above(r), text));
            return;
        }
        let scale = compare::scale(self, self.scale(pts, measure));
        compare::draw(self, g, r, &scale, t);
        let heat = (measure == Measure::Temp).then(|| strip::critical(self, self.view.device));
        match heat {
            Some(critical) => graph::draw_heat(g, r, pts, &scale, critical, step, t),
            None if measure == Measure::Net => {
                let last = pts.iter().rev().find(|p| p.n > 0);
                let live = matches!(self.view.range, Range::Live(_))
                    && last.is_some_and(|p| end_of(p) >= self.axis().range().1);
                ways::draw(self, g, r, pts, step, live, t);
            }
            None if strip::shown(self) => {
                graph::draw_plain(g, r, pts, &scale, measure, step, t);
            }
            None => graph::draw(g, r, pts, &scale, measure, step, t),
        }
        strip::draw(self, g, self.layout.strip, t);
        let plot = graph::plot_rect(r);
        let axis = self.axis();
        let to = axis.range().1;
        // A dot where the line is now.
        let last = pts.iter().rev().find(|p| p.n > 0);
        let last = last.filter(|_| measure != Measure::Net); // see `ways::draw`
        if let (Some(p), Range::Live(_)) = (last.filter(|p| end_of(p) >= to), self.view.range) {
            let y = plot.y + plot.h - scale.y(p.avg) * plot.h;
            let dot = rect(plot.x + plot.w - 2.5, y - 2.5, 5.0, 5.0);
            let color = heat.map_or(t.accent, |critical| graph::heat(p.avg, critical, t));
            g.rrect(dot, 2.5, Some(color), None);
        }
        ui.add(Widget {
            action: timebar::PIN,
            value: timebar::spoken(self),
            ..Widget::new(GRAPH, Role::Image, badges::above(r), self.graph_name())
        });

        let labels = self.layout.time_labels;
        let live = matches!(self.view.range, Range::Live(_));
        let wide = |text: &str| g.text_width(text, SMALL).ceil();
        for (x, w, seen, text) in place(&axis, live, wide) {
            let at = rect(plot.x + x - w / 2.0, labels.y, w, labels.h);
            let color = faded(t.text_secondary, seen);
            g.text(&text, at, SMALL, color, Align::Center);
        }
    }

    /// In place of a graph without a value.
    fn nothing(&self, measure: Measure) -> String {
        if lock(&self.shared.live).ring.is_empty() {
            return t!("Waiting for values from Windows").into();
        }
        match measure {
            Measure::Cpu => t!("No CPU values were recorded in this time"),
            Measure::Mem => t!("No memory values were recorded in this time"),
            Measure::Disk => t!("No disk values were recorded in this time"),
            Measure::Gpu => t!("No GPU values were recorded in this time"),
            Measure::Net => t!("No network values were recorded in this time"),
            Measure::Procs => t!("No process values were recorded in this time"),
            Measure::Temp => t!("No temperature values were recorded in this time"),
            Measure::Power => t!("No power values were recorded in this time"),
        }
        .into()
    }

    /// What a screen reader says for the graph.
    fn graph_name(&self) -> String {
        let measure = self.view.measure;
        let what = match measure {
            Measure::Cpu => t!("CPU use"),
            Measure::Mem => t!("Memory use"),
            Measure::Disk => t!("Disk use"),
            Measure::Gpu => t!("GPU use"),
            Measure::Net => t!("Network use"),
            Measure::Procs => t!("Processes"),
            Measure::Temp => t!("Temperature"),
            Measure::Power => t!("Power use"),
        };
        let value = self.current().map(|v| total_text(measure, v, &self.sys));
        let mut value = value.unwrap_or(t!("unknown").into());
        if let Some(temp) = strip::text(self).filter(|_| strip::shown(self)) {
            value = format!("{value}, {temp}");
        }
        match self.device_name() {
            Some(name) => tf!(
                "{what} of {name}: {value}",
                what = what,
                name = name,
                value = value
            ),
            None => format!("{what}: {value}"),
        }
    }

    pub fn device_name(&self) -> Option<&str> {
        let id = self.view.device?;
        let d = self.details.devices.iter().find(|d| d.id == id)?;
        Some(&d.name)
    }

    fn device_kind(&self, id: u32) -> &'static str {
        let d = self.details.devices.iter().find(|d| d.id == id);
        match d.map(|d| d.kind) {
            Some(DEV_DISK) => "disk",
            Some(DEV_GPU) => "graphics card", // lang: no
            _ => "device",
        }
    }

    /// One small graph per logical processor, or only its number where there is no room for one.
    fn draw_cores(&self, g: &mut Gfx, ui: &mut Ui, t: &Theme) {
        let (r, labels) = (self.layout.graph, self.layout.time_labels);
        let Some((_, latest)) = self.cores.back() else {
            let text = t!("Waiting for values from Windows");
            g.text(text, r, font(13, 400), t.text_secondary, Align::Center);
            ui.add(Widget::new(CORE, Role::Text, r, text));
            return;
        };
        let (cols, gap, (w, h)) = grid(latest.len(), r.w, r.h);
        let graphs = w >= 64.0 && h >= 36.0;
        let note = if graphs {
            tf!(
                "Use of each logical processor, last {seconds} seconds",
                seconds = CORE_SECS
            )
        } else {
            t!("Use of each logical processor in percent, from processor 0").into()
        };
        g.text(&note, labels, SMALL, t.text_secondary, Align::Center);
        let full = Scale {
            kb: None,
            top: 10_000.0,
            mid: None,
        };
        let mark = |t| Pt { t, ..Pt::default() };
        let mut pts: Vec<Pt> = Vec::with_capacity(self.cores.len() + 2);
        for (i, &v) in latest.iter().enumerate() {
            let x = r.x + (i % cols) as f32 * (w + gap);
            let y = r.y + (i / cols) as f32 * (h + gap);
            let cell = rect(x, y, w, h);
            let whole = (u32::from(v) + 50) / 100;
            g.rrect(cell, 6.0, Some(faded(t.text, 0.04)), edge(t));
            if graphs {
                let head = rect(x + 6.0, y + 2.0, w - 12.0, 16.0);
                g.text(&i.to_string(), head, SMALL, t.text_secondary, Align::Left);
                let text = format!("{whole}%");
                g.text(&text, head, font(12, 500), t.text, Align::Right);
                pts.clear();
                pts.push(mark(self.now - CORE_SECS));
                pts.extend(self.cores.iter().filter_map(|(at, c)| {
                    let v = f64::from(*c.get(i)?);
                    Some(Pt {
                        t: at - 1,
                        avg: v,
                        peak: v,
                        n: 1,
                    })
                }));
                pts.push(mark(self.now));
                // Without a scale of its own unless there is plenty of room: see `graph::draw`.
                let tall = if w < 160.0 || h >= 110.0 {
                    h - 21.0
                } else {
                    (h - 21.0).min(47.0)
                };
                let at = rect(x + 4.0, y + h - 3.0 - tall, w - 8.0, tall);
                graph::draw(g, at, &pts, &full, Measure::Cpu, 1, t);
            } else {
                let part = f32::from(v) / 10_000.0;
                let level = rect(x, y + h * (1.0 - part), w, h * part);
                g.push_clip(level);
                g.rrect(cell, 6.0, Some(faded(t.accent, 0.35)), None);
                g.pop_clip();
                let color = t.text;
                g.text(
                    &whole.to_string(),
                    cell,
                    font(12, 500),
                    color,
                    Align::Center,
                );
            }
            let name = tf!("Processor {number}", number = i);
            ui.add(Widget {
                value: format!("{whole}%"),
                ..Widget::new(CORE + i as u32, Role::Image, cell, name)
            });
        }
    }

    fn draw_details(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        let left = self.draw_button(g, ui, r, t);
        let line = rect(left, r.y, (r.x + r.w - left).max(0.0), r.h);

        let mut items = self.items();
        // The headline says it for the memory.
        let sizes = self
            .used_total()
            .filter(|_| self.view.measure != Measure::Mem);
        if let Some((used, total)) = sizes {
            let size = |kb: Option<u64>| {
                let kb = kb.map(|kb| kb.saturating_mul(1024));
                kb.map_or("\u{2013}".into(), fmt::bytes)
            };
            let item = Item {
                label: t!("Graphics memory").into(),
                value: tf!("{used} of {total}", used = size(used), total = size(total)),
                room: "",
                tone: None,
            };
            // It takes the place of the fact that names only the used part.
            items.retain(|i| i.label != item.label);
            items.insert(0, item);
        }
        // First, so that it is not pushed into the menu.
        if let Some(item) = compare::item(self, high_contrast_theme(t)) {
            items.insert(0, item);
        }
        let all: Vec<String> = items
            .iter()
            .map(|i| format!("{} {}", i.label, i.value).trim().to_string())
            .collect();
        // Three facts, and the keys of the graph's colors; the rest is in a menu.
        let mut x = line.x;
        let (mut facts, mut seen) = (0, 0);
        let more_w = 20.0;
        for item in &items {
            if item.tone.is_none() && facts == 3 {
                continue;
            }
            let label = if item.label.is_empty() {
                0.0
            } else {
                g.text_width(&item.label, SMALL).ceil() + 6.0
            };
            let room = g.text_width(item.room, FACT);
            let value = g.text_width(&item.value, FACT).max(room).ceil() + 1.0;
            let swatch = if item.tone.is_some() { 13.0 } else { 0.0 };
            // A fact is there as a whole or not at all.
            if x + swatch + label + value > line.x + line.w - more_w {
                break;
            }
            if let Some(tone) = item.tone {
                let color = match self.view.measure {
                    Measure::Net => ways::tone(tone, t),
                    _ => power::tone(tone, t),
                };
                let dot = rect(x, line.y + line.h / 2.0 - 4.0, 8.0, 8.0);
                g.rrect(dot, 2.0, Some(color), edge(t));
                x += 13.0;
            } else {
                facts += 1;
            }
            seen += 1;
            let at = rect(x, line.y, label, line.h);
            g.text(&item.label, at, SMALL, t.text_secondary, Align::Left);
            let at = rect(x + label, line.y, value, line.h);
            g.text(&item.value, at, FACT, t.text_secondary, Align::Left);
            x += label + value + 16.0;
        }
        if all.is_empty() {
            return;
        }
        let name = all.join(", ");
        if seen == items.len() {
            let at = rect(line.x, line.y, (x - line.x).min(line.w), line.h);
            ui.add(Widget::new(DETAILS, Role::Text, at, name));
            return;
        }
        let dots = rect(x.min(line.x + line.w - more_w), line.y, more_w, line.h);
        let at = rect(line.x, line.y, dots.x + dots.w - line.x, line.h);
        let heat = ui.heat(DETAILS).min(1.0);
        if heat > 0.0 {
            let ground = rect(at.x - 8.0, at.y, at.w + 12.0, at.h);
            g.rrect(ground, 8.0, Some(faded(t.text, 0.06 * heat)), edge(t));
        }
        g.text("\u{2026}", dots, VALUE, t.text_secondary, Align::Center);
        ui.add(Widget {
            action: DETAILS,
            expanded: Some(false),
            ..Widget::new(DETAILS, Role::Button, at, name)
        });
        if take(&mut self.facts_menu) {
            ui.open_menu(Menu {
                owner: DETAILS,
                anchor: at,
                items: all.into_iter().map(MenuItem::note).collect(),
            });
        }
    }

    /// What can be clicked at the left of the details line, if the tab has any of it. Returns where
    /// the rest of the line starts.
    fn draw_button(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let mut x = r.x;
        // That of the Power tab is its main control.
        let temp = self.view.measure == Measure::Temp;
        if let Some((id, text)) = power::button(self).filter(|_| temp) {
            let w = parts::plain_width(g, text).min((r.w + 8.0).max(120.0));
            let at = rect(x - 8.0, r.y, w, r.h);
            parts::plain(g, ui, id, at, text, None, text, t);
            x = at.x + w + 8.0;
        }
        if self.per_core() {
            return x;
        }
        let room = rect(x, r.y, (r.x + r.w - x).max(0.0), r.h);
        strip::draw_fact(self, g, ui, room, t)
    }

    /// Use and size of all page files together.
    fn page_file_text(&self) -> String {
        match &self.details.page_files {
            None => t!("Page file \u{2013}").into(),
            Some(files) if files.is_empty() => t!("No page file").into(),
            Some(files) => {
                let (used, size) = files
                    .iter()
                    .fold((0, 0), |a, f| (a.0 + f.used, a.1 + f.size));
                tf!(
                    "Page file {used} of {size}",
                    used = fmt::bytes(used),
                    size = fmt::bytes(size)
                )
            }
        }
    }

    /// What the user can choose or open on this tab. It is at the same place on every tab.
    fn control(&self) -> Option<Control> {
        let button = |id, text: &str, name: &str| Control {
            id,
            text: text.into(),
            name: name.into(),
            opens: false,
        };
        let measure = self.view.measure;
        let kind = match measure {
            Measure::Cpu if self.cores_on => {
                return Some(button(CORES, t!("Whole CPU"), t!("Show the whole CPU")));
            }
            Measure::Cpu => {
                return Some(button(
                    CORES,
                    t!("Per core"),
                    t!("Show each logical processor"),
                ));
            }
            Measure::Mem => {
                let text = self.page_file_text();
                let name = tf!("{text}. Open virtual memory", text = text);
                return Some(button(PAGE_FILE, &text, &name));
            }
            Measure::Power => {
                let (id, text) = power::button(self)?;
                return Some(button(id, text, text));
            }
            Measure::Net | Measure::Procs => return None,
            Measure::Disk => t!("Disk"),
            Measure::Gpu => t!("Graphics card"),
            Measure::Temp => t!("Temperature"),
        };
        // One disk or card is no choice, but one sensor besides the CPU is.
        let one = usize::from(measure != Measure::Temp);
        if self.devices().len() <= one && self.view.device.is_none() {
            return None;
        }
        let text = self
            .device_name()
            .unwrap_or(all_devices(measure))
            .to_string();
        Some(Control {
            id: DEVICE,
            name: tf!("{kind}: {text}, choose another", kind = kind, text = text),
            text,
            opens: true,
        })
    }

    /// The devices to choose from, each with its value now.
    fn device_items(&self) -> Vec<MenuItem> {
        let measure = self.view.measure;
        let now = {
            let live = lock(&self.shared.live);
            let row = live.ring.back();
            row.and_then(|r| pack::decode(&r.dev).ok())
                .map_or(Vec::new(), |d| d.1)
        };
        let text = |v: Option<u64>| v.map_or("\u{2013}".into(), |v| value_text(measure, v));
        let all = MenuItem::new(all_devices(measure), DEVICE_ALL)
            .checked(self.view.device.is_none())
            .value(text(total(measure, &self.sys)));
        let one = |(id, name): (u32, &str)| {
            let own = now.iter().find(|e| e.id == id);
            MenuItem::new(name, DEVICE_ALL + id)
                .checked(self.view.device == Some(id))
                .value(text(own.and_then(|e| of_device(measure, e))))
        };
        std::iter::once(all)
            .chain(self.devices().into_iter().map(one))
            .collect()
    }

    /// Returns the name if it is cut and under the pointer.
    fn draw_control(
        &mut self,
        g: &mut Gfx,
        ui: &mut Ui,
        at: Rect,
        control: Control,
        t: &Theme,
    ) -> Option<(String, Rect)> {
        let Control {
            id,
            text,
            name,
            opens,
        } = control;
        if !opens {
            kit::button(g, ui, id, at, &text, kit::Look::Plain, true, t);
            if let Some(widget) = ui.widgets.last_mut() {
                widget.name = name;
            }
            return None;
        }
        let shown = without_middle(g, &text, parts::LABEL, at.w - 42.0);
        kit::choice(g, ui, id, at, &shown, name, t);
        if take(&mut self.device_menu) {
            ui.open_menu(Menu {
                owner: DEVICE,
                anchor: at,
                items: self.device_items(),
            });
        } else if let Some(menu) = ui.menu.as_mut().filter(|m| m.owner == DEVICE) {
            // Its values go on. Its lines stay in place, also when a device has just gone.
            let items = self.device_items();
            if items.len() == menu.items.len() {
                menu.items = items;
            }
        }
        (shown != text && ui.hot == Some(id)).then_some((text, at))
    }

    /// The details line. What Windows never tells is left out; what is missing now is a dash.
    fn items(&self) -> Vec<Item> {
        let (v, d) = (&self.sys.v, &self.details);
        let size = |kb: u64| fmt::bytes(kb.saturating_mul(1024));
        let mut out = Vec::new();
        let mut put = |label, value: Option<String>, room| {
            let value = value.unwrap_or("\u{2013}".into());
            out.push(Item {
                label: Cow::Borrowed(label),
                value,
                room,
                tone: None,
            });
        };
        let count = |i: usize| v[i].map(|n| n.to_string());
        // Of the selected device, or of all.
        let of = |field: usize, all: usize| match self.view.device {
            Some(_) => self.dev.map(|e| e.v[field]),
            None => v[all],
        };
        match self.view.measure {
            Measure::Cpu => {
                put(t!("Processes"), count(S_PROCS), "888");
                put(t!("Threads"), count(S_THREADS), "8888");
                put(t!("Handles"), count(S_HANDLES), "88888");
                if let Some(s) = d.uptime_s {
                    put(t!("Up time"), Some(span_text(s)), "");
                }
                if let Some(mhz) = d.cpu_mhz {
                    let ghz = fmt::decimal(mhz as f64 / 1000.0, 2);
                    put(t!("Speed"), Some(format!("{ghz} GHz")), ""); // lang: no
                }
            }
            Measure::Mem => {
                put(t!("Promised to apps"), v[S_COMMIT_KB].map(size), "8.8 GB"); // lang: no
                if let Some(kb) = d.mem_cached_kb {
                    put(t!("Cached"), Some(size(kb)), "8.8 GB"); // lang: no
                }
                if let Some(kb) = d.mem_reserved_kb {
                    put(t!("Hardware reserved"), Some(size(kb)), "");
                }
            }
            Measure::Disk => {
                put(t!("Read"), of(D_DISK_R, S_DISK_R).map(fmt::rate), RATE);
                put(t!("Write"), of(D_DISK_W, S_DISK_W).map(fmt::rate), RATE);
                put(t!("Active"), of(D_DISK_ACT, S_DISK_ACT).map(fmt::pct), PCT);
                // Known only for the slowest disk.
                if self.view.device.is_none() {
                    let ms = |us: u64| format!("{} ms", fmt::decimal(us as f64 / 1000.0, 1)); // lang: no
                    put(t!("Response"), d.disk_response_us.map(ms), "88.8 ms"); // lang: no
                }
            }
            Measure::Gpu => {
                // The driver is known only for the first adapter.
                let many = self.devices().len() > 1;
                let name = self
                    .device_name()
                    .or(d.gpu_name.as_deref().filter(|_| !many));
                if let Some(name) = name {
                    // A chosen one is named by the button that chose it.
                    if self.view.device.is_none() {
                        put("", Some(name.to_string()), "");
                    }
                    if let Some(driver) = d
                        .gpu_driver
                        .clone()
                        .filter(|_| Some(name) == d.gpu_name.as_deref())
                    {
                        put(t!("Driver"), Some(driver), "");
                    }
                } else {
                    put(
                        t!("Busiest of"),
                        many.then(|| tf!("{n} GPUs", n = self.devices().len())),
                        "",
                    );
                }
            }
            // The values are in the line above the graph, so this is only the key of its lines.
            Measure::Net => {
                let all = ways::NAMES.into_iter().enumerate();
                return all
                    .map(|(i, name)| Item {
                        label: lang::get(name).into(),
                        value: String::new(),
                        room: "",
                        tone: Some(i),
                    })
                    .collect();
            }
            Measure::Procs => {}
            Measure::Temp | Measure::Power => return power::items(self),
        }
        out
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.shared.want_cores.store(false, Relaxed);
        self.shared.want_procs.store(false, Relaxed);
    }
}

/// One entry of the details line.
pub struct Item {
    pub label: Cow<'static, str>,
    pub value: String,
    /// A long value of this kind: its width is kept free, so what follows stays in place.
    pub room: &'static str,
    /// The layer of the Power graph, or the line of the Net graph, that this is the key of: see
    /// `tone` of both.
    pub tone: Option<usize>,
}

/// The main control of a tab: a button, or with `opens` the choice from a menu.
struct Control {
    id: u32,
    text: String,
    /// For the screen reader.
    name: String,
    opens: bool,
}

impl Control {
    /// At the right end of the headline `r`. A long name of a device leaves room for the headline,
    /// and in the `past` for "Return to live" too.
    fn place(&self, g: &mut Gfx, r: Rect, past: bool) -> Rect {
        let w = if self.opens {
            let part = if past { 0.3 } else { 0.45 };
            let most = (r.w * part).clamp(150.0, 320.0);
            kit::choice_width(g, &self.text).min(most)
        } else {
            kit::button_width(g, &self.text)
        };
        let w = w.min(r.w);
        rect(r.x + r.w - w, r.y + (r.h - CONTROL_H) / 2.0, w, CONTROL_H)
    }
}

/// What the graph is about while no device is chosen.
fn all_devices(measure: Measure) -> &'static str {
    match measure {
        Measure::Temp => "CPU",
        Measure::Disk => t!("All disks"),
        _ => t!("All GPUs"),
    }
}

/// Height of the buttons beside the headline.
pub const CONTROL_H: f32 = 32.0;

/// `text`, at most `w` wide. Its middle goes when it is longer, because names of disks often
/// differ only at the end.
pub(super) fn without_middle(g: &mut Gfx, text: &str, font: Font, w: f32) -> String {
    if g.text_width(text, font).ceil() <= w {
        return text.into();
    }
    let all: Vec<char> = text.chars().collect();
    let with = |n: usize| {
        let tail = n * 2 / 5;
        let head = n - tail;
        let head: String = all[..head].iter().collect();
        let tail: String = all[all.len() - tail..].iter().collect();
        format!("{}\u{2026}{}", head.trim_end(), tail.trim_start())
    };
    let sizes: Vec<usize> = (1..all.len()).collect();
    let n = sizes.partition_point(|n| g.text_width(&with(*n), font).ceil() <= w);
    with(n)
}

/// A tab of one frame: the name above the value.
struct Tab {
    measure: Measure,
    name: &'static str,
    value: String,
    w: f32,
    pad: f32,
}

const RATE: &str = "888 MB/s"; // lang: no
const PCT: &str = "88.8%";
const SMALL: Font = font(12, 400);
const FACT: Font = font(12, 500);
const VALUE: Font = font(13, 500);

impl Tab {
    /// `pad` is less than 12 in windows too narrow for the normal size.
    fn new(g: &mut Gfx, measure: Measure, name: &'static str, sys: &SysVals, pad: f32) -> Tab {
        let compact = pad < 12.0;
        let percent = matches!(measure, Measure::Cpu | Measure::Gpu);
        let value = match total(measure, sys) {
            Some(v) if percent && compact => format!("{}%", (v + 50) / 100),
            Some(v) => total_text(measure, v, sys),
            None => "\u{2013}".into(),
        };
        // Room for a long value, so that the other tabs stay in place while it changes.
        let room = match measure {
            _ if percent && compact => "88%",
            _ if percent => PCT,
            Measure::Procs => "888",
            Measure::Mem => "888 GB", // lang: no
            Measure::Temp => "88 \u{b0}C",
            Measure::Power => "~88.8 W",
            _ => RATE,
        };
        let value_w = g.text_width(&value, VALUE).max(g.text_width(room, VALUE));
        let w = value_w.max(g.text_width(name, SMALL)).ceil() + 1.0 + 2.0 * pad;
        Tab {
            measure,
            name,
            value,
            w,
            pad,
        }
    }
}

/// The space behind it.
fn tab_gap(tab: &Tab) -> f32 {
    parts::TAB_GAP.min(tab.pad)
}

fn row_width(tabs: &[Tab]) -> f32 {
    let all: f32 = tabs.iter().map(|t| t.w + tab_gap(t)).sum();
    all - tabs.last().map_or(0.0, tab_gap)
}

/// What the sentence of the headline is made of. `None` is unknown.
struct Words<'a> {
    measure: Measure,
    /// Of the whole PC or the chosen device, in the unit of the graph.
    value: Option<u64>,
    /// The kind of the chosen device. Which one it is stands in the button beside the sentence.
    device: Option<&'static str>,
    /// The app that uses most, and all apps together, in the unit of the list.
    top: Option<(&'a str, u64)>,
    sum: Option<u64>,
    /// Installed memory.
    memory: Option<&'a str>,
    /// CPU, graphics card, other parts and power supply loss in 0.1 W.
    watts: [Option<u64>; 4],
    card: bool,
    /// "at 14:32" or "on average from ..." in the past.
    when: Option<&'a str>,
    /// `when` is one moment.
    moment: bool,
}

/// One sentence that says what matters. An app is named only when it clearly is the reason.
fn sentence(w: &Words) -> String {
    let past = w.when.is_some();
    // No single moment, so no app can be named.
    if let Some(when) = w.when.filter(|_| !w.moment) {
        return when.into();
    }
    let text = what(w, past);
    match w.when {
        Some(when) => format!("{text} {when}"),
        None => text,
    }
}

/// From here on a use of the whole PC is worth a word about who uses it.
pub fn worth(measure: Measure) -> u64 {
    match measure {
        Measure::Disk => 5 << 20,
        Measure::Net => 500 << 10,
        _ => 1500,
    }
}

fn what(w: &Words, past: bool) -> String {
    let Some(value) = w.value else {
        return t!("Not known").into();
    };
    if let Some(device) = w.device {
        return match device {
            "disk" => t!("on this disk"),
            "graphics card" => t!("on this graphics card"), // lang: no
            _ => t!("on this device"),
        }
        .into();
    }
    let nothing = || t!("Nothing unusual").to_string();
    match w.measure {
        Measure::Mem => match (w.memory, w.top) {
            (Some(m), Some((name, _))) if past => {
                tf!("of {memory}, {name} held the most", memory = m, name = name)
            }
            (Some(m), Some((name, _))) => {
                tf!(
                    "of {memory}, {name} holds the most",
                    memory = m,
                    name = name
                )
            }
            (Some(m), None) => tf!("of {memory}, the largest app is not known", memory = m),
            (None, Some((name, _))) if past => tf!("{name} held the most", name = name),
            (None, Some((name, _))) => tf!("{name} holds the most", name = name),
            (None, None) => t!("the largest app is not known").into(),
        },
        Measure::Cpu | Measure::Gpu | Measure::Disk | Measure::Net => {
            if value < worth(w.measure) {
                return nothing();
            }
            let Some(sum) = w.sum else {
                return t!("Use by app is not known").into();
            };
            match w.top {
                Some((name, v)) if v >= sum.div_ceil(2) => match past {
                    true => tf!("{name} used most of it", name = name),
                    false => tf!("{name} uses most of it", name = name),
                },
                // Something is going on, so "Nothing unusual" would not be true.
                Some((name, _)) if past => {
                    tf!("Several apps used it, {name} the most", name = name)
                }
                Some((name, _)) => tf!("Several apps use it, {name} the most", name = name),
                None => nothing(),
            }
        }
        Measure::Temp if value >= 900 => t!("Very hot").into(),
        Measure::Procs | Measure::Temp => nothing(),
        Measure::Power => {
            let [cpu, gpu, parts, loss] = w.watts;
            // Unknown is not zero: without one part nobody knows which takes most.
            let (Some(cpu), Some(parts), Some(loss)) = (cpu, parts, loss) else {
                return t!("Which part takes most is not known").into();
            };
            if gpu.is_none() && w.card {
                return t!("Which part takes most is not known").into();
            }
            let all = [
                (t!("The processor"), cpu),
                (t!("The graphics card"), gpu.unwrap_or(0)),
                (t!("The other parts"), parts),
                (t!("The power supply"), loss),
            ];
            let sum: u64 = all.iter().map(|p| p.1).sum();
            let most = all.iter().max_by_key(|p| p.1).filter(|p| p.1 > 0);
            match most {
                Some((name, v)) if *v >= sum.div_ceil(2) => match past {
                    true => tf!("{name} took most of it", name = name),
                    false => tf!("{name} takes most of it", name = name),
                },
                _ => nothing(),
            }
        }
    }
}

/// Where the seconds that `p` stands for end.
fn end_of(p: &Pt) -> i64 {
    p.t.saturating_add(i64::from(p.n))
}

/// The part that has this widget ID or action. `None` for those of this file.
fn part_of(id: u32) -> Option<Part> {
    let list = [LIST_IDS, LIST_ROWS, LIST_PROCS, TWISTS];
    match id {
        // Its number is among those of the time bar, whose menu it is in.
        compare::MENU => Some(Part::Compare),
        _ if id == SEARCH_ID || list.iter().any(|ids| ids.contains(&id)) => Some(Part::List),
        _ if TIMEBAR_IDS.contains(&id) => Some(Part::Timebar),
        _ if BADGE_IDS.contains(&id) => Some(Part::Badges),
        _ if STRIP_IDS.contains(&id) => Some(Part::Strip),
        _ if POWER_IDS.contains(&id) => Some(Part::Power),
        _ => None,
    }
}

fn events_of(part: Part) -> fn(&mut Monitor, &Event) -> bool {
    match part {
        Part::Timebar => timebar::on_event,
        Part::List => list::on_event,
        Part::Badges => badges::on_event,
        Part::Strip => strip::on_event,
        Part::Power => power::on_event,
        Part::Compare => compare::on_event,
        Part::Ways | Part::Headline => |_, _| false,
    }
}

fn tab_of(id: u32) -> Option<Measure> {
    let tabs = TABS.iter().map(|t| t.0);
    tabs.into_iter().find(|m| TAB + *m as u32 == id)
}

/// True once the measure has had a value in this run. CPU is always there: it is what the others
/// give way to. So are the processes, which a new window opens with.
pub fn shown(measure: Measure) -> bool {
    matches!(measure, Measure::Cpu | Measure::Procs) || SEEN.get()[measure as usize]
}

/// Value of the whole PC in the unit of the graph. `None` is unknown.
fn total(measure: Measure, sys: &SysVals) -> Option<u64> {
    let v = |i: usize| sys.v[i];
    match measure {
        Measure::Cpu => v(S_CPU),
        Measure::Mem => {
            let total = v(S_MEM_TOTAL).filter(|t| *t > 0)?;
            Some(v(S_MEM)?.saturating_mul(10_000) / total)
        }
        Measure::Disk => Some(v(S_DISK_R)?.saturating_add(v(S_DISK_W)?)),
        Measure::Gpu => v(S_GPU),
        Measure::Net => Some(v(S_NET_RX)?.saturating_add(v(S_NET_TX)?)),
        Measure::Procs => v(S_PROCS),
        Measure::Temp => v(S_CPU_TEMP),
        Measure::Power => {
            let known = [S_E_GPU, S_E_EST, S_E_LOSS].into_iter().filter_map(v);
            Some(known.fold(v(S_E_CPU)?, u64::saturating_add))
        }
    }
}

/// The same for one device of the packed `dev` list.
fn of_device(measure: Measure, e: &Entry) -> Option<u64> {
    match measure {
        Measure::Disk => Some(e.v[D_DISK_R].saturating_add(e.v[D_DISK_W])),
        Measure::Temp => (e.mask >> D_TEMP & 1 == 1).then_some(e.v[D_TEMP]),
        _ => Some(e.v[D_GPU]),
    }
}

/// What `row` adds to the graph of `view`.
pub fn value(view: &View, row: &Row) -> Option<f64> {
    let v = match view.device {
        None => total(view.measure, &row.sys)?,
        Some(id) => {
            let (_, devs) = pack::decode(&row.dev).ok()?;
            of_device(view.measure, devs.iter().find(|e| e.id == id)?)?
        }
    };
    Some(v as f64)
}

/// `value_text`, but memory in use as a size: of what the PC of `sys` has.
pub fn total_text(measure: Measure, v: u64, sys: &SysVals) -> String {
    match sys.v[S_MEM_TOTAL] {
        Some(kb) if measure == Measure::Mem && kb > 0 => graph::size_text(v as f64, kb),
        _ => value_text(measure, v),
    }
}

pub fn value_text(measure: Measure, v: u64) -> String {
    match measure {
        Measure::Cpu | Measure::Mem | Measure::Gpu => fmt::pct(v),
        Measure::Disk | Measure::Net => fmt::rate(v),
        Measure::Procs => v.to_string(),
        Measure::Temp => fmt::temp(v),
        // Some parts are estimates, so the sum is one too.
        Measure::Power => format!("~{}", fmt::watts(v)),
    }
}

/// Text on a tab. `None` when the value is unknown; a tab that never had one is hidden.
pub fn tab_value(measure: Measure, sys: &SysVals) -> Option<String> {
    total(measure, sys).map(|v| total_text(measure, v, sys))
}

/// An arrow up for what is sent, or down for what is received, around `at`.
fn draw_way(g: &mut Gfx, at: (f32, f32), up: bool, color: Color) {
    let dir = if up { -1.0 } else { 1.0 };
    let p = |x: f32, y: f32| (at.0 + x, at.1 + y * dir);
    g.line(p(0.0, -9.0), p(0.0, 8.0), color, 2.5, false);
    g.polyline(&[p(-7.0, 2.0), p(0.0, 9.0), p(7.0, 2.0)], color, 2.5);
}

/// Up time: the two largest units.
pub(crate) fn span_text(secs: u64) -> String {
    let (d, h, m) = (secs / 86_400, secs / 3600 % 24, secs / 60 % 60);
    match (d, h) {
        (0, 0) => tf!("{m} min", m = m),
        (0, _) => tf!("{h} h {m} min", h = h, m = m),
        _ => tf!("{d} d {h} h", d = d, h = h),
    }
}

// --- Banners ---

/// A row of tabs and the space to the next one.
const TABS_STEP: f32 = 48.0;
const BANNER_H: f32 = 32.0;
const BANNER_STEP: f32 = 38.0;

/// Stable number of a kind of notice, below 16.
fn kind(n: &Notice) -> u32 {
    match n {
        Notice::DbRecovered(_) => 0,
        Notice::DbTooNew(_) => 1,
        Notice::FolderRefused(_) => 2,
        Notice::DbOff => 3,
        Notice::RowsDropped => 4,
        Notice::DiskLow => 5,
        Notice::DiskOk => 6,
        Notice::SourceOff("net") => 7,
        Notice::SourceOff(_) => 8,
        Notice::HotkeyTaken => 9,
        Notice::Say { .. } => 10,
        Notice::FolderMissing(_) => 11,
        Notice::FolderRights(_) => 12,
        Notice::Flags(_) => 13,
        Notice::AiAsks(_) => 14,
        Notice::Alert(_) => 15,
    }
}

/// One line for a notice that stands. `None` for one that only ends another.
fn banner_text(n: &Notice) -> Option<String> {
    let text = match n {
        Notice::DbRecovered(kept) => {
            let name = kept.file_name().unwrap_or_default().to_string_lossy();
            return Some(tf!(
                "A new history was started. The damaged file is kept as {name}",
                name = name
            ));
        }
        Notice::FolderRefused(dir) => {
            return Some(tf!(
                "History is off: this folder is not safe to use: {folder}",
                folder = dir.display()
            ));
        }
        Notice::FolderMissing(dir) => {
            return Some(tf!(
                "History is off: its folder cannot be found: {folder}",
                folder = dir.display()
            ));
        }
        Notice::FolderRights(_) => t!("History is off: other programs were let into its folder"),
        Notice::DbTooNew(_) => t!("History is off: it was made by a newer version of Task Control"),
        Notice::DbOff => t!("History is off: its file could not be opened"),
        Notice::RowsDropped => t!("Some history is lost: its file could not be written"),
        Notice::DiskLow => t!("History is paused: the disk is almost full"),
        Notice::DiskOk
        | Notice::Say { .. }
        | Notice::Flags(_)
        | Notice::AiAsks(_)
        | Notice::Alert(_) => return None,
        Notice::SourceOff("net") => {
            t!("Network use per app is missing: Windows does not give it now")
        }
        Notice::SourceOff(_) => t!("Some values are missing: Windows does not give them now"),
        Notice::HotkeyTaken => t!("Win+Ctrl+A does not work: another program uses it"),
    };
    Some(text.into())
}

fn draw_banners(g: &mut Gfx, ui: &mut Ui, r: Rect, all: &[(u32, String)], t: &Theme) {
    let fit = (r.h / BANNER_STEP).round() as usize;
    for (i, (kind, text)) in all.iter().take(fit).enumerate() {
        let row = rect(r.x, r.y + i as f32 * BANNER_STEP, r.w, BANNER_H);
        g.rrect(row, 8.0, Some(t.unread_row), edge(t));
        let icon = rect(row.x + 10.0, row.y + 8.0, 16.0, 16.0);
        g.icon("info_circle", icon, t.text);
        let id = BANNER_CLOSE + kind;
        let close = rect(row.x + row.w - 30.0, row.y + 2.0, 28.0, 28.0);
        let heat = ui.heat(id).min(1.0);
        if heat > 0.0 {
            g.rrect(close, 14.0, Some(faded(t.text, 0.10 * heat)), edge(t));
        }
        let icon = rect(close.x + 7.0, close.y + 7.0, 14.0, 14.0);
        g.icon("close", icon, t.text);
        let mut end = close.x - 8.0;
        let more = all.len() - fit.min(all.len());
        if more > 0 && i + 1 == fit {
            let more = tf!("{more} more", more = more);
            let w = g.text_width(&more, SMALL).ceil() + 1.0;
            end -= w;
            let at = rect(end, row.y, w, row.h);
            g.text(&more, at, SMALL, t.text_secondary, Align::Left);
            end -= 8.0;
        }
        // The three that say that the data folder is not used.
        if [2, 11, 12].contains(kind) {
            let w = kit::button_width(g, t!("Settings"));
            end -= w;
            let at = rect(end, row.y + 2.0, w, 28.0);
            let id = BANNER_FIX + kind;
            kit::button(g, ui, id, at, t!("Settings"), kit::Look::Plain, true, t);
            if let Some(w) = ui.widgets.last_mut() {
                w.name = t!("Open Settings to repair the history").into();
            }
            end -= 12.0;
        }
        // Two lines keep clear of the edges.
        let at = rect(row.x + 34.0, row.y + 2.0, end - row.x - 34.0, row.h - 4.0);
        parts::lines(g, text, at, font(13, 400), t.text);
        ui.add(Widget::new(BANNER + kind, Role::Text, at, text.clone()));
        ui.add(Widget {
            action: id,
            ..Widget::new(id, Role::Button, close, tf!("Close: {text}", text = text))
        });
    }
}

// --- Layout ---

impl Layout {
    /// Makes room for the scale of the temperature. The graph gives it up.
    fn with(mut self, scale: bool) -> Layout {
        const WIDE: f32 = 44.0;
        let g = &mut self.graph;
        if scale {
            self.strip = rect(g.x, g.y, WIDE, g.h);
            g.x += WIDE;
            g.w = (g.w - WIDE).max(0.0);
        }
        self
    }

    /// Everything below the tabs `y` further down.
    fn below_tabs(mut self, y: f32) -> Layout {
        for r in [
            &mut self.headline,
            &mut self.graph,
            &mut self.time_labels,
            &mut self.details,
            &mut self.time_controls,
            &mut self.overview,
            &mut self.game,
            &mut self.search,
            &mut self.list,
            &mut self.strip,
        ] {
            r.y += y;
        }
        self
    }

    fn at(mut self, x: f32, y: f32) -> Layout {
        for r in [
            &mut self.banner,
            &mut self.tabs,
            &mut self.headline,
            &mut self.graph,
            &mut self.time_labels,
            &mut self.details,
            &mut self.time_controls,
            &mut self.overview,
            &mut self.game,
            &mut self.search,
            &mut self.list,
            &mut self.strip,
        ] {
            r.x += x;
            r.y += y;
        }
        self
    }
}

/// `w` and `h` are the content area in DIPs. `banners` is how many there are to show, `game` whether
/// one is played.
///
/// From the top: tabs, headline, graph, the line of facts and ranges, the overview strip if there
/// is one, the game, search and list. The graph and the list share the rest; in a very low window the
/// graph shrinks no more and the list keeps two rows. The game has its room from the list, so that the
/// graph stays as it is when one begins.
pub fn layout(w: f32, h: f32, banners: usize, overview: bool, game: bool) -> Layout {
    /// From the banners to the graph.
    const TOP: f32 = 100.0;
    /// From the graph to the list, without the overview strip.
    const BELOW: f32 = 100.0;
    const OVERVIEW: f32 = 39.0;
    const GRAPH_MIN: f32 = 100.0;
    let strip = if overview { OVERVIEW } else { 0.0 };
    let rest = TOP + BELOW + strip;
    let game = if game { game::STEP } else { 0.0 };
    let rows = 2.0 * list::ROW_H;
    let room = ((h - rest - game - GRAPH_MIN - rows) / BANNER_STEP).max(1.0);
    let banner = banners.min(room as usize).min(4) as f32 * BANNER_STEP;
    // The list answers what to do, so it has the larger part.
    let most = (h - banner - rest - game - rows).clamp(GRAPH_MIN, 420.0);
    let graph = ((h - banner - rest) * 0.4).clamp(GRAPH_MIN, most).round();
    let wide = (w - 2.0 * MARGIN).max(0.0);
    let row = |y: f32, h: f32| rect(MARGIN, y, wide, h);
    let top = banner + TOP;
    let below = top + graph;
    let line = row(below + 22.0, 28.0);
    let own = below + 58.0 + strip;
    let search = own + game;
    let list = below + BELOW + strip + game;
    Layout {
        banner: row(8.0, banner),
        tabs: row(banner + 8.0, 42.0),
        headline: row(banner + 56.0, 40.0),
        graph: row(top, graph),
        time_labels: row(below, 18.0),
        details: line,
        time_controls: line,
        overview: if overview {
            row(below + 56.0, 32.0)
        } else {
            Rect::default()
        },
        game: row(own, (game - parts::GAP).max(0.0)),
        search: row(search, parts::SEARCH_H),
        list: row(list, (h - list).max(0.0)),
        strip: Rect::default(),
    }
}

/// Columns, gap and size of the cells for `n` processors in `w` by `h`: as large as they can be
/// at a good shape, with few places left empty.
fn grid(n: usize, w: f32, h: f32) -> (usize, f32, (f32, f32)) {
    let n = n.max(1);
    let (gap, shape) = if n > 32 { (2.0, 1.7) } else { (4.0, 2.2) };
    let cell = |cols: usize| {
        let rows = n.div_ceil(cols);
        ((w + gap) / cols as f32 - gap, (h + gap) / rows as f32 - gap)
    };
    let score = |cols: usize| {
        let (cw, ch) = cell(cols);
        (cw / shape).min(ch) * n as f32 / (cols * n.div_ceil(cols)) as f32
    };
    let cols = (1..=n).max_by(|a, b| score(*a).total_cmp(&score(*b)));
    let cols = cols.unwrap_or(1);
    (cols, gap, cell(cols))
}

// --- Time labels ---

/// Room for one label in DIPs.
const LABEL_W: f32 = 92.0;
const DAY: i64 = 86_400;

/// The labels that have room under a graph: middle, width, how much of it is seen, and text.
fn place(
    axis: &Axis,
    live: bool,
    mut wide: impl FnMut(&str) -> f32,
) -> Vec<(f32, f32, f32, String)> {
    let mut out = Vec::new();
    let (mut end, mut owed) = (f32::MIN, false);
    for (t, mut text, dated) in labels_of(axis) {
        if owed {
            text = fmt::axis_time(t, 2 * DAY); // the label with the date had no room
        }
        let x = axis.x(t) as f32;
        let w = wide(&text) + 2.0;
        let left = x - w / 2.0;
        // Gone before it is left of the graph. A new one comes with its time, not before.
        let come = if live {
            (axis.width() as f32 - x) / 12.0
        } else {
            1.0
        };
        let seen = (left / 24.0).min(come).min(1.0);
        let fits = seen > 0.0 && left >= end + 8.0;
        owed = !fits && (owed || dated);
        if fits {
            end = left + w;
            out.push((x, w, seen, text));
        }
    }
    out
}

/// Times and texts under a graph, none of them in a break, and whether a text says the date that
/// the ones after it leave out. After a break it is said again.
fn labels_of(axis: &Axis) -> Vec<(i64, String, bool)> {
    let (from, to) = axis.range();
    let whole = to.saturating_sub(from);
    let parts = axis.parts().iter().filter(|p| !p.empty);
    let secs: i64 = parts
        .clone()
        .map(|p| p.to.saturating_sub(p.from))
        .fold(0, i64::saturating_add);
    let wide: f64 = parts.clone().map(|p| p.right - p.left).sum();
    let step = step_for(secs, wide as f32);
    let day = |t: i64| fmt::axis_time(t, i64::MAX);
    let mut out = Vec::new();
    let mut before = None;
    for p in parts {
        let len = p.to.saturating_sub(p.from);
        // Within a day the time is enough, once the date was said.
        let short = secs < whole && len <= DAY;
        let all = ticks(p.from, p.to, step, if short { len } else { whole });
        let other = before.map_or(whole > DAY, |b| b != day(p.from));
        let dated = short && other && step < DAY;
        before = Some(day(p.to));
        out.extend(all.into_iter().enumerate().map(|(i, (t, text))| {
            let dated = dated && i == 0;
            let text = if dated {
                fmt::axis_time(t, 2 * DAY)
            } else {
                text
            };
            (t, text, dated)
        }));
    }
    out
}

/// Seconds between two labels, for `span` seconds on `w` DIPs.
fn step_for(span: i64, w: f32) -> i64 {
    const STEPS: [i64; 27] = [
        1,
        2,
        5,
        10,
        15,
        30,
        60,
        120,
        300,
        600,
        900,
        1800,
        3600,
        7200,
        10_800,
        21_600,
        43_200,
        DAY,
        2 * DAY,
        5 * DAY,
        10 * DAY,
        30 * DAY,
        60 * DAY,
        120 * DAY,
        240 * DAY,
        365 * DAY,
        730 * DAY,
    ];
    let span = span.clamp(1, 1 << 38);
    let most = (w / LABEL_W).max(1.0) as i64;
    let fits = |step: &i64| step * most >= span;
    STEPS.into_iter().find(fits).unwrap_or(span / most + 1)
}

/// Round local times between `from` and `to`, `step` seconds apart, and their texts where `whole`
/// seconds are shown.
fn ticks(from: i64, to: i64, step: i64, whole: i64) -> Vec<(i64, String)> {
    // Up to the year 10680; Windows' calendar goes further, and the database does not.
    let (from, end) = (from.clamp(0, 1 << 38), to.clamp(0, 1 << 38));
    let span = whole.max(1);
    // Minutes without seconds, days without a time.
    let shown = if step >= DAY {
        span.max(31 * DAY)
    } else if step >= 60 {
        // A month with few recorded hours has labels hours apart.
        span.clamp(601, 30 * DAY)
    } else {
        span.min(600)
    };
    let mut out = Vec::new();
    let mut put = |t: i64| {
        if (from..end).contains(&t) {
            out.push((t, fmt::axis_time(t, shown)));
        }
    };
    let clock = |day: &str, hour: i64| fmt::parse_local(&format!("{day} {hour:02}:00"));
    let date = |t: i64| fmt::axis_time(t, i64::MAX);
    if step < 3600 {
        // Whole steps of local time: some zones are not whole hours from UTC.
        let base = clock(&date(from), 0).unwrap_or(0);
        let mut t = from - (from - base).rem_euclid(step);
        while t < end {
            put(t);
            t += step;
        }
        return out;
    }
    // By the calendar, because a day with a clock change is not 24 hours long.
    let days = (step / DAY).max(1);
    let mut day = from.div_euclid(DAY) - 1;
    day -= day.rem_euclid(days);
    while day.saturating_mul(DAY) <= end.saturating_add(DAY) {
        // At 10:00 UTC no zone with clock changes is close to midnight, so no day is missed.
        let name = date(day * DAY + 36_000);
        for hour in (0..24).step_by((step.min(DAY) / 3600) as usize) {
            // The hour that is skipped when clocks go forward has no label.
            if let Some(t) = clock(&name, hour) {
                put(t);
            }
        }
        day += days;
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::{FILETIME, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::System::Threading::{GetCurrentThread, GetCurrentThreadId, GetThreadTimes};
    use windows::Win32::UI::HiDpi::{
        SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    use windows::Win32::UI::WindowsAndMessaging::*;

    use super::*;
    use crate::recorder::DeviceInfo;
    use crate::ui::gfx::testutil::*;
    use crate::ui::theme::{resolve, Accent, Color, Mode};
    use crate::ui::window;

    pub(crate) const T0: i64 = 1_800_000_000;
    const GB: u64 = 1024 * 1024; // in KiB

    fn device(id: u32, kind: u8, name: &str) -> DeviceInfo {
        DeviceInfo {
            id,
            kind,
            key: name.into(),
            name: name.into(),
        }
    }

    pub(crate) fn entry(id: u32, fields: &[(usize, u64)]) -> Entry {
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

    /// A row with every value known, and two disks (1 and 2) and two GPUs (3 and 4).
    pub(crate) fn row(t: i64, cpu: u64) -> Row {
        let mut sys = SysVals {
            n: 1,
            ..SysVals::default()
        };
        for (i, v) in [
            (S_CPU, cpu),
            (S_MEM, 16 * GB),
            (S_MEM_TOTAL, 32 * GB),
            (S_COMMIT_KB, 21 * GB),
            (S_DISK_R, 3000),
            (S_DISK_W, 1000),
            (S_DISK_ACT, 1200),
            (S_GPU, 2500),
            (S_VRAM, 6 * GB),
            (S_VRAM_TOTAL, 24 * GB),
            (S_NET_RX, 30_000),
            (S_NET_TX, 7_000),
            (S_PROCS, 312),
            (S_THREADS, 5214),
            (S_HANDLES, 162_331),
        ] {
            sys.v[i] = Some(v);
        }
        let devs = [
            entry(1, &[(D_DISK_R, 2000), (D_DISK_W, 1000), (D_DISK_ACT, 1200)]),
            entry(2, &[(D_DISK_R, 1000)]),
            entry(
                3,
                &[(D_GPU, 2500), (D_VRAM, 5 * GB), (D_VRAM_TOTAL, 23 * GB)],
            ),
            entry(4, &[(D_GPU, 100), (D_VRAM, GB), (D_VRAM_TOTAL, GB)]),
        ];
        Row {
            t,
            sys,
            dev: pack::encode(&devs, true),
            apps: Vec::new(),
            by_dev: Vec::new(),
        }
    }

    fn unknown(t: i64) -> Row {
        Row {
            t,
            sys: SysVals {
                n: 1,
                ..SysVals::default()
            },
            dev: pack::encode(&[], true),
            apps: Vec::new(),
            by_dev: Vec::new(),
        }
    }

    pub(crate) fn push(shared: &Shared, row: Row) {
        let ring = &mut lock(&shared.live).ring;
        ring.push_back(row);
        if ring.len() > 330 {
            ring.pop_front();
        }
    }

    /// The state behind a screen, with devices and these rows. Nothing has been seen yet.
    pub(crate) fn shared(rows: impl IntoIterator<Item = Row>) -> Arc<Shared> {
        SEEN.set([false; 8]);
        let shared = Shared::new(None);
        lock(&shared.live).details = Details {
            uptime_s: Some(3 * 86_400 + 4 * 3600 + 5),
            cpu_mhz: Some(4200),
            mem_reserved_kb: Some(300 * 1024),
            mem_cached_kb: Some(9 * GB),
            page_files: Some(vec![crate::system::pagefile::File {
                path: r"H:\pagefile.sys".into(),
                size: 5 << 30,
                used: 141 << 20,
                peak: 160 << 20,
            }]),
            disk_response_us: Some(420),
            gpu_name: Some("NVIDIA GeForce RTX 4090".into()),
            gpu_driver: Some("32.0.15.6094".into()),
            gpu_power_pct: None,
            devices: vec![
                device(1, DEV_DISK, "Samsung SSD 990 PRO 2TB"),
                device(2, DEV_DISK, "WDC WD80EFAX"),
                device(3, DEV_GPU, "NVIDIA GeForce RTX 4090"),
                device(4, DEV_GPU, "AMD Radeon(TM) Graphics"),
            ],
            cores: Vec::new(),
        };
        for r in rows {
            push(&shared, r);
        }
        shared
    }

    /// Gives both disks and the first card a temperature, and the first disk a long name.
    pub(crate) fn warm_disks(shared: &Shared) {
        let mut live = lock(&shared.live);
        live.details.devices[0].name = "Samsung SSD 970 EVO Plus Heatsink Edition 500GB".into();
        for row in &mut live.ring {
            let mut devs = pack::decode(&row.dev).unwrap().1;
            for (e, temp) in devs.iter_mut().zip([362, 385, 610]) {
                e.v[D_TEMP] = temp;
                e.mask |= 1 << D_TEMP;
            }
            row.dev = pack::encode(&devs, true);
        }
    }

    pub(crate) fn tick(m: &mut Monitor, row: Row) {
        push(&m.shared, row);
        assert!(m.on_event(&Event::Tick));
    }

    pub(crate) fn open(m: &mut Monitor, measure: Measure) {
        m.on_event(&Event::Action(TAB + measure as u32));
        assert_eq!(m.view.measure, measure);
    }

    /// Times of the points that are data.
    fn times(m: &Monitor) -> Vec<i64> {
        let data = m.points().iter().filter(|p| p.n > 0);
        data.map(|p| p.t).collect()
    }

    fn key(vk: VIRTUAL_KEY) -> Event {
        Event::Key {
            vk: vk.0,
            ctrl: false,
            shift: false,
        }
    }

    #[test]
    fn layout_at_the_default_and_maximized_size() {
        // The content area of a window of 853 by 959 starts 44 below its top.
        let l = layout(853.0, 843.0, 0, false, false).at(0.0, 44.0);
        assert_eq!((l.tabs.y, l.tabs.y + l.tabs.h), (52.0, 94.0));
        assert_eq!((l.graph.y, l.graph.y + l.graph.h), (144.0, 401.0));
        assert!(l.list.h > l.graph.h, "the list has the larger part");
        assert_eq!((l.details, l.overview.h), (l.time_controls, 0.0));
        assert_eq!(l.list.y + l.list.h, 887.0);
        let with = layout(853.0, 843.0, 0, false, true).at(0.0, 44.0);
        assert_eq!((with.graph, with.details), (l.graph, l.details));
        assert_eq!(with.list.y, l.list.y + game::STEP);
        let l = layout(1920.0, 924.0, 0, true, false);
        assert_eq!(l.graph.w, 1920.0 - 2.0 * MARGIN);
        assert_eq!(list::ROW_H, 36.0);
        assert!(l.graph.h > 257.0 && l.overview.h > 0.0);
    }

    #[test]
    fn layout_keeps_everything_inside_and_in_order() {
        for (w, h) in [
            (572.0, 556.0),
            (572.0, 600.0),
            (785.0, 843.0),
            (3772.0, 2044.0),
        ] {
            for n in 0..48 {
                let (banners, overview, game) = (n / 4, n & 1 == 1, n & 2 == 2);
                let l = layout(w, h, banners, overview, game);
                let mut rows = vec![l.banner, l.tabs, l.headline, l.graph];
                rows.extend([l.time_labels, l.details]);
                rows.extend(overview.then_some(l.overview));
                assert_eq!(l.game.h > 0.0, game);
                rows.extend(game.then_some(l.game));
                rows.extend([l.search, l.list]);
                for two in rows.windows(2) {
                    assert!(two[0].y + two[0].h <= two[1].y, "{w} {h} {banners} {two:?}");
                }
                assert!(l.graph.h >= 100.0, "{w} {h} {banners}");
                assert!(l.list.h >= 2.0 * list::ROW_H, "{w} {h} {banners}");
                assert!(l.banner.h >= BANNER_STEP * banners.min(2) as f32);
            }
        }
        // Sizes that should not come up do not break it either.
        for (w, h) in [(0.0, 0.0), (10.0, 10.0)] {
            let l = layout(w, h, 3, true, true);
            assert!(l.list.h >= 0.0 && l.graph.w >= 0.0);
        }
    }

    fn words(measure: Measure, value: Option<u64>) -> Words<'static> {
        Words {
            measure,
            value,
            device: None,
            top: Some(("Blender", 3000)),
            sum: Some(4000),
            memory: Some("32 GB"),
            watts: [Some(100), Some(900), Some(50), Some(50)],
            card: true,
            when: None,
            moment: true,
        }
    }

    #[test]
    fn sentences() {
        let cpu = |v| words(Measure::Cpu, v);
        assert_eq!(sentence(&cpu(None)), "Not known");
        assert_eq!(sentence(&cpu(Some(4000))), "Blender uses most of it");
        // Too little to be worth a word, and then no app with half of it.
        assert_eq!(sentence(&cpu(Some(1499))), "Nothing unusual");
        let mut w = cpu(Some(4000));
        w.sum = Some(6001);
        assert_eq!(sentence(&w), "Several apps use it, Blender the most");
        w.sum = None;
        assert_eq!(sentence(&w), "Use by app is not known");
        w.sum = Some(4000);
        w.when = Some("at 14:32");
        assert_eq!(sentence(&w), "Blender used most of it at 14:32");
        (w.when, w.moment) = (Some("on average from 14:01 to 14:03"), false);
        assert_eq!(sentence(&w), "on average from 14:01 to 14:03");
        let disk = words(Measure::Disk, Some((5 << 20) - 1));
        assert_eq!(sentence(&disk), "Nothing unusual");
        let mut mem = words(Measure::Mem, Some(100));
        assert_eq!(sentence(&mem), "of 32 GB, Blender holds the most");
        mem.top = None;
        assert_eq!(sentence(&mem), "of 32 GB, the largest app is not known");
        let mut power = words(Measure::Power, Some(1100));
        assert_eq!(sentence(&power), "The graphics card takes most of it");
        power.watts[1] = None;
        assert_eq!(sentence(&power), "Which part takes most is not known");
        power.card = false;
        assert_eq!(sentence(&power), "The processor takes most of it");
    }

    #[test]
    fn headline_names_the_app_of_the_moment_shown() {
        let app = entry(1, &[(A_MEM, GB)]);
        let rows = busy_rows(300).into_iter().map(|r| Row {
            apps: pack::encode(&[app], true),
            ..r
        });
        let shared = shared(rows);
        for exe in [r"C:\Apps\Blender.exe", r"C:\Apps\Other.exe"] {
            lock(&shared.apps).intern(exe);
        }
        let name = lock(&shared.apps).meta(1).expect("app 1").name.clone();
        let mut m = Monitor::new(shared);
        open(&mut m, Measure::Mem);
        assert!(m.headline().1.contains(&format!("{name} holds the most")));
        m.set_view(View {
            pinned: Some(T0 + 150),
            ..m.view
        });
        let text = m.headline().1;
        assert!(
            text.contains(&format!("{name} held the most at ")),
            "{text}"
        );
    }

    #[test]
    fn headline_names_windows_when_it_uses_the_most() {
        // Apps 1 and 2 are the user's, 3 and 4 belong to Windows. Values in 0.01%.
        let says = |values: [u64; 4], hide: bool| {
            let apps: Vec<_> = (1..)
                .zip(values)
                .map(|(i, v)| entry(i, &[(A_CPU, v)]))
                .collect();
            let rows = busy_rows(300).into_iter().map(|mut r| {
                r.sys.v[S_CPU] = Some(6000);
                r.apps = pack::encode(&apps, true);
                r
            });
            let shared = shared(rows);
            for path in [r"C:\Apps\One.exe", r"C:\Apps\Two.exe", "System", "Registry"] {
                lock(&shared.apps).intern(path);
            }
            list::hide_windows(&shared, hide);
            Monitor::new(shared).headline().1
        };
        assert_eq!(says([900, 100, 4000, 100], true), "System uses most of it");
        assert_eq!(says([900, 100, 700, 700], true), "Windows uses most of it");
        assert_eq!(
            says([900, 900, 1000, 500], true),
            "Several apps use it, System the most"
        );
        assert_eq!(
            says([900, 800, 600, 600], true),
            "Several apps use it, Windows the most"
        );
        assert_eq!(says([2000, 100, 600, 600], true), "One uses most of it");
        // Shown like all others, each stands for itself.
        assert_eq!(
            says([900, 800, 600, 600], false),
            "Several apps use it, One the most"
        );
    }

    #[test]
    fn packed_memory_is_not_the_largest_app() {
        let apps = [entry(1, &[(A_MEM, 3 * GB)]), entry(2, &[(A_MEM, GB)])];
        let rows = busy_rows(300).into_iter().map(|r| Row {
            apps: pack::encode(&apps, true),
            ..r
        });
        let shared = shared(rows);
        for path in [COMPRESSED, r"C:\Apps\Other.exe"] {
            lock(&shared.apps).intern(path);
        }
        let mut m = Monitor::new(shared);
        open(&mut m, Measure::Mem);
        let text = m.headline().1;
        assert!(text.contains("Other holds the most"), "{text}");
    }

    /// Draws the page in a window of this size and gives its widgets.
    fn drawn(m: &mut Monitor, (w, h): (f32, f32), zoom: f32) -> Ui {
        let t = resolve(Mode::Dark, Accent::Teal);
        let mut g = Gfx::offscreen((w * zoom) as u32, (h * zoom) as u32, 96.0 * zoom).unwrap();
        let mut ui = Ui::default();
        g.begin(t.bg_top);
        ui.begin();
        m.draw(&mut g, &mut ui, rect(68.0, 44.0, w - 68.0, h - 44.0), &t);
        assert!(!g.end());
        ui
    }

    #[test]
    fn the_main_control_is_at_one_place_on_every_tab() {
        let shared = shared(busy_rows(300));
        warm_disks(&shared);
        let mut m = Monitor::new(shared);
        m.on_event(&Event::Tick);
        let past = Range::Fixed(T0, T0 + 100);
        for (size, zoom) in [
            (SMALLEST, 1.0),
            (SMALLEST, 1.5),
            (DEFAULT, 1.0),
            (LARGE, 1.0),
        ] {
            for (measure, _) in TABS {
                for (range, device) in [(LIVE, None), (LIVE, Some(1)), (past, Some(1))] {
                    let device = device.filter(|_| measure == Measure::Disk);
                    m.set_view(View {
                        measure,
                        range,
                        pinned: None,
                        device,
                    });
                    let ui = drawn(&mut m, size, zoom);
                    let r = m.layout.headline;
                    let place = |id| ui.widgets.iter().position(|w| w.id == id);
                    let words = ui.get(HEADLINE).unwrap().rect;
                    assert!(words.w > 100.0, "{measure:?} {size:?}");
                    let has = [CORES, DEVICE, PAGE_FILE, power::COST];
                    let mut found = has.into_iter().filter_map(place);
                    let none = matches!(measure, Measure::Net | Measure::Procs);
                    let Some(at) = found.next() else {
                        assert!(none, "{measure:?}");
                        continue;
                    };
                    assert!(!none && found.next().is_none(), "{measure:?}");
                    let c = &ui.widgets[at];
                    assert_eq!(c.rect.x + c.rect.w, r.x + r.w, "{measure:?} {size:?}");
                    assert_eq!((c.rect.y, c.rect.h), (r.y + 4.0, CONTROL_H));
                    assert!(words.x + words.w < c.rect.x);
                    // The Tab key goes tabs, headline, graph, and then what is below.
                    let tab = place(TAB + measure as u32).unwrap();
                    assert!(tab < at && at < place(GRAPH).unwrap());
                    assert!(at < place(SEARCH_ID).unwrap());
                    if range == past {
                        let back = &ui.widgets[at - 1];
                        assert_eq!(back.name, "Return to live");
                        assert!(back.rect.x + back.rect.w < c.rect.x);
                        assert!(words.x + words.w < back.rect.x);
                    }
                }
            }
        }
    }

    #[test]
    fn a_long_name_is_cut_in_the_middle_and_said_whole() {
        let shared = shared(busy_rows(300));
        warm_disks(&shared);
        let mut m = Monitor::new(shared);
        m.on_event(&Event::Tick);
        open(&mut m, Measure::Disk);
        let control = m.control().unwrap();
        assert_eq!(control.name, "Disk: All disks, choose another");
        m.on_event(&Event::Action(DEVICE_ALL + 1));
        let ui = drawn(&mut m, SMALLEST, 1.0);
        let c = ui.get(DEVICE).unwrap();
        let full = "Samsung SSD 970 EVO Plus Heatsink Edition 500GB";
        assert_eq!(c.name, format!("Disk: {full}, choose another"));
        assert!(c.rect.w <= m.layout.headline.w * 0.45);

        let mut g = Gfx::offscreen(100, 100, 96.0).unwrap();
        let font = parts::LABEL;
        let whole = g.text_width(full, font).ceil();
        assert_eq!(without_middle(&mut g, full, font, whole), full);
        for w in [60.0, 120.0, 200.0, whole - 1.0] {
            let cut = without_middle(&mut g, full, font, w);
            assert!(g.text_width(&cut, font).ceil() <= w, "{cut}");
            assert!(cut.starts_with("Sa") && cut.ends_with("GB"), "{cut}");
        }
        assert!(without_middle(&mut g, full, font, 0.0).chars().count() <= 2);
    }

    #[test]
    fn the_menu_of_devices_has_their_values() {
        let shared = shared((0..10).map(|i| row(T0 + i, 1)));
        let mut m = Monitor::new(shared);
        open(&mut m, Measure::Disk);
        m.on_event(&Event::Action(DEVICE_ALL + 2));
        let item = |name: &str, id, value: &str| MenuItem::new(name, DEVICE_ALL + id).value(value);
        let all = [
            item("All disks", 0, "3.9 KB/s"),
            item("Samsung SSD 990 PRO 2TB", 1, "2.9 KB/s"),
            item("WDC WD80EFAX", 2, "1000 B/s").checked(true),
        ];
        assert_eq!(m.device_items(), all);
        // Not read this time: unknown, and not zero.
        tick(&mut m, unknown(T0 + 10));
        assert_eq!(
            m.device_items()[1],
            item("Samsung SSD 990 PRO 2TB", 1, "\u{2013}")
        );
    }

    #[test]
    fn page_file_is_said_and_opens_its_panel() {
        let mut m = Monitor::new(shared(busy_rows(300)));
        m.on_event(&Event::Tick);
        assert_eq!(m.page_file_text(), "Page file 141 MB of 5.0 GB");
        m.details.page_files = Some(Vec::new());
        assert_eq!(m.page_file_text(), "No page file");
        m.details.page_files = None;
        assert_eq!(m.page_file_text(), "Page file \u{2013}");
        assert!(m.on_event(&Event::Action(PAGE_FILE)));
        assert_eq!(m.commands, [Cmd::Open(Panel::PageFile)]);
    }

    #[test]
    fn tab_values() {
        let sys = row(0, 1234).sys;
        let texts = TABS.map(|(m, _)| tab_value(m, &sys).unwrap_or_default());
        assert_eq!(
            texts,
            ["312", "12.3%", "16 GB", "3.9 KB/s", "25.0%", "36 KB/s", "", ""]
        );
        // The CPU alone makes the power known; the parts that are not are left out.
        let mut sys = SysVals::default();
        (sys.v[S_CPU_TEMP], sys.v[S_E_GPU]) = (Some(452), Some(2000));
        assert_eq!(
            tab_value(Measure::Temp, &sys).as_deref(),
            Some("45 \u{b0}C")
        );
        assert_eq!(tab_value(Measure::Power, &sys), None);
        sys.v[S_E_CPU] = Some(84);
        assert_eq!(tab_value(Measure::Power, &sys).as_deref(), Some("~208 W"));
        for (m, _) in TABS {
            assert_eq!(tab_value(m, &SysVals::default()), None);
        }
        // Zero is a value; half of a sum is not.
        let mut sys = SysVals::default();
        sys.v[S_CPU] = Some(0);
        sys.v[S_NET_RX] = Some(5);
        assert_eq!(tab_value(Measure::Cpu, &sys).as_deref(), Some("0%"));
        assert_eq!(tab_value(Measure::Net, &sys), None);
    }

    #[test]
    fn eight_tabs_fit_the_smallest_window_with_whole_values() {
        let mut g = Gfx::offscreen(8, 8, 96.0).expect("gfx");
        let mut sys = row(T0, 9990).sys;
        for (i, v) in [
            (S_DISK_R, 1022 << 20),
            (S_CPU_TEMP, 1150),
            (S_E_CPU, 12_000),
        ] {
            sys.v[i] = Some(v);
        }
        let all = TABS.iter();
        let all = all.map(|&(m, name)| Tab::new(&mut g, m, name, &sys, 6.0));
        let tabs: Vec<Tab> = all.collect();
        assert!(row_width(&tabs) <= 640.0 - 68.0 - 2.0 * MARGIN);
    }

    #[test]
    fn hidden_tabs_are_gone_and_one_always_stays() {
        // Settings know a tab by its measure, wherever it stands.
        for (m, name) in TABS {
            assert_eq!(settings::TAB_NAMES[m as usize].1, name);
        }
        assert_eq!(TABS[0].0, Measure::Procs);
        let shared = shared([row(T0, 100)]);
        let mut m = Monitor::new(shared.clone());
        let mut g = Gfx::offscreen(853, 959, 96.0).unwrap();
        let mut ui = Ui::default();
        let t = resolve(Mode::Light, Accent::Teal);
        let mut tabs = |m: &mut Monitor, hidden: &str| -> Vec<String> {
            let key = "tabs_hidden".to_string();
            lock(&shared.settings).insert(key, hidden.into());
            g.begin(t.bg_bottom);
            ui.begin();
            m.draw(&mut g, &mut ui, rect(0.0, 44.0, 853.0, 843.0), &t);
            g.end();
            let tabs = ui.widgets.iter().filter(|w| w.role == Role::Tab);
            tabs.map(|w| w.name.clone()).collect()
        };
        assert!(tabs(&mut m, "").len() >= 6);
        let some = tabs(&mut m, "processes,cpu,disk,net");
        assert_eq!(some[..2], ["Memory", "GPU"]);
        assert_eq!(m.view.measure, Measure::Mem, "the open one was hidden");
        // An event leads to one that is hidden: it is there until another is opened.
        m.open_tab(Measure::Disk);
        assert!(tabs(&mut m, "processes,cpu,disk,net").contains(&"Disk".into()));
        m.open_tab(Measure::Gpu);
        assert_eq!(
            tabs(&mut m, "processes,cpu,disk,net")[..2],
            ["Memory", "GPU"]
        );
        // What is left has no values on this PC.
        SEEN.set([false; 8]);
        m.open_tab(Measure::Mem);
        let all = "memory,disk,gpu,net,processes,temp,cpu";
        assert_eq!(tabs(&mut m, all), ["CPU"]);
    }

    #[test]
    fn a_tab_stays_once_its_source_has_worked() {
        let shared = shared([unknown(T0)]);
        let mut m = Monitor::new(shared.clone());
        let tabs = || TABS.map(|(m, _)| shown(m));
        assert_eq!(tabs()[..2], [true, true], "the processes and the CPU");
        assert!(!tabs()[2..].contains(&true));
        assert!(!m.set_view(View {
            measure: Measure::Gpu,
            ..m.view
        }));
        assert_eq!(m.view.measure, Measure::Cpu, "nothing to show there");
        tick(&mut m, row(T0 + 1, 100));
        assert_eq!(tabs()[..6], [true; 6]);
        open(&mut m, Measure::Gpu);
        for i in 2..400 {
            tick(&mut m, unknown(T0 + i));
        }
        assert_eq!(tabs()[..6], [true; 6]);
        assert_eq!(m.view.measure, Measure::Gpu);
        assert_eq!(m.graph_name(), "GPU use: unknown");
        // Also after the window was closed and opened again.
        drop(m);
        let mut m = Monitor::new(shared.clone());
        open(&mut m, Measure::Gpu);
        // A tab that is gone gives way to CPU at the next row.
        SEEN.set([false; 8]);
        tick(&mut m, unknown(T0 + 400));
        assert_eq!(m.view.measure, Measure::Cpu);
    }

    #[test]
    fn points_follow_the_ring() {
        let mut m = Monitor::new(shared([]));
        assert!(times(&m).is_empty());
        assert_eq!(m.points().len(), 2, "both ends are marked");
        for i in 0..400 {
            tick(&mut m, row(T0 + i, i as u64));
        }
        assert_eq!(m.visible(), (T0 + 100, T0 + 400));
        assert_eq!(times(&m), (T0 + 100..T0 + 400).collect::<Vec<_>>());
        assert!(!m.on_event(&Event::Tick), "no new row, nothing to draw");
        // The clock moves on by an hour: only what is new is in the range.
        tick(&mut m, row(T0 + 4000, 1));
        assert_eq!(times(&m), [T0 + 4000]);
        // And back into the time before: what was later is dropped, what was earlier stays.
        let mut m = Monitor::new(shared((0..100).map(|i| row(T0 + i, 1))));
        tick(&mut m, row(T0 + 50, 7));
        assert_eq!(times(&m), (T0..=T0 + 50).collect::<Vec<_>>());
        assert_eq!(m.points()[51].avg, 7.0);
        assert_eq!(m.visible().1, T0 + 51);
        // The same time comes a second time. It is new, though the ring has it already.
        for i in 51..100 {
            tick(&mut m, row(T0 + i, 7));
        }
        assert_eq!(times(&m).len(), 100);
        assert_eq!(m.points()[100].avg, 7.0);
        // Far back.
        tick(&mut m, row(T0 - 9000, 1));
        assert_eq!(times(&m), [T0 - 9000]);
    }

    #[test]
    fn unknown_values_are_gaps() {
        let mut m = Monitor::new(shared([]));
        for i in 0..20 {
            let known = !(5..10).contains(&i) && i < 18;
            let next = if known { row } else { |t, _| unknown(t) };
            tick(&mut m, next(T0 + i, 0));
        }
        let expect: Vec<i64> = (0..5).chain(10..18).map(|i| T0 + i).collect();
        assert_eq!(times(&m), expect);
        // It ends before the edge, which is marked.
        assert_eq!(m.points().last().map(|p| (p.t, p.n)), Some((T0 + 20, 0)));
        assert_eq!(m.x_at(T0 + 20), {
            let plot = graph::plot_rect(m.layout.graph);
            plot.x + plot.w
        });
    }

    #[test]
    fn kept_points_equal_a_fresh_read() {
        let mut m = Monitor::new(shared([]));
        let (mut t, mut seed) = (T0, 7u64);
        for _ in 0..3000 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(99);
            let r = seed >> 40;
            t += match r % 97 {
                0 => 500,
                1 => -(r as i64 % 400),
                2..5 => 7,
                _ => 1,
            };
            let next = if r.is_multiple_of(11) {
                unknown(t)
            } else {
                row(t, r % 10_000)
            };
            tick(&mut m, next);
            if r.is_multiple_of(13) {
                let kept = m.points().to_vec();
                m.reload();
                // The ring has forgotten what a step back left older than it.
                let oldest = lock(&m.shared.live).ring.iter().map(|r| r.t).min();
                let from = kept.iter().position(|p| Some(p.t) >= oldest && p.n > 0);
                let kept = &kept[from.unwrap_or(1)..];
                assert_eq!(&m.points()[1..], kept);
            }
        }
    }

    #[test]
    fn device_filter() {
        let mut m = Monitor::new(shared((0..10).map(|i| row(T0 + i, 1))));
        assert!(m.devices().is_empty(), "none on the CPU tab");
        open(&mut m, Measure::Disk);
        assert_eq!(m.points()[1].avg, 4000.0);
        let names = |m: &Monitor| m.devices().iter().map(|d| d.0).collect::<Vec<_>>();
        assert_eq!(names(&m), [1, 2]);
        m.on_event(&Event::Action(DEVICE_ALL + 2));
        assert_eq!(m.view.device, Some(2));
        assert_eq!(times(&m).len(), 10);
        assert_eq!(m.points()[1].avg, 1000.0);
        assert_eq!(m.graph_name(), "Disk use of WDC WD80EFAX: 1000 B/s");
        // Another tab has other devices.
        open(&mut m, Measure::Gpu);
        assert_eq!((m.view.device, names(&m)), (None, vec![3, 4]));
        assert_eq!(m.used_total(), Some((Some(6 * GB), Some(24 * GB))));
        m.on_event(&Event::Action(DEVICE_ALL + 4));
        assert_eq!(m.used_total(), Some((Some(GB), Some(GB))));
        assert_eq!(m.current(), Some(100));

        // Reads that fail, or miss the device a few times, change nothing.
        let without = |t| {
            let mut r = row(t, 1);
            r.dev = pack::encode(&[entry(3, &[(D_GPU, 1)])], true);
            r
        };
        for i in 10..30 {
            tick(&mut m, unknown(T0 + i));
        }
        for i in 30..34 {
            tick(&mut m, without(T0 + i));
        }
        assert_eq!(m.view.device, Some(4));
        assert_eq!(times(&m).len(), 10);
        assert_eq!(m.current(), None);
        // Then it is gone, and the graph is that of all devices again.
        tick(&mut m, without(T0 + 34));
        assert_eq!((m.view.device, names(&m)), (None, vec![3]));
        assert_eq!(times(&m).len(), 15);
        m.on_event(&Event::Action(DEVICE_ALL + 4));
        assert_eq!(
            m.view.device, None,
            "chosen from a menu that was still open"
        );
    }

    #[test]
    fn points_from_the_database() {
        let mut m = Monitor::new(shared((0..100).map(|i| row(T0 + i, 100))));
        let pt = |t, v: f64, n| Pt {
            t,
            avg: v,
            peak: v,
            n,
        };
        m.set_view(View {
            range: Range::Live(10_800),
            ..m.view
        });
        assert_eq!(times(&m).len(), 100, "the ring alone, which has the room");
        let plot = graph::plot_rect(m.layout.graph);
        assert!(m.x_at(T0) > plot.x + 0.6 * plot.w && m.x_at(T0) < plot.x + 0.7 * plot.w);
        // The database has all but the last 10 seconds.
        let from = m.visible().0;
        m.set_points(vec![pt(from - 30, 5.0, 60), pt(T0, 300.0, 90)], 60);
        let data: Vec<Pt> = m.points().iter().filter(|p| p.n > 0).copied().collect();
        assert_eq!(data[0], pt(from, 5.0, 30), "cut at the edge");
        assert_eq!(data[1], pt(T0, 300.0, 90));
        assert_eq!(data[2], pt(T0 + 90, 100.0, 1));
        // New rows go on from there.
        for i in 100..200 {
            tick(&mut m, row(T0 + i, 100));
        }
        let n: u32 = m.points().iter().filter(|p| p.t >= T0).map(|p| p.n).sum();
        assert_eq!(n, 200);
        // Hours in which nothing is stored: not more points than twice the width.
        for i in 200..3200 {
            tick(&mut m, row(T0 + i, 100));
        }
        let n: u32 = m.points().iter().filter(|p| p.t >= T0).map(|p| p.n).sum();
        assert_eq!(n, 3200);
        assert!(m.points().len() as f32 <= 2.0 * plot.w + 3.0);

        // A fixed range takes no rows from outside, and stands still.
        let fixed = Range::Fixed(T0 + 50, T0 + 60);
        m.set_view(View {
            range: fixed,
            ..m.view
        });
        m.set_points((50..60).map(|i| pt(T0 + i, 100.0, 1)).collect(), 1);
        assert_eq!(times(&m), (T0 + 50..T0 + 60).collect::<Vec<_>>());
        tick(&mut m, row(T0 + 3200, 1));
        assert_eq!(times(&m).len(), 10);
        assert_eq!(m.visible(), (T0 + 50, T0 + 60));
        let plot = graph::plot_rect(m.layout.graph);
        assert_eq!(m.time_at(plot.x + plot.w * 0.55), Some(T0 + 55));
        assert_eq!(m.time_at(plot.x + plot.w), Some(T0 + 59));
        assert_eq!(m.time_at(plot.x - 1.0), None);
        assert_eq!(m.x_at(T0 + 55), plot.x + plot.w * 0.5);

        // Memory comes in KiB and is shown as a share.
        open(&mut m, Measure::Mem);
        m.set_points(vec![pt(T0 + 50, (8 * GB) as f64, 10)], 1);
        assert_eq!(m.points()[1].avg, 2500.0);
        // Nothing there at all.
        m.set_view(View {
            range: Range::Fixed(5, 5),
            ..m.view
        });
        m.set_points(Vec::new(), 300);
        assert_eq!(m.points().len(), 2);
        assert_eq!(m.time_at(plot.x + 5.0), Some(5));
    }

    #[test]
    fn answers_go_to_whoever_asked() {
        let mut m = Monitor::new(shared([]));
        assert_eq!(m.ask(Part::List, Query::Bounds), None, "no writer");
        let (tx, rx) = channel();
        m.shared.writer.set(tx).ok().unwrap();
        let a = m.ask(Part::Timebar, Query::Bounds).unwrap();
        let b = m.ask(Part::List, Query::Bounds).unwrap();
        assert!(a > 0 && b > a && b >> 63 == 0);
        assert_eq!(rx.try_iter().count(), 2);
        let window = 1 << 63 | 5;
        for id in [window, b, b + 1000, u64::MAX] {
            lock(&m.shared.replies).push((id, Reply::Failed));
        }
        assert!(!m.on_event(&Event::QueryDone));
        assert_eq!(m.asked, [(a, Part::Timebar)]);
        let left: Vec<u64> = lock(&m.shared.replies).iter().map(|r| r.0).collect();
        assert_eq!(left, [window, u64::MAX], "not ours");
    }

    #[test]
    fn arrow_keys_open_tabs() {
        let mut m = Monitor::new(shared([row(T0, 1)]));
        let (cpu, mem) = (TAB + Measure::Cpu as u32, TAB + Measure::Mem as u32);
        // A focus that comes with the mouse or a screen reader opens nothing by itself.
        m.on_event(&Event::Focus(Some(mem)));
        m.on_event(&Event::Focus(Some(cpu)));
        assert_eq!(m.view.measure, Measure::Cpu);
        assert!(!m.on_event(&key(VK_RIGHT)), "the window moves the focus");
        assert!(m.on_event(&Event::Focus(Some(mem))));
        assert_eq!(m.view.measure, Measure::Mem);
        m.on_event(&Event::Focus(Some(cpu)));
        assert_eq!(m.view.measure, Measure::Mem);
        for id in 0..0x200 {
            m.on_event(&Event::Action(id));
        }
        m.on_event(&Event::Action(TIMEBAR_IDS.start));
        m.on_event(&Event::Action(LIST_IDS.start));
    }

    #[test]
    fn per_core_view_asks_only_while_it_is_seen() {
        let shared = shared([row(T0, 1)]);
        let want = || shared.want_cores.load(Relaxed);
        let mut m = Monitor::new(shared.clone());
        assert!(!want());
        assert!(m.time_at(100.0).is_some());
        m.on_event(&Event::Action(CORES));
        assert!(want() && m.per_core());
        assert_eq!(m.time_at(100.0), None, "there is no graph to point at");
        for i in 1..100 {
            lock(&shared.live).details.cores = vec![100, i];
            m.drawn = true;
            tick(&mut m, row(T0 + i64::from(i), 1));
        }
        assert_eq!(m.cores.len(), CORE_SECS as usize);
        assert_eq!(m.cores.back(), Some(&(T0 + 100, vec![100, 99])));
        // Minimized: ticks, but no frames.
        tick(&mut m, row(T0 + 100, 1));
        assert!(!want());
        m.want_cores(true); // as `draw` does
        assert!(want());
        open(&mut m, Measure::Mem);
        assert!(!want() && m.cores.is_empty());
        open(&mut m, Measure::Cpu);
        assert!(want(), "still chosen");
        m.set_view(View {
            range: Range::Live(10_800),
            ..m.view
        });
        assert!(!want(), "it has no history");
        m.on_event(&Event::Action(CORES));
        assert!(want());
        assert_eq!(m.view.range, LIVE);
        drop(m);
        assert!(!want());
    }

    #[test]
    fn cells_for_cores_are_large_enough() {
        for (w, h) in [
            (608.0, 100.0),
            (608.0, 139.0),
            (821.0, 272.0),
            (1888.0, 337.0),
        ] {
            for n in [1, 2, 4, 6, 8, 12, 16, 20, 24, 32, 64, 128] {
                let (cols, gap, (cw, ch)) = grid(n, w, h);
                let rows = n.div_ceil(cols) as f32;
                assert!(cols as f32 * (cw + gap) <= w + gap + 0.1);
                assert!(rows * (ch + gap) <= h + gap + 0.1);
                // Three digits of 12 px text.
                assert!(cw >= 23.0 && ch >= 14.0, "{n} in {w}x{h}: {cw}x{ch}");
            }
        }
        assert_eq!(grid(16, 821.0, 272.0).0, 4);
        assert_eq!(grid(0, 100.0, 100.0).0, 1);
    }

    fn every_notice() -> Vec<Notice> {
        vec![
            Notice::DbRecovered(PathBuf::from(r"C:\x\history.damaged-1766700000.db")),
            Notice::DbTooNew(9),
            Notice::FolderRefused(PathBuf::from(r"C:\ProgramData\Task Control")),
            Notice::FolderMissing(PathBuf::from(r"E:\Task Control")),
            Notice::FolderRights(PathBuf::from(r"C:\ProgramData\Task Control")),
            Notice::DbOff,
            Notice::RowsDropped,
            Notice::DiskLow,
            Notice::DiskOk,
            Notice::SourceOff("net"),
            Notice::SourceOff("gpu"),
            Notice::HotkeyTaken,
        ]
    }

    #[test]
    fn every_notice_has_a_banner() {
        let mut kinds = Vec::new();
        for n in every_notice() {
            kinds.push(kind(&n));
            let text = banner_text(&n);
            if n == Notice::DiskOk {
                assert_eq!(text, None);
                continue;
            }
            let text = text.unwrap();
            assert!((30..=95).contains(&text.len()), "{text}");
        }
        kinds.dedup();
        assert_eq!(kinds.len(), 12);
        assert!(kinds.iter().all(|k| *k < BANNER_CLOSE - BANNER));
        let kept = banner_text(&every_notice()[0]).unwrap();
        assert!(kept.ends_with("history.damaged-1766700000.db"));
        let say = Notice::Say {
            title: "A".into(),
            text: "B".into(),
            warning: true,
        };
        assert_eq!(banner_text(&say), None);
    }

    #[test]
    fn temperature_tab_offers_what_has_one() {
        let mut warm = row(T0, 100);
        warm.sys.v[S_CPU_TEMP] = Some(520);
        let (_, mut devs) = pack::decode(&warm.dev).unwrap();
        devs[1].v[D_TEMP] = 385;
        devs[1].mask |= 1 << D_TEMP;
        warm.dev = pack::encode(&devs, true);
        let mut m = Monitor::new(shared([warm.clone()]));
        open(&mut m, Measure::Temp);
        assert_eq!(m.graph_name(), "Temperature: 52 \u{b0}C");
        assert_eq!(m.devices(), [(2, "WDC WD80EFAX")]);
        m.set_view(View {
            device: Some(2),
            ..m.view
        });
        assert_eq!(m.current(), Some(385));
        assert_eq!(times(&m), [T0]);
        // Not known for this second: no point, and not zero.
        let mut cold = row(T0 + 1, 100);
        cold.sys.v[S_CPU_TEMP] = Some(520);
        tick(&mut m, cold);
        assert_eq!(m.current(), None);
        assert_eq!(times(&m), [T0]);
    }

    #[test]
    fn a_closed_banner_stays_closed_until_it_is_news() {
        let shared = shared([row(T0, 1)]);
        lock(&shared.live).unknown.net = true;
        lock(&shared.notices).extend([Notice::DiskLow, Notice::SourceOff("net")]);
        let mut m = Monitor::new(shared.clone());
        let kinds = |m: &mut Monitor| m.banners().iter().map(|b| b.0).collect::<Vec<_>>();
        assert_eq!(kinds(&mut m), [5, 7]);
        assert!(m.on_event(&Event::Action(BANNER_CLOSE + 5)));
        assert_eq!(kinds(&mut m), [7]);
        m.on_event(&Event::Tick);
        assert_eq!(kinds(&mut m), [7]);
        // The trace works again; the notice is still in the list.
        lock(&shared.live).unknown.net = false;
        tick(&mut m, row(T0 + 1, 1));
        assert!(kinds(&mut m).is_empty());
        // The disk had room in between.
        lock(&shared.notices).clear();
        assert!(kinds(&mut m).is_empty());
        lock(&shared.notices).push(Notice::DiskLow);
        assert_eq!(kinds(&mut m), [5]);
        // Another window starts with all of them.
        assert_eq!(kinds(&mut Monitor::new(shared.clone())), [5]);
    }

    #[test]
    fn time_labels_for_any_range() {
        let at = |from: i64, to: i64, w: f32| labels_of(&Axis::plain((from, to), w));
        let year = 365 * DAY;
        for span in [
            1,
            7,
            60,
            299,
            300,
            600,
            10_800,
            DAY,
            3 * DAY,
            14 * DAY,
            30 * DAY,
            year,
            9 * year,
            60 * year,
        ] {
            for w in [540.0, 753.0, 1820.0] {
                for from in [T0, T0 + 12_345, 1_774_746_000, 0] {
                    let out = at(from, from + span, w);
                    let what = format!("{span} s in {w} from {from}: {out:?}");
                    assert!(out.is_sorted_by(|a, b| a.0 < b.0), "{what}");
                    let inside = |t: &(i64, String, bool)| (from..from + span).contains(&t.0);
                    assert!(out.iter().all(inside), "{what}");
                    assert!(out.iter().all(|t| !t.1.is_empty()), "{what}");
                    let least = if span < 4 || span > 9 * year { 0 } else { 1 };
                    let most = (w / LABEL_W) as usize + 1;
                    assert!((least..=most).contains(&out.len()), "{what}");
                    // Far enough apart, but for the hour or the days a calendar takes away.
                    for two in out.windows(2) {
                        let px = (two[1].0 - two[0].0) as f32 / span as f32 * w;
                        assert!(px > 0.8 * LABEL_W, "{what}");
                    }
                }
            }
        }
        // 5 minutes: whole minutes without seconds, half minutes with them.
        let out = at(T0 + 7, T0 + 307, 753.0);
        assert_eq!(out[0].0, T0 + 60);
        assert_eq!((out.len(), out[0].1.len()), (5, 5));
        let out = at(T0 + 7, T0 + 307, 1820.0);
        assert_eq!((out[0].0, out[0].1.len()), (T0 + 30, 8));
        // The same places while the range moves on.
        let more = at(T0 + 8, T0 + 308, 753.0);
        assert_eq!(more[0].0, T0 + 60);
        // Days start at local midnight.
        for (t, text, _) in at(T0, T0 + 5 * DAY, 753.0) {
            assert_eq!(fmt::axis_time(t, DAY), "00:00", "{text}");
        }
        for (from, to) in [(i64::MIN, i64::MAX), (i64::MAX, i64::MIN), (0, 0), (-5, 5)] {
            assert!(at(from, to, 753.0).len() < 40);
        }
        at(T0, T0 + 300, 0.0);
    }

    #[test]
    fn time_labels_around_breaks() {
        let pt = |t, n| Pt {
            t,
            n,
            ..Pt::default()
        };
        // 5 minutes, 34 hours of nothing, 20 minutes.
        for w in (300..1400).map(|w| w as f32) {
            let (a, b) = (pt(T0, 300), pt(T0 + 122_700, 1200));
            let axis = Axis::of(&[a, b], 60, w).unwrap();
            let hole = *axis.parts().iter().find(|p| p.empty).unwrap();
            for live in [false, true] {
                let out = place(&axis, live, |text| 6.5 * text.len() as f32);
                let what = format!("{w}: {out:?}");
                let none_in_it = |l: &(f32, f32, f32, String)| {
                    f64::from(l.0) <= hole.left + 0.01 || f64::from(l.0) >= hole.right - 0.01
                };
                assert!(out.iter().all(none_in_it), "{what}");
                assert!(
                    out.iter().all(|l| l.0 <= w && l.0 - l.1 / 2.0 >= 0.0),
                    "{what}"
                );
                assert!(out
                    .windows(2)
                    .all(|l| l[0].0 + l[0].1 / 2.0 < l[1].0 - l[1].1 / 2.0));
                // The first after it says the day.
                let next = out.iter().find(|l| f64::from(l.0) >= hole.right - 0.01);
                assert!(next.is_none_or(|l| l.3.len() > 5), "{what}");
                assert!(w < 500.0 || next.is_some(), "{what}");
            }
        }
    }

    #[test]
    fn up_time() {
        assert_eq!(span_text(59), "0 min");
        assert_eq!(span_text(3 * 3600 + 125), "3 h 2 min");
        assert_eq!(span_text(11 * 86_400 + 3 * 3600), "11 d 3 h");
    }

    // --- Tests with pictures or real windows. Run them by hand. ---

    /// Five minutes of made-up use, ending at about the size of the numbers of a busy PC.
    pub(crate) fn busy_rows(n: i64) -> Vec<Row> {
        let mut seed = 5u64;
        let mut noise = move || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(12_345);
            (seed >> 40) as f64 / (1u64 << 24) as f64
        };
        (0..n)
            .map(|i| {
                let busy = (120..220).contains(&i);
                let cpu = if busy && noise() < 0.7 {
                    8800.0 + 1200.0 * noise()
                } else if busy {
                    5000.0
                } else {
                    400.0 + 900.0 * noise()
                };
                let mut r = row(T0 + i, cpu as u64);
                let mem = if busy { 20.0 } else { 14.0 + noise() };
                let v = &mut r.sys.v;
                v[S_MEM] = Some((mem * GB as f64) as u64);
                v[S_GPU] = Some((2800.0 * noise() * noise()) as u64);
                v[S_NET_RX] = Some(if i == 200 {
                    19 << 20
                } else {
                    (60_000.0 * noise()) as u64
                });
                let write = 40_000_000.0 * noise() * noise();
                (v[S_DISK_R], v[S_DISK_W]) = (Some(1 << 20), Some(write as u64));
                v[S_PROCS] = Some(300 + (12.0 * noise()) as u64);
                v[S_CPU_TEMP] = Some(420 + cpu as u64 / 25);
                v[S_E_CPU] = Some(300 + cpu as u64 / 8);
                r
            })
            .collect()
    }

    pub(crate) fn contrast() -> Theme {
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
            &mut t.unread_row,
            &mut t.on_accent,
        ] {
            *c = Color(0xFF00_0000);
        }
        for c in [&mut t.text, &mut t.text_secondary, &mut t.focus] {
            *c = Color(0xFFFF_FFFF);
        }
        t.accent = Color(0xFF1A_EBFF);
        t
    }

    pub(crate) const DEFAULT: (f32, f32) = (853.0, 959.0);
    pub(crate) const SMALLEST: (f32, f32) = (640.0, 600.0);
    pub(crate) const LARGE: (f32, f32) = (1920.0, 1040.0);

    /// Refuses to let a window of this thread become the active one.
    unsafe extern "system" fn stay_behind(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
        if code == HCBT_ACTIVATE as i32 {
            return LRESULT(1);
        }
        // SAFETY: passes on what the system gave.
        unsafe { CallNextHookEx(None, code, w, l) }
    }

    /// Copies what the window shows into a BMP file. True when it is not all of one color.
    fn screenshot(hwnd: HWND, path: &std::path::Path) -> bool {
        // SAFETY: plain GDI calls with pointers to locals; every handle is freed.
        let (px, w, h) = unsafe {
            let mut r = RECT::default();
            GetClientRect(hwnd, &mut r).unwrap();
            let from = GetDC(Some(hwnd));
            let to = CreateCompatibleDC(Some(from));
            let map = CreateCompatibleBitmap(from, r.right, r.bottom);
            let old = SelectObject(to, map.into());
            BitBlt(to, 0, 0, r.right, r.bottom, Some(from), 0, 0, SRCCOPY).unwrap();
            SelectObject(to, old);
            let mut info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: r.right,
                    biHeight: r.bottom,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut px = vec![0u8; (r.right * r.bottom * 4) as usize];
            let out = Some(px.as_mut_ptr().cast());
            GetDIBits(to, map, 0, r.bottom as u32, out, &mut info, DIB_RGB_COLORS);
            let _ = DeleteObject(map.into());
            let _ = DeleteDC(to);
            ReleaseDC(Some(hwnd), from);
            (px, r.right, r.bottom)
        };
        let mut bmp = b"BM".to_vec();
        bmp.extend((54 + px.len() as u32).to_le_bytes());
        bmp.extend(
            [0, 54, 40, w as u32, h as u32]
                .iter()
                .flat_map(|v| u32::to_le_bytes(*v)),
        );
        bmp.extend([1, 0, 32, 0]);
        bmp.resize(54, 0);
        bmp.extend(&px);
        std::fs::write(path, bmp).unwrap();
        px.chunks(4).any(|p| p[..3] != px[..3])
    }

    /// Handles messages for `secs` seconds. Returns the CPU time this thread took for it.
    fn live_for(secs: u64) -> Duration {
        let used = || {
            let mut t = [FILETIME::default(); 4];
            let [a, b, kernel, user] = &mut t;
            // SAFETY: the pointers are to locals.
            unsafe { GetThreadTimes(GetCurrentThread(), a, b, kernel, user) }.unwrap();
            let ticks =
                |f: FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
            Duration::from_nanos((ticks(t[2]) + ticks(t[3])) * 100)
        };
        let (start, before) = (Instant::now(), used());
        while start.elapsed() < Duration::from_secs(secs) {
            // SAFETY: plain call.
            unsafe { MsgWaitForMultipleObjectsEx(None, 200, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
            pump();
        }
        used() - before
    }

    /// The recorder threads with a real window: what it shows, beside what Windows reports, and
    /// what it costs. Run it in a release build.
    #[test]
    #[ignore = "opens a window for four minutes and measures"]
    fn monitor_live() {
        const ASK: &str = "$c = Get-Counter '\\Processor Information(_Total)\\% Processor Time',\
            '\\Processor Information(_Total)\\% Processor Utility' -SampleInterval 1 -MaxSamples 10; \
            0..1 | % { $i = $_; ($c | % { $_.CounterSamples[$i].CookedValue } | \
            measure -Average).Average }; $o = Get-CimInstance Win32_OperatingSystem; \
            $o.TotalVisibleMemorySize - $o.FreePhysicalMemory; $o.TotalVisibleMemorySize; \
            (Get-CimInstance Win32_Process).Count";
        // SAFETY: plain calls for this thread; the hook ends with it.
        unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            SetWindowsHookExW(WH_CBT, Some(stay_behind), None, GetCurrentThreadId()).unwrap();
        }
        let dir = std::env::temp_dir().join(format!("taskcontrol-live-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let shared = Shared::new(Some(dir.clone()));
        let threads = crate::recorder::start(shared.clone());
        let report = |what: &str| {
            let (m, objects) = (memory(), gui_objects());
            println!(
                "{what}: {:.1} MB private bytes, {:.1} MB private working set, GDI and USER {objects:?}",
                mb(m.private),
                mb(m.private_ws)
            );
        };
        live_for(15);
        report("recorder alone");
        let open = || {
            let hwnd = window::Window::open(shared.clone(), None).expect("window");
            // As the controller passes them on.
            shared.ui_hwnd.store(hwnd.0 as isize, Relaxed);
            hwnd
        };
        let close = |hwnd| {
            shared.ui_hwnd.store(0, Relaxed);
            window::Window::close(hwnd);
            live_for(5);
            assert!(!shared.want_cores.load(Relaxed));
        };
        let press = |hwnd: HWND, id: u32| {
            let (w, l) = (WPARAM(id as usize), LPARAM(0));
            // SAFETY: plain call to a window of this thread.
            unsafe { SendMessageW(hwnd, window::WM_WIDGET, Some(w), Some(l)) };
        };
        // Memory first: pictures would add to it.
        for round in 1..=4 {
            let hwnd = open();
            live_for(5);
            report(&format!("{round}: window open 5 s, CPU tab"));
            for id in (TAB..TAB + 6).chain([TAB]) {
                press(hwnd, id);
                live_for(2);
            }
            report(&format!("{round}: after every tab"));
            press(hwnd, CORES);
            live_for(8);
            report(&format!("{round}: per-core view"));
            press(hwnd, CORES);
            live_for(8);
            report(&format!("{round}: back on the CPU graph"));
            close(hwnd);
            report(&format!("{round}: 5 s after closing"));
        }
        let hwnd = open();
        live_for(40);
        let shot = |name: &str| {
            let path = out_dir().join(format!("monitor-real-{name}.bmp"));
            println!("{}: {}", path.display(), screenshot(hwnd, &path));
        };
        shot("CPU");

        // One busy thread, while Windows is asked for 10 seconds.
        let stop = Arc::new(AtomicBool::new(false));
        let (busy, asked) = (stop.clone(), Instant::now());
        let burn = std::thread::spawn(move || while !busy.load(Relaxed) {});
        let ask = std::thread::spawn(|| {
            std::process::Command::new("powershell")
                .args(["-NoProfile", "-Command", ASK])
                .creation_flags(0x0800_0000) // no console window
                .output()
                .unwrap()
        });
        while !ask.is_finished() {
            live_for(1);
        }
        let took = asked.elapsed().as_secs() as usize;
        stop.store(true, Relaxed);
        burn.join().unwrap();
        let out = ask.join().unwrap();
        let windows: Vec<f64> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| l.trim().replace(',', ".").parse().ok())
            .collect();
        println!("Windows: CPU time %, utility %, KiB in use, KiB total, processes: {windows:?}");
        let cpu: Vec<u64> = {
            let live = lock(&shared.live);
            let rows = live.ring.iter().rev().take(took);
            rows.filter_map(|r| r.sys.v[S_CPU]).collect()
        };
        let mean = cpu.iter().sum::<u64>() as f64 / cpu.len() as f64 / 100.0;
        println!("ours: CPU {mean:.2}% on average over the same {took} s");
        window::with_ui(hwnd, |ui| {
            for w in &ui.widgets {
                println!("  {:?} {:?} {:?}", w.role, w.name, w.value);
            }
        })
        .unwrap();

        println!("CPU tab: {:?} of UI thread CPU in 30 s", live_for(30));
        for (m, name) in TABS.into_iter().filter(|t| shown(t.0)) {
            press(hwnd, TAB + m as u32);
            live_for(2);
            shot(name);
        }
        press(hwnd, TAB);
        press(hwnd, CORES);
        live_for(5);
        assert!(shared.want_cores.load(Relaxed));
        println!("per-core view: {:?} of UI thread CPU in 20 s", live_for(20));
        shot("cores");
        // The same data off-screen, in case nothing can be copied from the window.
        let mut m = Monitor::new(shared.clone());
        picture(
            "real-data",
            &mut m,
            DEFAULT,
            100,
            &resolve(Mode::Light, Accent::Teal),
        );
        drop(m);
        close(hwnd);
        println!("notices: {:?}", lock(&shared.notices));
        threads.stop();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Every thread of the recorder and the window at rest on the CPU tab, as `--measure` says it.
    #[test]
    #[ignore = "opens a window for two minutes and measures; release build"]
    fn monitor_cost() {
        // SAFETY: plain calls for this thread; the hook ends with it.
        let main = unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            SetWindowsHookExW(WH_CBT, Some(stay_behind), None, GetCurrentThreadId()).unwrap();
            GetCurrentThreadId()
        };
        let dir = std::env::temp_dir().join(format!("taskcontrol-cost-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let shared = Shared::new(Some(dir.clone()));
        let threads = crate::recorder::start(shared.clone());
        live_for(10);
        let hwnd = window::Window::open(shared.clone(), None).expect("window");
        shared.ui_hwnd.store(hwnd.0 as isize, Relaxed);
        let mut meter = crate::measure::Meter::new(main);
        let tab = |meter: &mut crate::measure::Meter, measure: Measure| {
            let (w, l) = (WPARAM((TAB + measure as u32) as usize), LPARAM(0));
            // SAFETY: plain call to a window of this thread.
            unsafe { SendMessageW(hwnd, window::WM_WIDGET, Some(w), Some(l)) };
            live_for(5);
            meter.line();
        };
        tab(&mut meter, Measure::Procs);
        for n in 1..=3 {
            live_for(20);
            println!("processes, {} s: {}", n * 20, meter.line());
        }
        tab(&mut meter, Measure::Cpu);
        for n in 1..=5 {
            live_for(20);
            println!("{} s: {}", n * 20, meter.line());
        }
        for (what, id) in [("per-core view", CORES), ("back on the graph", CORES)] {
            // SAFETY: plain call to a window of this thread.
            unsafe {
                SendMessageW(
                    hwnd,
                    window::WM_WIDGET,
                    Some(WPARAM(id as usize)),
                    Some(LPARAM(0)),
                )
            };
            live_for(10);
            println!("{what}: {}", meter.line());
        }
        for (what, id) in [("per-core view", CORES), ("back on the graph", CORES)] {
            let (w, l) = (WPARAM(id as usize), LPARAM(0));
            // SAFETY: plain call to a window of this thread.
            unsafe { SendMessageW(hwnd, window::WM_WIDGET, Some(w), Some(l)) };
            live_for(10);
            println!("{what}: {}", meter.line());
        }
        shared.ui_hwnd.store(0, Relaxed);
        window::Window::close(hwnd);
        live_for(5);
        println!("closed: {}", meter.line());
        threads.stop();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Draws the screen as the window does, without title and navigation bar, and checks that
    /// no two widgets overlap.
    pub(crate) fn picture(name: &str, m: &mut Monitor, size: (f32, f32), zoom: u32, t: &Theme) {
        let s = zoom as f32 / 100.0;
        let px = |v: f32| (v * s) as u32;
        let mut g = Gfx::offscreen(px(size.0), px(size.1), 96.0 * s).expect("gfx");
        let mut ui = Ui::default();
        let r = rect(0.0, 44.0, size.0, size.1 - 116.0);
        for _ in 0..2 {
            let (w, h) = size;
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
            }
            assert!(!g.end(), "{name}: lost target");
        }
        if ui.menu.is_none() {
            for (i, a) in ui.widgets.iter().enumerate() {
                let (ar, what) = (a.rect, format!("{name}: {a:?}"));
                assert!(ar.x >= 0.0 && ar.x + ar.w <= size.0, "{what}");
                assert!(ar.y >= r.y && ar.y + ar.h <= r.y + r.h, "{what}");
                assert!(!a.name.is_empty(), "{what}");
                for b in &ui.widgets[i + 1..] {
                    assert_ne!(a.id, b.id, "{what}");
                    let apart = ar.x + ar.w <= b.rect.x + 0.01
                        || b.rect.x + b.rect.w <= ar.x + 0.01
                        || ar.y + ar.h <= b.rect.y + 0.01
                        || b.rect.y + b.rect.h <= ar.y + 0.01;
                    assert!(apart, "{what} over {b:?}");
                }
            }
        }
        let path = out_dir().join(format!("monitor-{name}.bmp"));
        g.save_bmp(&path);
        println!("{}", path.display());
    }

    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn monitor_visual() {
        let light = resolve(Mode::Light, Accent::Teal);
        let dark = resolve(Mode::Dark, Accent::Teal);
        let busy = || Monitor::new(shared(busy_rows(300)));
        // The rows made up here have no temperature and no watts.
        let tabs = || TABS.into_iter().take(6);
        for (measure, name) in tabs() {
            let mut m = busy();
            open(&mut m, measure);
            picture(&format!("light-{name}"), &mut m, DEFAULT, 100, &light);
            picture(&format!("light-{name}-150"), &mut m, DEFAULT, 150, &light);
            picture(&format!("light-{name}-max"), &mut m, LARGE, 100, &light);
            if matches!(measure, Measure::Cpu | Measure::Mem) {
                picture(&format!("dark-{name}"), &mut m, DEFAULT, 100, &dark);
                picture(&format!("dark-{name}-150"), &mut m, DEFAULT, 150, &dark);
            }
            if matches!(measure, Measure::Disk | Measure::Gpu) {
                m.on_event(&Event::Action(DEVICE));
                picture(&format!("light-{name}-menu"), &mut m, DEFAULT, 100, &light);
                let id = if measure == Measure::Disk { 1 } else { 3 };
                m.on_event(&Event::Action(DEVICE_ALL + id));
                picture(&format!("light-{name}-one"), &mut m, SMALLEST, 100, &light);
            }
        }

        // The longest values, in the smallest window.
        let mut long = row(T0, 10_000);
        for (i, v) in [
            (S_MEM, 32 * GB),
            (S_COMMIT_KB, 1000 * GB),
            (S_DISK_R, 1022 << 20),
            (S_DISK_W, 1 << 20),
            (S_DISK_ACT, 9990),
            (S_GPU, 9990),
            (S_VRAM, 1023 * GB),
            (S_VRAM_TOTAL, 1023 * GB),
            (S_NET_RX, 1022 << 20),
            (S_NET_TX, 1 << 20),
            (S_PROCS, 12_345),
            (S_THREADS, 123_456),
            (S_HANDLES, 12_345_678),
            (S_CPU_TEMP, 1150),
            (S_E_CPU, 12_000),
        ] {
            long.sys.v[i] = Some(v);
        }
        for (measure, name) in TABS {
            let mut m = Monitor::new(shared([long.clone()]));
            lock(&m.shared.live).details.uptime_s = Some(400 * 86_400);
            m.on_event(&Event::Tick);
            open(&mut m, measure);
            picture(&format!("small-{name}-long"), &mut m, SMALLEST, 100, &light);
        }

        picture("empty", &mut Monitor::new(shared([])), DEFAULT, 100, &light);
        let mut m = Monitor::new(shared([row(T0, 4200)]));
        picture("one-point", &mut m, DEFAULT, 100, &light);
        let gap = busy_rows(300)
            .into_iter()
            .map(|r| {
                if (100..180).contains(&(r.t - T0)) {
                    unknown(r.t)
                } else {
                    r
                }
            })
            .collect::<Vec<_>>();
        picture("gap", &mut Monitor::new(shared(gap)), DEFAULT, 100, &light);
        for (n, size) in [(2, SMALLEST), (2, DEFAULT), (10, SMALLEST), (10, DEFAULT)] {
            let mut m = busy();
            lock(&m.shared.notices).extend(every_notice().into_iter().take(n));
            let name = format!("banners-{n}-{}", size.0);
            picture(&name, &mut m, size, 100, &light);
            picture(&format!("{name}-dark"), &mut m, size, 100, &dark);
        }
        for n in [4usize, 16, 32, 64, 128] {
            let mut m = busy();
            m.on_event(&Event::Action(CORES));
            picture(&format!("cores-{n}-first"), &mut m, SMALLEST, 100, &light);
            for i in 0..80usize {
                let use_of = |c: usize| (c * 997 + i * (c % 7) * 131) % 10_001;
                lock(&m.shared.live).details.cores = (0..n).map(|c| use_of(c) as u16).collect();
                tick(&mut m, row(T0 + 300 + i as i64, 3000));
            }
            picture(&format!("cores-{n}"), &mut m, DEFAULT, 100, &light);
            picture(&format!("cores-{n}-dark"), &mut m, DEFAULT, 150, &dark);
            picture(&format!("cores-{n}-small"), &mut m, SMALLEST, 100, &light);
            picture(&format!("cores-{n}-max"), &mut m, LARGE, 100, &light);
            if n == 128 {
                picture("contrast-cores", &mut m, DEFAULT, 100, &contrast());
            }
        }
        let mut m = busy();
        lock(&m.shared.notices).push(Notice::DiskLow);
        picture("contrast", &mut m, DEFAULT, 100, &contrast());
        open(&mut m, Measure::Gpu);
        picture("contrast-GPU", &mut m, SMALLEST, 100, &contrast());

        // Ranges as T17 will set them.
        for (span, name) in [(10_800, "3h"), (3 * DAY, "3d"), (30 * DAY, "30d")] {
            let mut m = busy();
            m.set_view(View {
                range: Range::Live(span),
                ..m.view
            });
            let (from, to) = m.visible();
            let step = if span > 10_800 { 60 } else { 1 };
            let bucket = span / 700;
            let pts = (0..700i64).map(|i| Pt {
                t: from + i * bucket,
                avg: 1500.0 + 1000.0 * ((i / 9) % 5) as f64,
                peak: 6000.0,
                n: bucket as u32,
            });
            m.set_points(pts.filter(|p| p.t < to - 20).collect(), step);
            picture(&format!("live-{name}"), &mut m, DEFAULT, 100, &light);
        }
    }
}
