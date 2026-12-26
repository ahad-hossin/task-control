//! Period button, time menu, range slider, zoom, pin, tooltip. T17.
//!
//! The functions below are called by `Monitor`; when and in which order is in `monitor.rs`.
//!
//! **Period and part.** `State::whole` is the period chosen in the menu. While a part of it is
//! shown, `State::back` keeps the period as it was at that time, for the slider and for "Zoom
//! Out"; the part itself is always a fixed range.
//!
//! **When the database is asked.** Only for a range that starts before the live ring does. One
//! question is `Query::Bounds`, which says what level to use, and then `Query::Graph`. That
//! happens when the view changes, and again at a tick when
//!
//! - a live range has moved on by a tenth of its length (3 hours: every 18 minutes, 1 day: every
//!   2.4 hours). Until then `Monitor` adds each new row by itself;
//! - "All time" has grown by a hundredth, at the soonest after 10 seconds;
//! - the clock has gone back, or the graph has become much wider or narrower;
//! - the last answer was `Failed`: after 2, 4, 8 ... 64 seconds.
//!
//! **Keys.** On the graph: Left and Right move the pinned moment, with Ctrl ten points at a time,
//! Home and End go to the first and last point, Enter pins the newest moment or unpins. On the
//! slider: Left and Right move the frame, Shift moves its right edge, Ctrl its left edge, Home
//! and End go to the ends, Enter zooms in on the middle. In the custom fields: Enter applies.
//! Esc closes the custom fields, or else unpins, or else zooms out.

use std::mem::take;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use windows::Win32::UI::Input::KeyboardAndMouse::{
    VIRTUAL_KEY, VK_A, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_RETURN, VK_RIGHT,
};

use crate::db::pick_level;
use crate::model::*;
use crate::recorder::{lock, Query, Reply};
use crate::rollup::reconstruct;
use crate::ui::gfx::{Align, Font, Gfx, Rect};
use crate::ui::graph::{self, Pt};
use crate::ui::monitor::{value, value_text, Monitor, Part, View, GRAPH, LIVE, TIMEBAR_IDS};
use crate::ui::theme::{Color, Theme};
use crate::ui::widgets::{
    high_contrast_theme, inside, popup, Event, Menu, MenuItem, Role, TextBox, Ui, Widget,
};
use crate::ui::{fmt, graph::plot_rect};

/// Visible time range. Times are Unix seconds UTC.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Range {
    /// The last `secs` seconds, following the clock.
    Live(i64),
    /// From and to.
    Fixed(i64, i64),
}

const PERIOD: u32 = TIMEBAR_IDS.start + 1;
const ZOOM_OUT: u32 = TIMEBAR_IDS.start + 2;
const RETURN: u32 = TIMEBAR_IDS.start + 3;
const FROM: u32 = TIMEBAR_IDS.start + 4;
const TO: u32 = TIMEBAR_IDS.start + 5;
const SHOW: u32 = TIMEBAR_IDS.start + 6;
const CANCEL: u32 = TIMEBAR_IDS.start + 7;
const ERROR: u32 = TIMEBAR_IDS.start + 8;
/// Action of the graph and of the mark on it: pins the newest moment, or unpins.
pub const PIN: u32 = TIMEBAR_IDS.start + 9;
/// The slider has this ID or the next one. Screen readers are told of a new focus but not of a
/// new value, so each move by key goes to the other one.
const SLIDER: u32 = TIMEBAR_IDS.start + 10;
/// Actions of the menu: this plus the place in `PERIODS`.
const PICK: u32 = TIMEBAR_IDS.start + 0x20;
/// The mark of a pinned moment: this plus the lower bits of its time. Each moment is a widget of
/// its own, so that a screen reader says the one the arrow keys get to.
const MOMENT: u32 = TIMEBAR_IDS.start + 0x8000;

const DAY: i64 = 86_400;
/// The shortest range that can be zoomed to, in seconds.
const MIN_SECS: i64 = 10;
/// A drag shorter than this, in DIPs, is a click.
const CLICK: f32 = 4.0;
/// At most one hover query in this time.
const HOVER_EVERY: Duration = Duration::from_millis(80);
/// Apps named in the tooltip.
const TOP: usize = 5;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Period {
    Min5,
    Hours3,
    Day1,
    Days3,
    Days30,
    Year1,
    AllTime,
    Custom,
}

const PERIODS: [(Period, &str); 8] = [
    (Period::Min5, "5 minutes"),
    (Period::Hours3, "3 hours"),
    (Period::Day1, "1 day"),
    (Period::Days3, "3 days"),
    (Period::Days30, "30 days"),
    (Period::Year1, "1 year"),
    (Period::AllTime, "All time"),
    (Period::Custom, "Custom"),
];

impl Period {
    /// `None` for the two without a length of their own.
    fn secs(self) -> Option<i64> {
        Some(match self {
            Period::Min5 => 300,
            Period::Hours3 => 10_800,
            Period::Day1 => DAY,
            Period::Days3 => 3 * DAY,
            Period::Days30 => 30 * DAY,
            Period::Year1 => 365 * DAY,
            Period::AllTime | Period::Custom => return None,
        })
    }

    fn label(self) -> &'static str {
        PERIODS.iter().find(|p| p.0 == self).map_or("", |p| p.1)
    }
}

/// From and to of a period that ends now. `bounds` is the oldest and newest time stored.
///
/// "All time" starts at the oldest and is at least 5 minutes long, also with nothing stored, or
/// with only rows from the future, which a clock that was set back leaves behind.
pub fn period_range(p: Period, now: i64, bounds: Option<(i64, i64)>) -> (i64, i64) {
    let secs = match (p.secs(), bounds) {
        (Some(secs), _) => secs,
        (None, Some((oldest, _))) => now.saturating_sub(oldest).max(300),
        (None, None) => 300,
    };
    (now.saturating_sub(secs), now)
}

/// The part of `range` between `x0` and `x1` on a graph `width` wide, in either order. The ends
/// may lie outside. `None` for a drag so short that it is a click, or with no part of it inside.
pub fn zoom(range: (i64, i64), x0: f32, x1: f32, width: f32) -> Option<(i64, i64)> {
    if (x1 - x0).abs() < CLICK {
        return None;
    }
    let (a, b) = (x0.min(x1).max(0.0), x0.max(x1).min(width));
    let part = slider_to_range(range, (a.into(), b.into()), width.into());
    (a < b).then(|| within(range, part))
}

/// The times at two places on a slider `w` wide that stands for `whole`.
pub fn slider_to_range(whole: (i64, i64), x: (f64, f64), w: f64) -> (i64, i64) {
    let len = whole.1 as f64 - whole.0 as f64;
    let at = |x: f64| {
        whole
            .0
            .saturating_add((x / w.max(1.0) * len).round() as i64)
    };
    (at(x.0), at(x.1))
}

/// Where `range` begins and ends on that slider.
pub fn range_to_slider(whole: (i64, i64), range: (i64, i64), w: f64) -> (f64, f64) {
    let len = (whole.1 as f64 - whole.0 as f64).max(1.0);
    let at = |t: i64| ((t as f64 - whole.0 as f64) / len).clamp(0.0, 1.0) * w;
    (at(range.0), at(range.1))
}

/// `part` moved and stretched so that it is not too short and lies in `whole`.
fn within(whole: (i64, i64), part: (i64, i64)) -> (i64, i64) {
    let most = whole.1.saturating_sub(whole.0).max(1);
    let len = part.1.saturating_sub(part.0);
    let more = (MIN_SECS - len).max(0);
    let len = len.max(MIN_SECS).min(most);
    let from = part.0.saturating_sub(more / 2);
    let from = from.min(whole.1.saturating_sub(len)).max(whole.0);
    (from, from.saturating_add(len))
}

/// The chosen period while a part of it is shown.
struct Back {
    span: (i64, i64),
    pts: Vec<Pt>,
    step: i64,
    measure: Measure,
    /// `pts` are those of another measure or device.
    stale: bool,
}

/// What the mouse is dragging.
enum Drag {
    /// Over the graph, from `x0` on, which was at time `t`.
    Select { t: i64, x0: f32, x: f32 },
    /// The frame of the slider.
    Frame {
        grip: Grip,
        x0: f32,
        start: (i64, i64),
        range: (i64, i64),
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Grip {
    Left,
    Right,
    All,
}

/// The moment under the pointer, or the pinned one while it is moved by key.
struct Hover {
    /// `None` when it came from a key.
    x: Option<f32>,
    /// Of a point on the graph, or in a gap.
    t: i64,
    gap: bool,
}

/// What was running at a moment. `row` is `None` when that could not be found out.
struct Moment {
    t: i64,
    row: Option<(Row, Vec<Entry>)>,
}

/// The text boxes of a custom range.
#[derive(Default)]
struct Form {
    from: TextBox,
    to: TextBox,
    /// The box that is wrong, and why.
    error: Option<(u32, &'static str)>,
}

/// What the time bar keeps between frames: `Monitor::timebar`.
pub struct State {
    period: Period,
    whole: Range,
    back: Option<Back>,
    form: Option<Form>,
    /// Open the menu with the next frame.
    menu: bool,
    /// Give this widget the focus with the next frame.
    focus: Option<u32>,

    /// The question for the graph that has not been answered. The level is `None` for the bounds.
    pending: Option<(u64, Option<Level>)>,
    /// The same for the points in `back`.
    mini: Option<(u64, Level)>,
    /// `set_view` is called with the answer already on its way.
    settled: bool,
    /// Level of the points on the graph.
    level: Level,
    /// The database has not answered since the view changed: once it is known that it will not,
    /// the points are those of the ring.
    missing: bool,
    /// Time and width of the graph when it was last asked for.
    asked: (i64, f32),
    /// Ticks until it is asked again, and how many it was the last time.
    retry: (u32, u32),
    /// An answer other than `Failed` has come.
    worked: bool,
    /// Why there is no history.
    note: Option<&'static str>,

    hover: Option<Hover>,
    moment: Option<Moment>,
    /// The question for a moment that has not been answered, and its time.
    moment_asked: Option<(u64, i64)>,
    moment_at: Option<Instant>,

    drag: Option<Drag>,
    /// What the mouse button went down on.
    down: Option<u32>,
    /// The next action of the graph or the slider only repeats a click already dealt with.
    clicked: bool,
    /// Moves of the slider by key.
    moves: u32,
    /// Slider, the part of it with the mini graph, and the mark, as last drawn.
    slider: Rect,
    track: Rect,
    mark: Rect,
}

impl Default for State {
    fn default() -> State {
        State {
            period: Period::Min5,
            whole: LIVE,
            back: None,
            form: None,
            menu: false,
            focus: None,
            pending: None,
            mini: None,
            settled: false,
            level: Level::S1,
            missing: false,
            asked: (0, 0.0),
            retry: (0, 0),
            worked: false,
            note: None,
            hover: None,
            moment: None,
            moment_asked: None,
            moment_at: None,
            drag: None,
            down: None,
            clicked: false,
            moves: 0,
            slider: Rect::default(),
            track: Rect::default(),
            mark: Rect::default(),
        }
    }
}

impl State {
    /// True while the points for the graph are on their way.
    pub fn waiting(&self) -> bool {
        self.pending.is_some()
    }
}

// --- Asking for points ---

/// The live ring reaches back to `from`, or as far as the 5 minute view needs.
fn in_ring(m: &Monitor, from: i64) -> bool {
    let live = lock(&m.shared.live);
    live.ring.front().is_some_and(|r| r.t <= from)
}

fn graph_in_ring(m: &Monitor) -> bool {
    matches!(m.view.range, Range::Live(..=300)) || in_ring(m, m.visible().0)
}

/// "All time" is shown, whose start is known only to the database.
fn grows(st: &State) -> bool {
    st.period == Period::AllTime && st.back.is_none()
}

/// The ring is not enough for what is shown.
fn needs_db(m: &Monitor) -> bool {
    let stale = m.timebar.back.as_ref().filter(|b| b.stale);
    grows(&m.timebar) || !graph_in_ring(m) || stale.is_some_and(|b| !in_ring(m, b.span.0))
}

/// Gets the points for a changed view.
fn load(m: &mut Monitor) {
    let st = &mut m.timebar;
    (st.pending, st.mini, st.note, st.retry) = (None, None, None, (0, 0));
    st.missing = true;
    if needs_db(m) {
        ask_bounds(m);
    } else {
        ask_points(m, [None; 3]);
    }
}

fn ask_bounds(m: &mut Monitor) {
    match m.ask(Part::Timebar, Query::Bounds) {
        Some(id) => m.timebar.pending = Some((id, None)),
        None => failed(m),
    }
}

/// Asks for what the ring does not have and takes the rest from there.
fn ask_points(m: &mut Monitor, oldest: [Option<i64>; 3]) {
    let width = plot_rect(m.layout.graph).w;
    m.timebar.pending = None;
    m.timebar.asked = (m.now(), width);
    if graph_in_ring(m) {
        (m.timebar.level, m.timebar.missing) = (Level::S1, false);
        (m.timebar.note, m.timebar.retry) = (None, (0, 0));
    } else {
        match ask_graph(m, m.visible(), width, oldest) {
            Some((id, level)) => m.timebar.pending = Some((id, Some(level))),
            None => failed(m),
        }
    }
    let Some(span) = m.timebar.back.as_ref().filter(|b| b.stale).map(|b| b.span) else {
        return;
    };
    if in_ring(m, span.0) {
        set_mini(m, Vec::new(), Level::S1);
    } else {
        m.timebar.mini = ask_graph(m, span, m.timebar.track.w, oldest);
    }
}

fn ask_graph(
    m: &mut Monitor,
    (from, to): (i64, i64),
    width: f32,
    oldest: [Option<i64>; 3],
) -> Option<(u64, Level)> {
    let level = pick_level(from, to, oldest);
    let query = Query::Graph {
        level,
        // The step that `from` lies in began before it.
        from: from - from.rem_euclid(level.secs()),
        to,
        buckets: width.max(1.0) as u32,
        measure: m.view.measure,
        device: m.view.device,
    };
    Some((m.ask(Part::Timebar, query)?, level))
}

fn set_mini(m: &mut Monitor, pts: Vec<Pt>, level: Level) {
    let Some(span) = m.timebar.back.as_ref().map(|b| b.span) else {
        return;
    };
    let mark = |t| Pt { t, ..Pt::default() };
    let end = |p: &Pt| p.t.saturating_add(p.n.into());
    let mut out = vec![mark(span.0)];
    out.extend(m.in_unit(pts));
    let have = out.last().map_or(span.0, end);
    let view = m.view;
    let shared = m.shared.clone();
    for row in &lock(&shared.live).ring {
        if (have..span.1).contains(&row.t) {
            out.extend(value(&view, row).map(|v| Pt {
                t: row.t,
                avg: v,
                peak: v,
                n: 1,
            }));
        }
    }
    out.push(mark(span.1));
    for p in &mut out {
        p.t = p.t.max(span.0); // the step it starts in
    }
    if let Some(b) = &mut m.timebar.back {
        (b.pts, b.step) = (out, level.secs());
        (b.measure, b.stale) = (view.measure, false);
    }
}

/// There is no answer. What the ring has is shown, and the question is asked again later.
fn failed(m: &mut Monitor) {
    let st = &mut m.timebar;
    st.pending = None;
    if st.missing {
        st.level = Level::S1;
    }
    let next = (st.retry.1 * 2).clamp(2, 64);
    st.retry = (next, next);
    st.note = Some(if !m.shared.recording.load(Relaxed) {
        "History is off"
    } else if st.worked {
        "History could not be read"
    } else {
        "History is being opened"
    });
    no_mini(m);
    let st = &m.timebar;
    // Points that are there stay, but "All time" that was never found is 5 minutes.
    if grows(st) && m.view.range != st.whole {
        let range = st.whole;
        settle_view(m, range);
    }
}

/// There is no answer for the slider either: it shows what the ring has until the next question.
fn no_mini(m: &mut Monitor) {
    if m.timebar.back.as_ref().is_some_and(|b| b.stale) {
        set_mini(m, Vec::new(), Level::S1);
        if let Some(b) = &mut m.timebar.back {
            b.stale = true;
        }
    }
}

/// Changes the range without asking for its points.
fn settle_view(m: &mut Monitor, range: Range) {
    m.timebar.settled = true;
    m.set_view(View { range, ..m.view });
    m.timebar.settled = false;
}

/// The answer to a query asked with `Part::Timebar`. True when the screen must be redrawn.
pub fn on_reply(m: &mut Monitor, id: u64, reply: Reply) -> bool {
    let st = &mut m.timebar;
    if let Some((_, t)) = st.moment_asked.filter(|q| q.0 == id) {
        st.moment_asked = None;
        let wanted = st.hover.as_ref().is_some_and(|h| h.t == t);
        if wanted {
            let row = match reply {
                Reply::Moment(row) => row,
                _ => None,
            };
            let row = row.or_else(|| from_ring(m, t, false));
            m.timebar.moment = Some(Moment { t, row });
        }
        look(m);
        return wanted;
    }
    if let Some((_, level)) = st.mini.filter(|q| q.0 == id) {
        st.mini = None;
        match reply {
            Reply::Graph(pts) => set_mini(m, pts, level),
            _ => no_mini(m),
        }
        return true;
    }
    let Some((_, level)) = st.pending.filter(|q| q.0 == id) else {
        return false; // a later question has taken its place
    };
    match (reply, level) {
        (Reply::Bounds(bounds), None) => {
            if grows(st) {
                let oldest = bounds.iter().flatten().map(|b| b.0).min();
                let newest = bounds.iter().flatten().map(|b| b.1).max();
                let now = m.now();
                let (from, to) = period_range(Period::AllTime, now, oldest.zip(newest));
                let range = Range::Live(to - from);
                m.timebar.whole = range;
                settle_view(m, range);
            }
            ask_points(m, bounds.map(|b| b.map(|b| b.0)));
        }
        (Reply::Graph(pts), Some(level)) => {
            (st.pending, st.level, st.worked) = (None, level, true);
            st.missing = false;
            (st.note, st.retry) = (None, (0, 0));
            m.set_points(pts, level.secs());
        }
        _ => failed(m),
    }
    drive(m);
    true
}

/// `m.view` has changed from `old`, whoever changed it.
pub fn view_changed(m: &mut Monitor, old: &View) {
    let view = m.view;
    let st = &mut m.timebar;
    if view.range != old.range && st.hover.as_ref().is_some_and(|h| h.x.is_some()) {
        st.hover = None; // something else is under the pointer now
    }
    if st.settled {
        return;
    }
    let part = matches!(view.range, Range::Fixed(..)) && st.back.is_some();
    if view.range != old.range && !part {
        // Also when it was not the time bar that changed it.
        if view.range != st.whole {
            let is = |p: &&(Period, &str)| Some(view.range) == p.0.secs().map(Range::Live);
            st.period = PERIODS.iter().find(is).map_or(Period::Custom, |p| p.0);
            st.whole = view.range;
        }
        st.back = None;
    }
    let what = |v: &View| (v.measure, v.device);
    if what(&view) != what(old) {
        if let Some(b) = &mut st.back {
            b.stale = true;
        }
    }
    if what(&view) != what(old) || view.range != old.range {
        load(m);
    }
}

fn tick(m: &mut Monitor) -> bool {
    let now = m.now();
    let width = plot_rect(m.layout.graph).w;
    let live = matches!(m.view.range, Range::Live(_));
    let (from, to) = m.visible();
    let st = &mut m.timebar;
    let mut again = false;
    if st.retry.0 > 0 {
        st.retry.0 -= 1;
        again = st.retry.0 == 0;
    } else if st.pending.is_none() {
        let len = to.saturating_sub(from);
        let part = if grows(st) {
            (len / 100).max(MIN_SECS)
        } else {
            len / 10
        };
        let (at, wide) = st.asked;
        let resized = !(0.5..1.25).contains(&(width / wide.max(1.0)));
        again = resized || live && (now < at || now - at >= part);
    }
    if again && needs_db(m) {
        ask_bounds(m);
    }
    // The graph moves on under a pointer that rests. Only the ring is read for that.
    let x = m.timebar.hover.as_ref().and_then(|h| h.x);
    let next = x.and_then(|x| hover_at(m, x));
    if let Some(next) = next.filter(|h| h.gap || in_ring(m, h.t)) {
        m.timebar.hover = Some(next);
    }
    look(m);
    false
}

// --- The moment under the pointer ---

/// The point that the graph shows at time `t`, by the same rule for gaps as `graph::draw`.
fn point_at(pts: &[Pt], step: i64, t: i64) -> Option<&Pt> {
    let next = pts.partition_point(|p| p.t <= t);
    let p = pts[..next].iter().rfind(|p| p.n > 0)?;
    let end = p.t.saturating_add(i64::from(p.n).max(step));
    let next = pts[next..].iter().find(|p| p.n > 0);
    let joined = next.is_some_and(|n| n.t.saturating_sub(end) <= step);
    (joined || t < end).then_some(p)
}

fn point(m: &Monitor, t: i64) -> Option<&Pt> {
    point_at(m.points(), m.timebar.level.secs(), t)
}

fn hover_at(m: &Monitor, x: f32) -> Option<Hover> {
    let t = m.time_at(x)?;
    let p = point(m, t);
    Some(Hover {
        x: Some(x),
        t: p.map_or(t, |p| p.t),
        gap: p.is_none(),
    })
}

/// The row of time `t` with its complete app list, as `Db::moment` gives it. `None` when the ring
/// does not have it, or, if `complete`, no full list before it: then only active apps are known.
fn from_ring(m: &Monitor, t: i64, complete: bool) -> Option<(Row, Vec<Entry>)> {
    let mut live = lock(&m.shared.live);
    let at = live.ring.iter().rposition(|r| r.t == t)?;
    let rows = &live.ring.make_contiguous()[at.saturating_sub(60)..=at];
    // The second byte of a packed list has the flag for a full one: no need to unpack them all.
    let full = |r: &Row| r.apps.get(1).is_some_and(|flags| flags & 1 == 1);
    let from = match rows.iter().rposition(full) {
        None if complete => return None,
        from => from.unwrap_or(0),
    };
    let apps = reconstruct(&rows[from..], true).pop()?;
    let last = rows.last()?;
    let row = Row {
        t,
        sys: last.sys.clone(),
        dev: last.dev.clone(),
        apps: Vec::new(),
    };
    Some((row, apps))
}

/// Finds out what ran at the moment under the pointer, if that is not known yet.
fn look(m: &mut Monitor) {
    let st = &m.timebar;
    let Some(t) = st.hover.as_ref().filter(|h| !h.gap).map(|h| h.t) else {
        return;
    };
    if st.moment.as_ref().is_some_and(|known| known.t == t) {
        return;
    }
    if let Some(row) = from_ring(m, t, true) {
        m.timebar.moment = Some(Moment { t, row: Some(row) });
        return;
    }
    // Asked again with the next move, answer or tick.
    let soon = st.moment_at.is_some_and(|at| at.elapsed() < HOVER_EVERY);
    if st.moment_asked.is_some() || soon {
        return;
    }
    let level = st.level;
    match m.ask(Part::Timebar, Query::Moment { level, t }) {
        Some(id) => {
            m.timebar.moment_asked = Some((id, t));
            m.timebar.moment_at = Some(Instant::now());
        }
        None => {
            let row = from_ring(m, t, false);
            m.timebar.moment = Some(Moment { t, row });
        }
    }
}

// --- Changing what is shown ---

fn pick(m: &mut Monitor, period: Period) {
    let st = &mut m.timebar;
    if period == Period::Custom {
        let (from, to) = m.visible();
        let filled = |t: i64| {
            let mut b = TextBox::default();
            b.text = local_text(t);
            // Selected, so that typing replaces it.
            b.on_event(&Event::Key {
                vk: VK_A.0,
                ctrl: true,
                shift: false,
            });
            b
        };
        let st = &mut m.timebar;
        st.form = Some(Form {
            from: filled(from),
            to: filled(to),
            error: None,
        });
        st.focus = Some(FROM);
        return;
    }
    (st.form, st.back, st.period) = (None, None, period);
    match period.secs() {
        Some(secs) => {
            st.whole = Range::Live(secs);
            let range = st.whole;
            m.set_view(View { range, ..m.view });
        }
        // The range comes with the bounds. Until then the old one is shown.
        None => {
            st.whole = LIVE;
            load(m);
        }
    }
}

/// Shows a part of the period.
fn show_part(m: &mut Monitor, part: (i64, i64)) {
    if m.timebar.back.is_none() {
        // While points are on their way, those on the graph are of something else.
        let stale = m.timebar.waiting();
        let back = Back {
            span: m.visible(),
            pts: m.points().to_vec(),
            step: m.timebar.level.secs(),
            measure: m.view.measure,
            stale,
        };
        m.timebar.back = Some(back);
    }
    let (from, to) = within(span(m), part);
    m.set_view(View {
        range: Range::Fixed(from, to),
        ..m.view
    });
}

fn zoom_out(m: &mut Monitor) -> bool {
    if m.timebar.back.take().is_none() {
        return false;
    }
    let range = m.timebar.whole;
    m.set_view(View { range, ..m.view });
    true
}

/// Shows a part of the period, or the period when that is all of it.
fn settle(m: &mut Monitor, part: (i64, i64)) {
    if within(span(m), part) == span(m) {
        zoom_out(m);
    } else {
        show_part(m, part);
    }
}

/// From and to of the slider.
fn span(m: &Monitor) -> (i64, i64) {
    m.timebar.back.as_ref().map_or(m.visible(), |b| b.span)
}

/// Lets the graph follow the frame that is being dragged, one answer at a time.
fn drive(m: &mut Monitor) {
    if let Some(Drag::Frame { range, .. }) = m.timebar.drag {
        let same = range == m.visible() || (m.timebar.back.is_none() && range == span(m));
        if !same && !m.timebar.waiting() {
            show_part(m, range);
        }
    }
}

fn set_pin(m: &mut Monitor, pinned: Option<i64>) -> bool {
    m.set_view(View { pinned, ..m.view })
}

fn return_to_live(m: &mut Monitor) {
    set_pin(m, None);
    match m.timebar.whole {
        Range::Live(_) => _ = zoom_out(m),
        Range::Fixed(..) => pick(m, Period::Min5),
    }
}

fn apply_form(m: &mut Monitor) {
    let now = m.now();
    let Some(form) = &mut m.timebar.form else {
        return;
    };
    match custom_range(&form.from.text, &form.to.text, now) {
        Ok((from, to)) => {
            let st = &mut m.timebar;
            let range = Range::Fixed(from, to);
            (st.form, st.back, st.period, st.whole) = (None, None, Period::Custom, range);
            m.set_view(View { range, ..m.view });
        }
        Err(error) => {
            form.error = Some(error);
            m.timebar.focus = Some(error.0);
        }
    }
}

/// Reads the two boxes. The error names the box that is wrong.
fn custom_range(from: &str, to: &str, now: i64) -> Result<(i64, i64), (u32, &'static str)> {
    let read = |id: u32, text: &str| {
        let text = text.trim();
        // An hour that comes twice when clocks go back counts as a whole.
        let t = fmt::parse_local(text).ok_or((id, wrong(text)))?;
        let twins = [-3600, -1800, 1800, 3600].map(|d| t + d);
        let same = twins.into_iter().filter(|t| local_text(*t) == text);
        let all = same.chain([t]);
        let t = if id == FROM { all.min() } else { all.max() };
        let t = t.unwrap_or_default();
        if t > now {
            return Err((id, "This time is still to come"));
        }
        Ok(t)
    };
    let (from, to) = (read(FROM, from)?, read(TO, to)?);
    if to <= from {
        return Err((TO, "The end must be later than the start"));
    }
    Ok((from, to))
}

/// Why `parse_local` does not take `text`.
fn wrong(text: &str) -> &'static str {
    let shape = |c: char| if c.is_ascii_digit() { '0' } else { c };
    if text.chars().map(shape).collect::<String>() != "0000-00-00 00:00" {
        return "Write it like 2026-12-26 14:30";
    }
    let (day, time) = text.split_at(10);
    // At 12:00 no clock changes.
    if fmt::parse_local(&format!("{day} 12:00")).is_none() {
        "There is no such date"
    } else if &time[1..3] > "23" || &time[4..] > "59" {
        "There is no such time"
    } else {
        "Clocks went forward and skipped this time"
    }
}

/// `t` as the custom fields have it.
fn local_text(t: i64) -> String {
    format!("{} {}", fmt::axis_time(t, i64::MAX), fmt::axis_time(t, DAY))
}

// --- Events ---

/// True when the screen must be redrawn. For a `Key`, also that nobody else shall use it.
pub fn on_event(m: &mut Monitor, ev: &Event) -> bool {
    match *ev {
        Event::MouseMove { x, y } => mouse_move(m, x, y),
        Event::MouseDown { x, y } => mouse_down(m, x, y),
        Event::MouseUp { x, y } => mouse_up(m, x, y),
        Event::MouseLeave => {
            let st = &mut m.timebar;
            st.down = None;
            let hovered = st.hover.take().is_some();
            match st.drag.take() {
                // The frame stays where it is. Nothing is selected.
                Some(Drag::Frame { range, .. }) => settle(m, range),
                None if !hovered => return false,
                _ => {}
            }
            true
        }
        Event::Tick => tick(m),
        Event::Key { vk, ctrl, shift } => key(m, ev, VIRTUAL_KEY(vk), ctrl, shift),
        Event::Char(_) => typed(m, ev),
        Event::Action(a) => {
            act(m, a);
            true
        }
        Event::Focus(id) => {
            let st = &mut m.timebar;
            let by_key = st.hover.as_ref().is_some_and(|h| h.x.is_none());
            if by_key && !id.is_some_and(on_graph) {
                st.hover = None;
            }
            false
        }
        _ => false,
    }
}

fn act(m: &mut Monitor, action: u32) {
    let repeated = take(&mut m.timebar.clicked);
    match action {
        PERIOD => m.timebar.menu = true,
        ZOOM_OUT => _ = zoom_out(m),
        RETURN => return_to_live(m),
        SHOW => apply_form(m),
        CANCEL => m.timebar.form = None,
        PIN if !repeated => {
            let newest = m.points().iter().rfind(|p| p.n > 0).map(|p| p.t);
            set_pin(m, newest.filter(|_| m.view.pinned.is_none()));
        }
        SLIDER if !repeated => {
            let (from, to) = m.visible();
            let quarter = (to - from) / 4;
            m.timebar.moves += 1;
            settle(m, (from + quarter, to - quarter));
        }
        _ => {
            let at = action
                .checked_sub(PICK)
                .and_then(|i| PERIODS.get(i as usize));
            if let Some((period, _)) = at {
                pick(m, *period);
            }
        }
    }
}

fn on_graph(id: u32) -> bool {
    id == GRAPH || (MOMENT..TIMEBAR_IDS.end).contains(&id)
}

fn on_slider(id: u32) -> bool {
    (SLIDER..SLIDER + 2).contains(&id)
}

/// The widget of the time bar under the mouse that acts on the press itself.
fn target(m: &Monitor, x: f32, y: f32) -> Option<u32> {
    let st = &m.timebar;
    if m.view.pinned.is_some() && inside(st.mark, x, y) {
        Some(MOMENT)
    } else if inside(m.layout.graph, x, y) && graph_seen(m) {
        Some(GRAPH)
    } else {
        inside(st.slider, x, y).then_some(SLIDER)
    }
}

/// False while the per-core view is in its place.
fn graph_seen(m: &Monitor) -> bool {
    m.time_at(plot_rect(m.layout.graph).x).is_some()
}

fn mouse_move(m: &mut Monitor, x: f32, y: f32) -> bool {
    let whole = span(m);
    let wide = m.timebar.track.w;
    match &mut m.timebar.drag {
        Some(Drag::Select { x: at, .. }) => {
            *at = x;
            m.timebar.hover = None;
            return true;
        }
        Some(Drag::Frame {
            grip,
            x0,
            start,
            range,
        }) => {
            let (a, b) = slider_to_range(whole, (0.0, (x - *x0).into()), wide.into());
            *range = moved(whole, *start, *grip, b - a);
            drive(m);
            return true;
        }
        None => {}
    }
    let plot = plot_rect(m.layout.graph);
    let next = hover_at(m, x).filter(|_| inside(plot, x, y));
    let changed = match (&next, &m.timebar.hover) {
        (Some(a), Some(b)) => a.t != b.t,
        (None, Some(b)) => b.x.is_some(),
        (next, None) => next.is_some(),
    };
    // What a key has put there stays until the pointer comes over the graph.
    if next.is_some() || changed {
        m.timebar.hover = next;
    }
    look(m);
    changed
}

/// `part` after one of its edges, or all of it, has moved by `by` seconds.
fn moved(whole: (i64, i64), part: (i64, i64), grip: Grip, by: i64) -> (i64, i64) {
    let (from, to) = part;
    match grip {
        Grip::Left => {
            let last = to.saturating_sub(MIN_SECS).max(whole.0);
            (from.saturating_add(by).clamp(whole.0, last), to)
        }
        Grip::Right => {
            let first = from.saturating_add(MIN_SECS).min(whole.1);
            (from, to.saturating_add(by).clamp(first, whole.1))
        }
        Grip::All => within(whole, (from.saturating_add(by), to.saturating_add(by))),
    }
}

fn mouse_down(m: &mut Monitor, x: f32, y: f32) -> bool {
    m.timebar.down = target(m, x, y);
    let row = m.layout.graph;
    if y >= row.y && y < row.y + row.h {
        let plot = plot_rect(row);
        if let Some(t) = m.time_at(x.clamp(plot.x, plot.x + plot.w)) {
            m.timebar.drag = Some(Drag::Select { t, x0: x, x });
        }
        return false;
    }
    if m.timebar.down != Some(SLIDER) {
        return false;
    }
    let (whole, mut start) = (span(m), m.visible());
    let (a, b) = frame_px(m, start);
    let near = ((b - a) / 3.0).min(8.0);
    let grip = if x < a - near || x > b + near {
        // Beside the frame: it comes to the pointer.
        let track = m.timebar.track;
        let at = f64::from(x - track.x);
        let mid = slider_to_range(whole, (at, at), track.w.into()).0;
        start = moved(whole, start, Grip::All, mid - (start.0 + start.1) / 2);
        Grip::All
    } else if x < a + near {
        Grip::Left
    } else if x > b - near {
        Grip::Right
    } else {
        Grip::All
    };
    m.timebar.drag = Some(Drag::Frame {
        grip,
        x0: x,
        start,
        range: start,
    });
    drive(m);
    true
}

fn mouse_up(m: &mut Monitor, x: f32, y: f32) -> bool {
    let down = m.timebar.down.take();
    m.timebar.clicked = down.is_some() && down == target(m, x, y);
    match m.timebar.drag.take() {
        Some(Drag::Select { x0, .. }) if (x - x0).abs() < CLICK => {
            // A gap has no moment to pin.
            let at = hover_at(m, x).filter(|h| !h.gap);
            at.is_some_and(|h| set_pin(m, Some(h.t)))
        }
        Some(Drag::Select { t, x0, .. }) => {
            let plot = plot_rect(m.layout.graph);
            // The graph may have moved on since. Outside the plot there is no time.
            let start = if inside(plot, x0, plot.y) {
                m.x_at(t)
            } else {
                x0
            };
            // What is on the graph, which may still be the picture before.
            let step = m.timebar.level.secs();
            let shown = graph::time_range(m.points(), step).unwrap_or(m.visible());
            if let Some(part) = zoom(shown, start - plot.x, x - plot.x, plot.w) {
                show_part(m, part);
            }
            true
        }
        Some(Drag::Frame { range, .. }) => {
            settle(m, range);
            true
        }
        None => false,
    }
}

fn typed(m: &mut Monitor, ev: &Event) -> bool {
    let Some(form) = &mut m.timebar.form else {
        return false;
    };
    let (text, id) = match m.focus {
        Some(FROM) => (&mut form.from, FROM),
        Some(TO) => (&mut form.to, TO),
        _ => return false,
    };
    let changed = text.on_event(ev);
    if changed && form.error.is_some_and(|e| e.0 == id) {
        form.error = None;
    }
    changed
}

fn key(m: &mut Monitor, ev: &Event, vk: VIRTUAL_KEY, ctrl: bool, shift: bool) -> bool {
    if vk == VK_ESCAPE {
        return if m.timebar.form.take().is_some() || m.timebar.drag.take().is_some() {
            true
        } else if m.view.pinned.is_some() {
            m.timebar.hover = None;
            set_pin(m, None)
        } else {
            zoom_out(m)
        };
    }
    match m.focus {
        Some(FROM | TO) if vk == VK_RETURN => {
            apply_form(m);
            true
        }
        Some(FROM | TO) => typed(m, ev),
        Some(id) if on_graph(id) => graph_key(m, vk, ctrl),
        Some(id) if on_slider(id) => slider_key(m, vk, ctrl, shift),
        _ => false,
    }
}

/// Moves the pinned moment along the points. The first press pins the newest one.
fn graph_key(m: &mut Monitor, vk: VIRTUAL_KEY, ctrl: bool) -> bool {
    let data: Vec<i64> = m.points().iter().filter(|p| p.n > 0).map(|p| p.t).collect();
    let Some(last) = data.len().checked_sub(1).filter(|_| graph_seen(m)) else {
        return false;
    };
    let by = if ctrl { 10 } else { 1 };
    let at = m.view.pinned.map(|t| data.partition_point(|p| *p < t));
    let to = match vk {
        VK_HOME => 0,
        VK_END => last,
        VK_LEFT => at.map_or(last, |at| at.saturating_sub(by)),
        VK_RIGHT => at.map_or(last, |at| {
            // From a time between two points, the next one is where it already is.
            at + if data.get(at) == m.view.pinned.as_ref() {
                by
            } else {
                by - 1
            }
        }),
        _ => return false,
    };
    let t = data[to.min(last)];
    set_pin(m, Some(t));
    m.timebar.hover = Some(Hover {
        x: None,
        t,
        gap: false,
    });
    m.timebar.focus = Some(moment_id(t));
    look(m);
    true
}

fn slider_key(m: &mut Monitor, vk: VIRTUAL_KEY, ctrl: bool, shift: bool) -> bool {
    let (whole, now) = (span(m), m.visible());
    let len = now.1 - now.0;
    let by = match vk {
        VK_LEFT => -(len / 10).max(1),
        VK_RIGHT => (len / 10).max(1),
        VK_HOME => whole.0 - now.1,
        VK_END => whole.1 - now.0,
        _ => return false,
    };
    let grip = match (ctrl, shift) {
        (true, _) => Grip::Left,
        (_, true) => Grip::Right,
        _ => Grip::All,
    };
    let part = moved(whole, now, grip, by);
    if part != now {
        settle(m, part);
        m.timebar.moves += 1;
    }
    true
}

// --- Texts ---

/// `t` in local time, with the year when it is long ago.
fn when(m: &Monitor, t: i64, secs: bool) -> String {
    let text = if (m.now() - t).abs() > 300 * DAY {
        local_text(t)
    } else {
        fmt::axis_time(t, 30 * DAY)
    };
    if secs {
        format!("{text}:{:02}", t.rem_euclid(60))
    } else {
        text
    }
}

/// The range in words. It stays the same while a live range moves on.
fn range_text(m: &Monitor) -> String {
    let (from, to) = m.visible();
    let secs = to - from <= 600;
    let text = match m.view.range {
        Range::Live(_) if m.timebar.period == Period::AllTime => "all time".into(),
        Range::Live(_) => format!("last {}", m.timebar.period.label()),
        Range::Fixed(..) => format!("{} to {}", when(m, from, secs), when(m, to, secs)),
    };
    match m.timebar.note {
        Some(note) => format!("{text}. {note}"),
        None => text,
    }
}

/// Time and value of the pinned moment.
fn pinned_text(m: &Monitor) -> Option<String> {
    let t = m.view.pinned?;
    let time = when(m, t, m.timebar.level == Level::S1);
    let value = point(m, t).map(|p| value_text(m.view.measure, p.avg.round() as u64));
    Some(match value {
        Some(value) => format!("{time}, {value}"),
        None => time,
    })
}

/// What a screen reader says for the graph after its name.
pub fn spoken(m: &Monitor) -> String {
    match pinned_text(m) {
        Some(pinned) => format!("{}, pinned at {pinned}", range_text(m)),
        None => range_text(m),
    }
}

fn moment_id(t: i64) -> u32 {
    MOMENT + t.rem_euclid(i64::from(TIMEBAR_IDS.end - MOMENT)) as u32
}

// --- Drawing ---

const TEXT: Font = font(14, 500);
const SMALL: Font = font(12, 500);
/// Period button. As wide as its longest text needs, so that the slider stays in place.
const BUTTON_W: f32 = 113.0;
const BOX_W: f32 = 136.0;

const fn font(size: u8, weight: u16) -> Font {
    Font { size, weight }
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect { x, y, w, h }
}

fn faded(c: Color, part: f32) -> Color {
    Color(c.0 & 0x00FF_FFFF | ((part * 255.0) as u32) << 24)
}

/// Outline that stands in for a fill in high contrast mode.
fn edge(t: &Theme) -> Option<(Color, f32)> {
    high_contrast_theme(t).then_some((t.text, 1.0))
}

/// A pill to press. Returns its text color.
fn pill(g: &mut Gfx, ui: &mut Ui, id: u32, r: Rect, t: &Theme) {
    let hot = ui.hot == Some(id);
    let fill = if hot { t.nav_pill } else { t.period_button };
    g.rrect(r, r.h / 2.0, Some(fill), edge(t));
}

/// The controls, in `r`. `Monitor::layout` has the other rectangles of the screen.
pub fn draw(m: &mut Monitor, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
    let zoomed = m.timebar.back.is_some();
    let past = m.view.pinned.is_some() || matches!(m.view.range, Range::Fixed(..));
    // A widget that has just gone hands the focus on.
    let next = match ui.focus {
        Some(ZOOM_OUT) if !zoomed => Some(PERIOD),
        Some(PERIOD) if zoomed => Some(ZOOM_OUT),
        Some(RETURN) if !past => Some(GRAPH),
        Some(FROM | TO | SHOW | CANCEL) if m.timebar.form.is_none() => Some(PERIOD),
        Some(id) if on_slider(id) => Some(SLIDER + m.timebar.moves % 2),
        Some(id) if on_graph(id) && id != GRAPH => Some(m.view.pinned.map_or(GRAPH, moment_id)),
        _ => None,
    };
    if let Some(id) = m.timebar.focus.take().or(next) {
        ui.focus = Some(id);
    }

    let mut right = r.x + r.w;
    if past {
        right = draw_return(m, g, ui, r, t);
    }
    let button = rect(r.x, r.y, BUTTON_W, r.h);
    draw_button(m, g, ui, button, zoomed, t);
    let x = button.x + button.w + 12.0;
    let rest = rect(x, r.y, (right - x).max(0.0), r.h);
    m.timebar.slider = Rect::default();
    if m.timebar.form.is_some() {
        draw_form(m, g, ui, rest, t);
    } else {
        draw_slider(m, g, ui, rest, t);
    }
}

fn draw_button(m: &mut Monitor, g: &mut Gfx, ui: &mut Ui, r: Rect, zoomed: bool, t: &Theme) {
    if zoomed {
        pill(g, ui, ZOOM_OUT, r, t);
        let icon = rect(r.x + 11.0, r.y + 8.5, 16.0, 16.0);
        g.icon("magnifier", icon, t.text);
        let mid = (icon.x + 7.3, icon.y + 7.3);
        g.line(
            (mid.0 - 2.6, mid.1),
            (mid.0 + 2.6, mid.1),
            t.text,
            1.2,
            false,
        );
        let at = rect(r.x + 33.0, r.y, r.w - 38.0, r.h);
        g.text("Zoom Out", at, TEXT, t.text, Align::Left);
        ui.add(Widget {
            action: ZOOM_OUT,
            ..Widget::new(ZOOM_OUT, Role::Button, r, "Zoom Out")
        });
        return;
    }
    let period = m.timebar.period;
    pill(g, ui, PERIOD, r, t);
    let at = rect(r.x + 16.0, r.y, r.w - 44.0, r.h);
    g.text(period.label(), at, TEXT, t.text, Align::Left);
    let icon = rect(r.x + r.w - 28.0, r.y + 9.5, 14.0, 14.0);
    g.icon("alt_arrow_down", icon, t.text);
    ui.add(Widget {
        action: PERIOD,
        expanded: Some(false),
        value: period.label().into(),
        ..Widget::new(PERIOD, Role::Button, r, "Time period")
    });
    if take(&mut m.timebar.menu) {
        let item = |(i, (p, label)): (usize, &(Period, &str))| {
            MenuItem::new(*label, PICK + i as u32).checked(*p == period)
        };
        ui.open_menu(Menu {
            owner: PERIOD,
            anchor: r,
            items: PERIODS.iter().enumerate().map(item).collect(),
        });
    }
}

/// The button is beside the tabs, or in `r` when they leave no room. Returns where `r` ends then.
fn draw_return(m: &Monitor, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
    let text = match m.view.pinned {
        Some(p) if (m.now() - p).abs() < DAY => fmt::axis_time(p, 600),
        Some(p) => fmt::axis_time(p, 30 * DAY),
        None => "Live".into(),
    };
    let text_w = g.text_width(&text, TEXT).ceil() + 1.0;
    let (w, h) = (text_w + 46.0, 28.0);
    let end = r.x + r.w;
    let free = m.layout.tabs_free;
    let beside = free.w >= w;
    let y = if beside {
        free.y
    } else {
        r.y + (r.h - h) / 2.0
    };
    let at = rect(end - w, y, w, h);
    g.rrect(at, h / 2.0, Some(t.return_live), None);
    if ui.hot == Some(RETURN) {
        let ring = rect(at.x + 2.0, at.y + 2.0, w - 4.0, h - 4.0);
        g.rrect(ring, h / 2.0 - 2.0, None, Some((t.on_return_live, 1.0)));
    }
    let label = rect(at.x + 12.0, at.y, text_w, h);
    g.text(&text, label, TEXT, t.on_return_live, Align::Left);
    let dot = rect(end - 25.0, at.y + 4.0, 20.0, 20.0);
    g.rrect(dot, 10.0, Some(t.on_return_live), None);
    let icon = rect(dot.x + 3.0, dot.y + 3.0, 14.0, 14.0);
    g.icon("double_alt_arrow_right", icon, t.return_live);
    ui.add(Widget {
        action: RETURN,
        ..Widget::new(RETURN, Role::Button, at, "Return to live")
    });
    if beside {
        end
    } else {
        at.x - 10.0
    }
}

/// Left and right edge of the frame around `part`, never too thin to be grabbed.
fn frame_px(m: &Monitor, part: (i64, i64)) -> (f32, f32) {
    let track = m.timebar.track;
    let (a, b) = range_to_slider(span(m), part, track.w.into());
    let (a, b) = (a as f32, b as f32);
    let wide = (b - a).max(12.0).min(track.w);
    let a = ((a + b - wide) / 2.0).clamp(0.0, track.w - wide);
    (track.x + a, track.x + a + wide)
}

fn draw_slider(m: &mut Monitor, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
    let whole = span(m);
    let (from, to) = whole;
    let len = to - from;
    // A day has the same time at both ends, so the date is needed to tell them apart.
    let day = |t: i64| fmt::axis_time(t, i64::MAX);
    let shown = if len > 600 && day(from) != day(to) {
        len.max(DAY + 1)
    } else {
        len
    };
    let ends = [from, to].map(|at| fmt::axis_time(at, shown));
    let texts = ends.each_ref().map(|s| g.text_width(s, SMALL).ceil() + 1.0);
    let side = texts[0].max(texts[1]) + 25.0;
    let track = rect(r.x + side, r.y, (r.w - 2.0 * side).max(24.0), r.h);
    let line = if high_contrast_theme(t) {
        t.text
    } else {
        t.period_button
    };
    g.rrect(
        r,
        r.h / 2.0,
        Some(faded(t.tab_idle, 0.5)),
        Some((line, 1.0)),
    );
    for (text, x) in ends.iter().zip([r.x, r.x + r.w - side]) {
        g.text(text, rect(x, r.y, side, r.h), SMALL, t.text, Align::Center);
    }
    let bed = rect(track.x, track.y + 1.0, track.w, track.h - 2.0);
    g.rrect(bed, 0.0, Some(faded(t.accent, 0.06)), None);
    let (pts, step, measure) = match &m.timebar.back {
        Some(b) => (&b.pts[..], b.step, b.measure),
        None => (m.points(), m.timebar.level.secs(), m.view.measure),
    };
    let scale = graph::scale(pts, measure);
    let at = rect(track.x, track.y + 4.0, track.w, track.h - 6.0);
    graph::draw(g, at, pts, &scale, measure, step, t);
    (m.timebar.slider, m.timebar.track) = (r, track);

    let part = match m.timebar.drag {
        Some(Drag::Frame { range, .. }) => range,
        _ => m.visible(),
    };
    let (a, b) = frame_px(m, part);
    let frame = rect(a - 1.0, r.y - 3.0, b - a + 2.0, r.h + 6.0);
    g.rrect(
        frame,
        6.0,
        Some(faded(t.accent, 0.08)),
        Some((t.accent, 2.0)),
    );
    for x in [frame.x + 1.0, frame.x + frame.w - 1.0] {
        let (y0, y1) = (frame.y + 6.0, frame.y + frame.h - 6.0);
        g.line((x, y0), (x, y1), t.accent, 4.0, false);
    }
    if let Some(note) = m.timebar.note {
        let w = g.text_width(note, SMALL).ceil() + 17.0;
        let at = rect(track.x + (track.w - w) / 2.0, r.y + 6.0, w, r.h - 12.0);
        g.rrect(at, at.h / 2.0, Some(t.panel), edge(t));
        g.text(note, at, SMALL, t.text, Align::Center);
    }
    let id = SLIDER + m.timebar.moves % 2;
    ui.add(Widget {
        action: SLIDER,
        value: range_text(m),
        ..Widget::new(id, Role::Image, r, "Range slider")
    });
}

fn draw_form(m: &Monitor, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
    let Some(form) = &m.timebar.form else { return };
    let mut x = r.x;
    for (id, label, text) in [(FROM, "From", &form.from), (TO, "To", &form.to)] {
        let w = g.text_width(label, SMALL).ceil() + 7.0;
        g.text(
            label,
            rect(x, r.y, w, r.h),
            SMALL,
            t.text_secondary,
            Align::Left,
        );
        x += w;
        let field = rect(x, r.y, BOX_W, r.h);
        let error = form.error.filter(|e| e.0 == id).map(|e| e.1);
        let line = error.map(|_| (t.return_live, 1.5)).or(edge(t));
        g.rrect(field, 8.0, Some(t.search), line);
        let inner = rect(x + 10.0, r.y, BOX_W - 14.0, r.h);
        let hint = "YYYY-MM-DD HH:MM";
        text.draw(g, inner, hint, ui.focus == Some(id), t);
        let name = match (id, error) {
            (_, Some(error)) => format!("{label}. {error}"),
            (FROM, _) => "From, like 2026-12-26 14:30".into(),
            _ => "To, like 2026-12-26 14:30".into(),
        };
        ui.add(Widget {
            value: text.text.clone(),
            ..Widget::new(id, Role::Edit, field, name)
        });
        if let Some(error) = error {
            let w = g.text_width(error, SMALL).ceil() + 1.0;
            let left = x.min(r.x + r.w - w);
            let at = rect(left, r.y + r.h + 1.0, w, 17.0);
            g.text(error, at, SMALL, t.return_live, Align::Left);
            ui.add(Widget::new(ERROR, Role::Text, at, error));
        }
        x += BOX_W + 8.0;
    }
    let show = rect(x, r.y, 60.0, r.h);
    g.rrect(show, r.h / 2.0, Some(t.accent), None);
    g.text("Show", show, TEXT, t.on_accent, Align::Center);
    ui.add(Widget {
        action: SHOW,
        ..Widget::new(SHOW, Role::Button, show, "Show this range")
    });
    let close = rect(show.x + 66.0, r.y + 2.5, 28.0, 28.0);
    if ui.hot == Some(CANCEL) {
        g.rrect(close, 14.0, Some(t.nav_pill), edge(t));
    }
    let icon = rect(close.x + 7.0, close.y + 7.0, 14.0, 14.0);
    g.icon("close", icon, t.text);
    ui.add(Widget {
        action: CANCEL,
        ..Widget::new(CANCEL, Role::Button, close, "Cancel")
    });
}

/// What lies over the rest of the screen `r`, such as the tooltip. Drawn last.
pub fn draw_over(m: &mut Monitor, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
    m.timebar.mark = Rect::default();
    if !graph_seen(m) {
        return;
    }
    let plot = plot_rect(m.layout.graph);
    let (left, right) = (plot.x, plot.x + plot.w);
    let bottom = plot.y + plot.h;
    if let Some(Drag::Select { t: from, x0, x }) = m.timebar.drag {
        if (x - x0).abs() >= CLICK {
            let start = if inside(plot, x0, plot.y) {
                m.x_at(from)
            } else {
                x0
            };
            let (a, b) = (start.clamp(left, right), x.clamp(left, right));
            let area = rect(a.min(b), plot.y, (a - b).abs(), plot.h);
            g.rrect(area, 0.0, Some(faded(t.accent, 0.22)), None);
            for x in [a, b] {
                g.line((x, plot.y), (x, bottom), t.accent, 1.0, false);
            }
        }
    }
    let seen = |x: f32| (left..=right).contains(&x);
    let place = |t: i64| Some(m.x_at(t)).filter(|x| seen(*x));
    let hover = m.timebar.hover.as_ref();
    let hover = hover.and_then(|h| Some((h, place(h.t)?)));
    if let Some((_, x)) = hover.filter(|h| h.0.x.is_some()) {
        g.line((x, plot.y), (x, bottom + 6.0), t.text_secondary, 1.0, false);
    }
    if let Some((at, x)) = m.view.pinned.and_then(|p| Some((p, place(p)?))) {
        let color = t.return_live;
        g.line((x, plot.y), (x, bottom), color, 1.5, false);
        for y in [plot.y, bottom] {
            g.rrect(rect(x - 3.0, y - 3.0, 6.0, 6.0), 3.0, Some(color), None);
        }
        let mark = rect(x - 4.0, plot.y - 4.0, 8.0, plot.h + 8.0);
        ui.add(Widget {
            action: PIN,
            value: pinned_text(m).unwrap_or_default(),
            ..Widget::new(moment_id(at), Role::Image, mark, "Pinned moment")
        });
        m.timebar.mark = mark;
    }
    let hover = m.timebar.hover.as_ref();
    if let Some(h) = hover.filter(|h| seen(m.x_at(h.t))) {
        draw_tooltip(m, g, h, m.x_at(h.t), r, t);
    }
}

/// Value of an app for the graph of `measure`, from a row of `n` seconds. 0 also when unknown.
fn app_value(e: &Entry, measure: Measure, n: u32) -> u64 {
    let rate = |a: usize, b: usize| e.v[a].saturating_add(e.v[b]) / u64::from(n.max(1));
    match measure {
        Measure::Cpu => e.v[A_CPU],
        Measure::Mem => e.v[A_MEM],
        Measure::Disk => rate(A_DISK_R, A_DISK_W),
        Measure::Gpu => e.v[A_GPU],
        Measure::Net => rate(A_NET_RX, A_NET_TX),
        Measure::Procs => e.v[A_PROCS],
    }
}

/// Texts of the tooltip.
#[derive(Default, PartialEq, Debug)]
struct Tip {
    total: Option<String>,
    /// Names and values, highest first. Apps with nothing or an unknown value are not among them.
    top: Vec<(String, String)>,
    /// In place of the apps.
    none: Option<&'static str>,
    others: Option<(usize, String)>,
}

fn tip(m: &Monitor, row: &Row, apps: &[Entry]) -> Tip {
    let (measure, n) = (m.view.measure, row.sys.n);
    let text = |v: u64| match measure {
        Measure::Mem => fmt::bytes(v.saturating_mul(1024)),
        _ => value_text(measure, v),
    };
    let per_sec = matches!(measure, Measure::Disk | Measure::Net);
    let total = value(&m.view, row).map(|v| {
        let v = if per_sec { v / f64::from(n.max(1)) } else { v };
        v.round() as u64
    });
    let mut used: Vec<(u64, u32)> = apps
        .iter()
        .map(|e| (app_value(e, measure, n), e.id))
        .filter(|a| a.0 > 0)
        .collect();
    used.sort_by_key(|a| (u64::MAX - a.0, a.1));
    let rest: u64 = used
        .iter()
        .skip(TOP)
        .fold(0, |sum, a| sum.saturating_add(a.0));
    used.truncate(TOP);
    let names = lock(&m.shared.apps);
    let name = |id: u32| {
        names
            .meta(id)
            .map_or("Unknown app".into(), |a| a.name.clone())
    };
    Tip {
        total: total.map(|v| value_text(measure, v)),
        none: used.is_empty().then_some(if total == Some(0) {
            "No app used it"
        } else {
            "Not known per app"
        }),
        others: Some((apps.len() - used.len(), rest))
            .filter(|o| o.0 > 0)
            .map(|(count, v)| (count, if v > 0 { text(v) } else { String::new() })),
        top: used.iter().map(|a| (name(a.1), text(a.0))).collect(),
    }
}

/// Beside the line at `x`, on the side with room, inside `r`.
fn tooltip_rect(x: f32, w: f32, h: f32, top: f32, r: Rect) -> Rect {
    const GAP: f32 = 8.0;
    /// On the right it would be under the pointer.
    const POINTER: f32 = 16.0;
    let (left, right) = (x - 5.0 - r.x - GAP, r.x + r.w - GAP - x - POINTER);
    let y = top.min(r.y + r.h - GAP - h).max(r.y + GAP);
    if left >= w || left >= right {
        let w = w.min(left);
        rect(x - 5.0 - w, y, w, h)
    } else {
        rect(x + POINTER, y, w.min(right), h)
    }
}

fn draw_tooltip(m: &Monitor, g: &mut Gfx, h: &Hover, x: f32, r: Rect, t: &Theme) {
    const PAD: f32 = 16.0;
    const ROW: f32 = 24.0;
    let known = m.timebar.moment.as_ref().filter(|_| !h.gap);
    let current = known.filter(|k| k.t == h.t);
    let row = known.and_then(|k| k.row.as_ref());
    let tip = row.map(|(row, apps)| tip(m, row, apps));
    let tip = tip.unwrap_or_else(|| Tip {
        none: current.map(|_| "Not known per app"),
        ..Tip::default()
    });
    // The apps of the moment before stay, paler, until those of this one are known.
    let ink = |part: f32| {
        faded(
            t.on_tooltip,
            if current.is_some() { part } else { 0.45 * part },
        )
    };

    let rows = match (current, row) {
        _ if h.gap => 0,
        (None, None) => TOP, // nothing to show yet, so it is made large enough for all
        _ => tip.top.len().max(1),
    };
    let note = m
        .view
        .device
        .filter(|_| rows > 0)
        .map(|_| match m.view.measure {
            Measure::Disk => "Apps on all disks",
            _ => "Apps on all GPUs",
        });
    let footer = tip.others.is_some() || (rows == TOP && row.is_none());
    let mut height = 48.0 + rows as f32 * ROW;
    height += if note.is_some() { 20.0 } else { 0.0 };
    height += if footer { 40.0 } else { 0.0 };
    if rows > 0 && !footer {
        height += 8.0;
    }
    let area = m.layout.graph;
    let at = tooltip_rect(x, 320.0, height, area.y + 0.6 * area.h, r);
    if high_contrast_theme(t) {
        g.rrect(at, 8.0, Some(t.tooltip), Some((t.on_tooltip, 1.0)));
    } else {
        // Its shadow; the panel itself is covered.
        popup(g, at, 8.0, t);
        g.rrect(at, 8.0, Some(t.tooltip), None);
    }

    let wide = at.w - 2.0 * PAD;
    let pair = |g: &mut Gfx, y: f32, a: &str, b: &str, font: Font, ink: (Color, Color)| {
        let w = g.text_width(b, font).ceil() + 1.0;
        let right = rect(at.x + PAD + wide - w, y, w, ROW);
        g.text(b, right, font, ink.1, Align::Right);
        let left = rect(at.x + PAD, y, (wide - w - 10.0).max(0.0), ROW);
        g.text(a, left, font, ink.0, Align::Left);
    };
    let time = when(m, h.t, m.timebar.level == Level::S1 || h.gap);
    // Until the row itself is known, the value is that of the point.
    let total = if h.gap {
        "No data".into()
    } else {
        let of_row = current.and(tip.total);
        let of_point = || point(m, h.t).map(|p| value_text(m.view.measure, p.avg.round() as u64));
        of_row.or_else(of_point).unwrap_or_default()
    };
    let solid = t.on_tooltip;
    let soft = faded(solid, 0.75);
    pair(g, at.y + 12.0, &time, &total, SMALL, (soft, solid));
    let mut y = at.y + 40.0;
    if let Some(note) = note {
        pair(g, y - 4.0, note, "", SMALL, (soft, soft));
        y += 20.0;
    }
    if let Some(none) = tip.none {
        pair(g, y, none, "", font(13, 400), (ink(0.75), ink(0.75)));
    }
    for (name, value) in &tip.top {
        pair(g, y, name, value, font(13, 500), (ink(1.0), ink(1.0)));
        y += ROW;
    }
    if let Some((count, sum)) = &tip.others {
        let others = if *count == 1 { "other" } else { "others" };
        let text = format!("Click graph to see {count} {others}");
        let y = at.y + at.h - PAD - ROW + 4.0;
        pair(g, y, &text, sum, SMALL, (ink(0.75), ink(0.75)));
    }
}
