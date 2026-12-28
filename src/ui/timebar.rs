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

use std::borrow::Cow;
use std::mem::take;
use std::sync::atomic::Ordering::Relaxed;

use windows::Win32::UI::Input::KeyboardAndMouse::{
    VIRTUAL_KEY, VK_A, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_RETURN, VK_RIGHT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    MsgWaitForMultipleObjectsEx, MWMO_NONE, QS_POSTMESSAGE,
};

use crate::db::pick_level;
use crate::lang;
use crate::model::*;
use crate::recorder::{lock, Query, Reply};
use crate::rollup::reconstruct;
use crate::ui::axis::Axis;
use crate::ui::gfx::{Align, Font, Gfx, Rect};
use crate::ui::graph::{self, Pt};
use crate::ui::kit::{self, edge, faded, font, rect, Look};
use crate::ui::list::own;
use crate::ui::monitor::{
    total_text, value, value_text, Monitor, Part, View, CONTROL_H, GRAPH, LIVE, TIMEBAR_IDS,
};
use crate::ui::parts;
use crate::ui::theme::{Color, Theme};
use crate::ui::widgets::{
    high_contrast_theme, inside, popup, Event, Menu, MenuItem, Role, TextBox, Ui, Widget,
};
use crate::ui::{badges, compare, fmt, graph::plot_rect, power, strip, ways};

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
/// Apps named in the tooltip.
const TOP: usize = 5;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Period {
    Min5,
    Hour1,
    Hours3,
    Day1,
    Days3,
    Days30,
    Year1,
    AllTime,
    Custom,
}

const PERIODS: [(Period, &str); 9] = [
    (Period::Min5, n!("5 minutes")),
    (Period::Hour1, n!("1 hour")),
    (Period::Hours3, n!("3 hours")),
    (Period::Day1, n!("1 day")),
    (Period::Days3, n!("3 days")),
    (Period::Days30, n!("30 days")),
    (Period::Year1, n!("1 year")),
    (Period::AllTime, n!("All time")),
    (Period::Custom, n!("Custom")),
];

impl Period {
    /// `None` for the two without a length of their own.
    fn secs(self) -> Option<i64> {
        Some(match self {
            Period::Min5 => 300,
            Period::Hour1 => 3600,
            Period::Hours3 => 10_800,
            Period::Day1 => DAY,
            Period::Days3 => 3 * DAY,
            Period::Days30 => 30 * DAY,
            Period::Year1 => 365 * DAY,
            Period::AllTime | Period::Custom => return None,
        })
    }

    fn label(self) -> &'static str {
        PERIODS
            .iter()
            .find(|p| p.0 == self)
            .map_or("", |p| lang::get(p.1))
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

/// The part of `axis` between `x0` and `x1` on it, in either order. The ends may lie outside.
/// `None` for a drag so short that it is a click, or with no part of it inside.
pub fn zoom(axis: &Axis, x0: f32, x1: f32) -> Option<(i64, i64)> {
    if (x1 - x0).abs() < CLICK {
        return None;
    }
    let (a, b) = (x0.min(x1).max(0.0), x0.max(x1).min(axis.width() as f32));
    let at = |x: f32| axis.time(x.into()).round() as i64;
    (a < b).then(|| within(axis.range(), (at(a), at(b))))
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

/// How fine the points are that were asked for.
#[derive(Clone, Copy, Debug)]
struct Fit {
    level: Level,
    /// Seconds per point.
    secs: f64,
    /// Questions before this one for the same picture.
    round: u8,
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

    /// The question for the graph that has not been answered: `None` for the bounds.
    pending: Option<(u64, Option<Fit>)>,
    /// The same for the points in `back`.
    mini: Option<(u64, Fit)>,
    /// The oldest time per level, as the database said it last.
    oldest: [Option<i64>; 3],
    /// `set_view` is called with the answer already on its way.
    settled: bool,
    /// Level of the points on the graph.
    pub(super) level: Level,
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
            oldest: [None; 3],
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

    /// The mouse is dragging the frame of the slider.
    pub fn sliding(&self) -> bool {
        matches!(self.drag, Some(Drag::Frame { .. }))
    }

    /// The question `id` was for a moment under the pointer, which only the tooltip shows.
    pub fn asked_moment(&self, id: u64) -> bool {
        self.moment_asked.is_some_and(|q| q.0 == id)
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

/// Gets the points for a changed view, or after what is stored has changed.
pub fn load(m: &mut Monitor) {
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
    // "All time" begins with the first value of what is shown, not with the first row.
    let (measure, device) = (m.view.measure, m.view.device);
    let query = if grows(&m.timebar) {
        Query::BoundsOf { measure, device }
    } else {
        Query::Bounds
    };
    match m.ask(Part::Timebar, query) {
        Some(id) => m.timebar.pending = Some((id, None)),
        None => failed(m),
    }
}

/// Asks for what the ring does not have and takes the rest from there.
fn ask_points(m: &mut Monitor, oldest: [Option<i64>; 3]) {
    m.timebar.oldest = oldest;
    let width = plot_rect(m.layout.graph).w;
    m.timebar.pending = None;
    m.timebar.asked = (m.now(), width);
    if graph_in_ring(m) {
        (m.timebar.level, m.timebar.missing) = (Level::S1, false);
        (m.timebar.note, m.timebar.retry) = (None, (0, 0));
    } else {
        match ask_graph(m, m.visible(), width) {
            Some((id, fit)) => m.timebar.pending = Some((id, Some(fit))),
            None => failed(m),
        }
    }
    let Some(span) = m.timebar.back.as_ref().filter(|b| b.stale).map(|b| b.span) else {
        return;
    };
    if in_ring(m, span.0) {
        set_mini(m, Vec::new(), Level::S1);
    } else {
        m.timebar.mini = ask_graph(m, span, m.timebar.track.w);
    }
}

/// Asks for the points of a range, `width` wide, whose breaks are not known yet.
fn ask_graph(m: &mut Monitor, (from, to): (i64, i64), width: f32) -> Option<(u64, Fit)> {
    let level = pick_level(from, to, m.timebar.oldest);
    let width = width.max(1.0);
    let fit = Fit {
        level,
        secs: ((to - from) as f64 / f64::from(width)).max(level.secs() as f64),
        round: 0,
    };
    let query = Query::Graph {
        level,
        // The step that `from` lies in began before it.
        from: from - from.rem_euclid(level.secs()),
        to,
        buckets: width as u32,
        measure: m.view.measure,
        device: m.view.device,
    };
    Some((m.ask(Part::Timebar, query)?, fit))
}

/// Asks again, only for the stretches with data, when the answer `pts` shows that breaks leave
/// them much more room than was thought. `None` when the points are fine enough.
///
/// shortcut: one level for all stretches. A short one from before the seconds that are kept makes
/// all of them minutes; give each stretch its own level if that is ever seen.
fn ask_finer(
    m: &mut Monitor,
    (from, to): (i64, i64),
    width: f32,
    fit: Fit,
    pts: &[Pt],
) -> Option<(u64, Fit)> {
    if fit.round >= 3 {
        return None;
    }
    let mark = |t| Pt { t, ..Pt::default() };
    let mut all = vec![mark(from)];
    all.extend(pts.iter().map(|p| Pt {
        t: p.t.max(from),
        ..*p
    })); // the step it starts in
    all.push(mark(to));
    let axis = Axis::of(&all, fit.level.secs(), width)?;
    axis.breaks().next()?;
    let parts = axis.parts();
    let first = parts.iter().find(|p| !p.empty)?.from;
    let secs: i64 = parts
        .iter()
        .filter(|p| !p.empty)
        .map(|p| p.to - p.from)
        .sum();
    let level = pick_level(first, first + secs, m.timebar.oldest);
    let next = Fit {
        level,
        secs: axis.per_px.max(level.secs() as f64),
        round: fit.round + 1,
    };
    if next.secs * 1.3 >= fit.secs {
        return None;
    }
    let mut asked: Vec<(i64, i64, u32)> = Vec::new();
    for (i, p) in parts.iter().enumerate().filter(|(_, p)| !p.empty) {
        // A point says when it began and how much it has, not when the last second of that was.
        let end = parts
            .get(i + 1)
            .map_or(to, |b| b.to.min(p.to + fit.secs.ceil() as i64));
        let begin = p.from - p.from.rem_euclid(level.secs());
        let many = (end - begin) as f64 / next.secs;
        asked.push((begin, end, many.ceil().max(1.0) as u32));
    }
    let (measure, device) = (m.view.measure, m.view.device);
    let job = Box::new(move |db: &mut crate::db::Db| {
        let pts = db.graph_parts(level, &asked, measure, device)?;
        Ok(Reply::Graph(pts))
    });
    Some((m.ask_db(Part::Timebar, job)?, next))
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
        t!("History is off")
    } else if st.worked {
        t!("History could not be read")
    } else {
        t!("History is being opened")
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
    if let Some((_, fit)) = st.mini.filter(|q| q.0 == id) {
        st.mini = None;
        match reply {
            Reply::Graph(pts) => {
                let (whole, wide) = (span(m), m.timebar.track.w);
                m.timebar.mini = ask_finer(m, whole, wide, fit, &pts);
                if m.timebar.mini.is_some() {
                    return false;
                }
                set_mini(m, pts, fit.level);
            }
            _ => no_mini(m),
        }
        return true;
    }
    let Some((_, fit)) = st.pending.filter(|q| q.0 == id) else {
        return false; // a later question has taken its place
    };
    match (reply, fit) {
        (Reply::Bounds(bounds), None) => {
            if grows(st) {
                // A row of 5 minutes begins before the first value in it, which a finer one has.
                let mut oldest = bounds[2].map(|b| b.0);
                for (b, secs) in [(bounds[1], 300), (bounds[0], 60)] {
                    let near = |t: &i64| oldest.is_none_or(|o| *t < o + secs);
                    oldest = b.map(|b| b.0).filter(near).or(oldest);
                }
                let newest = bounds.iter().flatten().map(|b| b.1).max();
                let now = m.now();
                let (from, to) = period_range(Period::AllTime, now, oldest.zip(newest));
                let range = Range::Live(to - from);
                m.timebar.whole = range;
                settle_view(m, range);
            }
            ask_points(m, bounds.map(|b| b.map(|b| b.0)));
        }
        (Reply::Graph(pts), Some(fit)) => {
            st.worked = true;
            let width = plot_rect(m.layout.graph).w;
            if let Some((id, fit)) = ask_finer(m, m.visible(), width, fit, &pts) {
                m.timebar.pending = Some((id, Some(fit)));
                return false;
            }
            let st = &mut m.timebar;
            (st.pending, st.level, st.missing) = (None, fit.level, false);
            (st.note, st.retry) = (None, (0, 0));
            m.set_points(pts, fit.level.secs());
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
pub fn point_at(pts: &[Pt], step: i64, t: i64) -> Option<&Pt> {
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

/// Value of that point. While the points of another view are on their way, those on the graph may
/// be of another measure.
fn point_text(m: &Monitor, t: i64) -> Option<String> {
    let p = point(m, t).filter(|_| !m.timebar.waiting())?;
    Some(total_text(m.view.measure, p.avg.round() as u64, &m.sys))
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
pub fn from_ring(m: &Monitor, t: i64, complete: bool) -> Option<(Row, Vec<Entry>)> {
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
        by_dev: last.by_dev.clone(),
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
    // One question at a time: its answer asks for the newest moment, so moves in between cost none.
    if st.moment_asked.is_some() {
        return;
    }
    let level = st.level;
    match m.ask(Part::Timebar, Query::Moment { level, t }) {
        Some(id) => m.timebar.moment_asked = Some((id, t)),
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
            if !m.set_view(View { range, ..m.view }) {
                load(m); // what was wanted before is not any more
            }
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

/// The times on the slider, which begin at the left end of `State::track`.
fn slider_axis(m: &Monitor) -> Axis {
    let w = m.timebar.track.w;
    let axis = match &m.timebar.back {
        Some(b) => Axis::of(&b.pts, b.step, w),
        None => Axis::of(m.points(), m.timebar.level.secs(), w),
    };
    // While points are on their way, those there are of another range.
    let axis = axis.filter(|a| a.range() == span(m));
    axis.unwrap_or_else(|| Axis::plain(span(m), w))
}

/// Seconds that the edge `grip` of `part`, or its start, moves by with `dx` on the axis. At least
/// one if `dx` is not 0.
fn seconds(axis: &Axis, part: (i64, i64), grip: Grip, dx: f64) -> i64 {
    let edge = if grip == Grip::Right { part.1 } else { part.0 };
    let by = axis.time(axis.x(edge) + dx).round() as i64 - edge;
    match dx {
        _ if dx < 0.0 => by.min(-1),
        _ if dx > 0.0 => by.max(1),
        _ => 0,
    }
}

/// `part` after `grip` has moved by `dx` on the axis.
fn moved_px(axis: &Axis, part: (i64, i64), grip: Grip, dx: f64) -> (i64, i64) {
    match grip {
        Grip::All => slid(axis, part, dx),
        _ => moved(axis.range(), part, grip, seconds(axis, part, grip, dx)),
    }
}

/// `part` moved as a whole by `dx` on the axis. It keeps its width there, and with it how much
/// recorded time it shows: a break is narrow, so the same hours would shrink the frame in it.
/// A frame that a break would fill by half or more goes on to the other side of it.
fn slid(axis: &Axis, part: (i64, i64), dx: f64) -> (i64, i64) {
    if dx == 0.0 {
        return part;
    }
    let left = axis.x(part.0);
    let wide = axis.x(part.1) - left;
    let last = (axis.width() - wide).max(0.0);
    let mut x = (left + dx).clamp(0.0, last);
    let hole = axis
        .parts()
        .iter()
        .find(|p| p.empty && p.right - p.left > wide / 2.0 && x < p.right && x + wide > p.left);
    if let Some(p) = hole {
        let (before, after) = (p.left - wide, p.right);
        let on = if dx > 0.0 {
            after <= last
        } else {
            before < 0.0
        };
        x = if on { after } else { before }.clamp(0.0, last);
    }
    let from = axis.time(x).round() as i64;
    let to = axis.time(x + wide).round() as i64;
    let cut = |(from, to): (i64, i64)| axis.breaks().any(|b| b.0 < to && b.1 > from);
    if cut(part) || cut((from, to)) {
        return within(axis.range(), (from, to));
    }
    // To the second, without a rounding, and never stuck on a very narrow slider.
    let by = from - part.0;
    let by = if dx > 0.0 { by.max(1) } else { by.min(-1) };
    moved(axis.range(), part, Grip::All, by)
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
        let t = fmt::parse_local(text).ok_or((id, wrong(text, fmt::parse_local)))?;
        let t = widest(text, t, id == FROM, local_text);
        if t > now {
            return Err((id, t!("This time is still to come")));
        }
        Ok(t)
    };
    let (from, to) = (read(FROM, from)?, read(TO, to)?);
    if to <= from {
        return Err((TO, t!("The end must be later than the start")));
    }
    Ok((from, to))
}

/// `t`, or the other time that has the same local text, because clocks went back between them:
/// the earlier one for the start of a range and the later one for its end.
fn widest(text: &str, t: i64, start: bool, local: impl Fn(i64) -> String) -> i64 {
    let twins = [-3600, -1800, 1800, 3600].map(|d| t.saturating_add(d));
    let same = twins.into_iter().filter(|t| local(*t) == text);
    same.fold(t, |a, b| if start { a.min(b) } else { a.max(b) })
}

/// Why `parse`, which is `fmt::parse_local`, does not take `text`.
fn wrong(text: &str, parse: impl Fn(&str) -> Option<i64>) -> &'static str {
    let shape = |c: char| if c.is_ascii_digit() { '0' } else { c };
    if text.chars().map(shape).collect::<String>() != "0000-00-00 00:00" {
        return t!("Write it like 2026-12-26 14:30");
    }
    let (day, time) = text.split_at(10);
    // At 12:00 no clock changes.
    if parse(&format!("{day} 12:00")).is_none() {
        t!("There is no such date")
    } else if &time[1..3] > "23" || &time[4..] > "59" {
        t!("There is no such time")
    } else {
        t!("Clocks went forward and skipped this time")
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
            let (part, axis) = (m.visible(), slider_axis(m));
            let quarter = (axis.x(part.1) - axis.x(part.0)) / 4.0;
            let from = part.0 + seconds(&axis, part, Grip::Left, quarter);
            let to = part.1 + seconds(&axis, part, Grip::Right, -quarter);
            m.timebar.moves += 1;
            settle(m, (from, to));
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
    if badges::hit(m, x, y) {
        None
    } else if m.view.pinned.is_some() && inside(st.mark, x, y) {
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
    let axis = m.timebar.sliding().then(|| slider_axis(m));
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
            let axis = axis.expect("the frame is dragged");
            *range = moved_px(&axis, *start, *grip, (x - *x0).into());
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
    let asked = m.timebar.moment_asked;
    look(m);
    let new = asked != m.timebar.moment_asked;
    changed | (new && wait_a_little(m))
}

/// Gives the question just asked a moment to be answered, which mostly takes less than 1 ms. Then
/// one frame is enough for the line and the apps, which would fade in between. True when the
/// screen must be redrawn.
fn wait_a_little(m: &mut Monitor) -> bool {
    const MOST_MS: u32 = 3;
    // The answer comes with a message, which stays where it is.
    // SAFETY: plain call. It handles no messages.
    unsafe { MsgWaitForMultipleObjectsEx(None, MOST_MS, QS_POSTMESSAGE, MWMO_NONE) };
    m.take_replies()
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
    if badges::hit(m, x, y) {
        return false;
    }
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
    let mut start = m.visible();
    let (a, b) = frame_px(m, start);
    let near = ((b - a) / 3.0).min(8.0);
    let grip = if x < a - near || x > b + near {
        // Beside the frame: it comes to the pointer.
        let axis = slider_axis(m);
        let mid = (axis.x(start.0) + axis.x(start.1)) / 2.0;
        let by = f64::from(x - m.timebar.track.x) - mid;
        start = slid(&axis, start, by);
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
            if let Some(part) = zoom(&m.axis(), start - plot.x, x - plot.x) {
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
    let now = m.visible();
    let grip = match (ctrl, shift) {
        (true, _) => Grip::Left,
        (_, true) => Grip::Right,
        _ => Grip::All,
    };
    let axis = slider_axis(m);
    let tenth = (axis.x(now.1) - axis.x(now.0)) / 10.0;
    let dx = match vk {
        VK_LEFT => -tenth,
        VK_RIGHT => tenth,
        VK_HOME => -axis.width(),
        VK_END => axis.width(),
        _ => return false,
    };
    let part = moved_px(&axis, now, grip, dx);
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
        Range::Live(_) if m.timebar.period == Period::AllTime => t!("all time").into(),
        Range::Live(_) => match m.timebar.period {
            Period::Hour1 => t!("last hour").into(),
            Period::Day1 => t!("last day").into(),
            Period::Year1 => t!("last 12 months").into(),
            Period::Min5 => t!("last 5 minutes").into(),
            Period::Hours3 => t!("last 3 hours").into(),
            Period::Days3 => t!("last 3 days").into(),
            Period::Days30 => t!("last 30 days").into(),
            // A live range has one of the lengths above.
            p => p.label().into(),
        },
        Range::Fixed(..) => tf!(
            "{from} to {to}",
            from = when(m, from, secs),
            to = when(m, to, secs)
        ),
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
    let mut text = time;
    if let Some(value) = point_text(m, t) {
        text = format!("{text}, {value}");
    }
    for (name, value) in lines(m, t) {
        text = format!("{text}, {name} {value}");
    }
    Some(text)
}

/// What a screen reader says for the graph after its name.
pub fn spoken(m: &Monitor) -> String {
    let mut text = range_text(m);
    if let Some(pinned) = pinned_text(m) {
        text = tf!("{text}, pinned at {pinned}", text = text, pinned = pinned);
    }
    for hole in m.axis().breaks() {
        text = tf!(
            "{text}. Nothing recorded, {range}",
            text = text,
            range = from_to(m, hole)
        );
    }
    text
}

fn from_to(m: &Monitor, (from, to): (i64, i64)) -> String {
    tf!(
        "{from} to {to}",
        from = when(m, from, false),
        to = when(m, to, false)
    )
}

/// From and to of the stretch without data that `t` lies in.
fn hole_at(m: &Monitor, t: i64) -> (i64, i64) {
    let (from, to) = m.axis().range();
    let data = || m.points().iter().filter(|p| p.n > 0);
    let step = m.timebar.level.secs();
    let ends = data()
        .filter(|p| p.t <= t)
        .map(|p| p.t + i64::from(p.n).max(step));
    let next = data().map(|p| p.t).filter(|n| *n > t).min();
    (ends.max().unwrap_or(from), next.unwrap_or(to))
}

/// What the tooltip says under the time, besides the apps: names and values at the time `t`.
fn lines(m: &Monitor, t: i64) -> Vec<(Cow<'static, str>, String)> {
    let ways = ways::lines(m, t)
        .into_iter()
        .map(|(name, value)| (lang::get(name), value));
    let parts = power::lines(m, t).into_iter().chain(ways);
    let parts = parts.map(|(name, value)| (name.into(), value));
    parts.chain(strip::line(m, t)).collect()
}

/// The most of them that there can be for this view.
fn lines_max(m: &Monitor) -> usize {
    usize::from(strip::shown(m)) + power::lines_max(m) + ways::lines_max(m)
}

fn moment_id(t: i64) -> u32 {
    MOMENT + t.rem_euclid(i64::from(TIMEBAR_IDS.end - MOMENT)) as u32
}

// --- Drawing ---

const TEXT: Font = font(14, 500);
const SMALL: Font = font(12, 500);
/// The ranges that have a button of their own, and its text. The rest is under "More".
const SHORT: [(Period, &str); 5] = [
    (Period::Min5, n!("5 min")),
    (Period::Hour1, n!("1 hour")),
    (Period::Day1, n!("1 day")),
    (Period::Days30, n!("1 month")),
    (Period::AllTime, "All"), // lang: no
];
const BOX_W: f32 = 136.0;

/// `part` of `a` and the rest of `b`.
fn mixed(a: Color, b: Color, part: f32) -> Color {
    let of = |shift: u32| {
        let [a, b] = [a, b].map(|c| (c.0 >> shift & 0xFF) as f32);
        ((a * part + b * (1.0 - part)) as u32) << shift
    };
    Color(0xFF00_0000 | of(16) | of(8) | of(0))
}

/// True while the graph is not simply the last 5 minutes, so the overview strip says where it is.
pub fn overview_shown(m: &Monitor) -> bool {
    m.timebar.form.is_some()
        || m.view.range != Range::Live(300)
        || m.view.pinned.is_some()
        || matches!(m.timebar.drag, Some(Drag::Frame { .. }))
}

/// Room that a wrong date needs below the boxes.
pub fn error_room(m: &Monitor) -> f32 {
    let wrong = m.timebar.form.as_ref().is_some_and(|f| f.error.is_some());
    if wrong {
        10.0
    } else {
        0.0
    }
}

/// The period is all of the history.
pub fn all_time(m: &Monitor) -> bool {
    m.timebar.period == Period::AllTime
}

/// The range buttons at the right end of `r`, and the overview strip or the own dates in
/// `Layout::overview`. Returns where the buttons start.
pub fn draw(m: &mut Monitor, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
    let zoomed = m.timebar.back.is_some();
    let past = m.view.pinned.is_some() || matches!(m.view.range, Range::Fixed(..));
    let shown = overview_shown(m);
    // A widget that has just gone hands the focus on.
    let next = match ui.focus {
        Some(ZOOM_OUT) if !zoomed => Some(PERIOD),
        Some(RETURN) if !past => Some(GRAPH),
        Some(FROM | TO | SHOW | CANCEL) if m.timebar.form.is_none() => Some(PERIOD),
        Some(id) if on_slider(id) && !shown => Some(PERIOD),
        Some(id) if on_slider(id) => Some(SLIDER + m.timebar.moves % 2),
        Some(id) if on_graph(id) && id != GRAPH => Some(m.view.pinned.map_or(GRAPH, moment_id)),
        _ => None,
    };
    if let Some(id) = m.timebar.focus.take().or(next) {
        ui.focus = Some(id);
    }

    let left = draw_ranges(m, g, ui, r, zoomed, t);
    m.timebar.slider = Rect::default();
    if m.timebar.form.is_some() {
        draw_form(m, g, ui, m.layout.overview, t);
    } else if shown {
        draw_slider(m, g, ui, m.layout.overview, t);
    }
    left
}

/// Which of `SHORT` move into the menu first when the line is too narrow.
const GOES: [Period; 4] = [Period::Days30, Period::Hour1, Period::Day1, Period::AllTime];

/// Plain text buttons, from the right: "More", the short ranges and, after a zoom, "Zoom Out".
fn draw_ranges(m: &mut Monitor, g: &mut Gfx, ui: &mut Ui, r: Rect, zoomed: bool, t: &Theme) -> f32 {
    let period = m.timebar.period;
    let short = |p: Period| SHORT.iter().any(|s| s.0 == p);
    let more = if short(period) {
        t!("More")
    } else {
        period.label()
    };
    let mut buttons = vec![(PERIOD, more, !short(period))];
    for (p, text) in SHORT.iter().rev() {
        let i = PERIODS.iter().position(|x| x.0 == *p).unwrap_or(0) as u32;
        let text = match p {
            Period::AllTime => t!("All", "time"),
            _ => lang::get(text),
        };
        buttons.push((PICK + i, text, *p == period));
    }
    if zoomed {
        buttons.push((ZOOM_OUT, t!("Zoom out"), false));
    }
    // The facts beside them keep at least their button.
    const FACTS: f32 = 32.0;
    let pick = |p: Period| {
        PERIODS
            .iter()
            .position(|x| x.0 == p)
            .map(|i| PICK + i as u32)
    };
    let mut goes = GOES.into_iter().filter(|p| *p != period);
    let mut gone = Vec::new();
    while buttons
        .iter()
        .map(|b| parts::plain_width(g, b.1))
        .sum::<f32>()
        > r.w + 8.0 - FACTS
    {
        let Some(p) = goes.next() else { break };
        buttons.retain(|b| Some(b.0) != pick(p));
        gone.push(p);
    }
    // The text of the last one ends where everything else does.
    let mut x = r.x + r.w + 8.0;
    let mut placed = Vec::new();
    for (id, text, on) in buttons {
        let w = parts::plain_width(g, text);
        x -= w;
        placed.push((id, text, on, rect(x, r.y, w, r.h)));
    }
    // Added from the left, so Tab goes the way the eye does.
    for (id, text, on, at) in placed.into_iter().rev() {
        let name = match id {
            PERIOD => t!("Time period"),
            ZOOM_OUT => t!("Zoom out"),
            _ => lang::get(PERIODS[(id - PICK) as usize].1),
        };
        parts::plain(g, ui, id, at, text, Some(on), name, t);
        if let Some(widget) = ui.widgets.last_mut().filter(|w| w.id == PERIOD) {
            widget.expanded = Some(false);
            widget.value = period.label().into();
        }
        if id == PERIOD && take(&mut m.timebar.menu) {
            let item = |(i, (p, label)): (usize, &(Period, &'static str))| {
                MenuItem::new(lang::get(label), PICK + i as u32).checked(*p == period)
            };
            let all = PERIODS.iter().enumerate();
            ui.open_menu(Menu {
                owner: PERIOD,
                anchor: at,
                items: all
                    .filter(|p| !short(p.1 .0) || gone.contains(&p.1 .0))
                    .map(item)
                    .chain(compare::menu_item(m))
                    .collect(),
            });
        }
    }
    x
}

const BACK: &str = n!("Return to live");

/// Width of the button that `draw_return` draws.
pub fn return_width(g: &mut Gfx) -> f32 {
    kit::button_width(g, lang::get(BACK))
}

/// In `r`, beside the headline, which says what time is shown.
pub fn draw_return(g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
    let at = rect(r.x, r.y + (r.h - CONTROL_H) / 2.0, r.w, CONTROL_H);
    kit::button(g, ui, RETURN, at, lang::get(BACK), Look::Main, true, t);
}

/// Left and right edge of the frame around `part`, never too thin to be grabbed.
fn frame_px(m: &Monitor, part: (i64, i64)) -> (f32, f32) {
    let track = m.timebar.track;
    let axis = slider_axis(m);
    let at = |t: i64| (axis.x(t) as f32).clamp(0.0, track.w);
    let (a, b) = (at(part.0), at(part.1));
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
        // A year has the same day at both ends.
        if len > 300 * DAY {
            i64::MAX
        } else {
            len.max(DAY + 1)
        }
    } else {
        len
    };
    let ends = [from, to].map(|at| fmt::axis_time(at, shown));
    let texts = ends.each_ref().map(|s| g.text_width(s, SMALL).ceil() + 1.0);
    let side = texts[0].max(texts[1]) + 12.0;
    let track = rect(r.x + side, r.y, (r.w - 2.0 * side).max(24.0), r.h);
    for (text, x, align) in [
        (&ends[0], r.x, Align::Left),
        (&ends[1], r.x + r.w - side, Align::Right),
    ] {
        let at = rect(x, r.y, side, r.h);
        g.text(text, at, SMALL, t.text_secondary, align);
    }
    g.rrect(track, 6.0, Some(faded(t.text, 0.05)), edge(t));
    let (pts, step, measure) = match &m.timebar.back {
        Some(b) => (&b.pts[..], b.step, b.measure),
        None => (m.points(), m.timebar.level.secs(), m.view.measure),
    };
    // It has no room for the peaks, so its height is that of the averages.
    let flat = |p: &Pt| Pt { peak: p.avg, ..*p };
    let pts: Vec<Pt> = pts.iter().map(flat).collect();
    let scale = m.scale(&pts, measure);
    let at = rect(track.x, track.y + 6.0, track.w, track.h - 9.0);
    // Paler than the graph itself, so that the frame stands out.
    let pale = Theme {
        accent: if high_contrast_theme(t) {
            t.accent
        } else {
            mixed(t.accent, t.bg_bottom, 0.5)
        },
        ..t.clone()
    };
    graph::draw(g, at, &pts, &scale, measure, step, &pale);
    (m.timebar.slider, m.timebar.track) = (r, track);

    let part = match m.timebar.drag {
        Some(Drag::Frame { range, .. }) => range,
        _ => m.visible(),
    };
    let (a, b) = frame_px(m, part);
    let held = ui.hot == Some(SLIDER + m.timebar.moves % 2) || m.timebar.drag.is_some();
    let frame = rect(a, r.y + 0.75, b - a, r.h - 1.5);
    let (fill, line) = if held { (0.16, 2.0) } else { (0.10, 1.5) };
    g.rrect(
        frame,
        6.0,
        Some(faded(t.accent, fill)),
        Some((t.accent, line)),
    );
    // The two ends can be taken.
    for x in [a, b] {
        let grip = rect(x - 3.0, r.y + r.h / 2.0 - 8.0, 6.0, 16.0);
        g.rrect(grip, 3.0, Some(t.accent), None);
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
        ..Widget::new(id, Role::Image, r, t!("Range slider"))
    });
}

fn draw_form(m: &Monitor, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
    let Some(form) = &m.timebar.form else { return };
    let mut x = r.x;
    for (id, label, text) in [(FROM, t!("From"), &form.from), (TO, t!("To"), &form.to)] {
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
        let hint = t!("YYYY-MM-DD HH:MM");
        text.draw(g, inner, hint, ui.focus == Some(id), t);
        let name = match (id, error) {
            (_, Some(error)) => format!("{label}. {error}"),
            (FROM, _) => t!("From, like 2026-12-26 14:30").into(),
            _ => t!("To, like 2026-12-26 14:30").into(),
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
    g.text(t!("Show"), show, TEXT, t.on_accent, Align::Center);
    ui.add(Widget {
        action: SHOW,
        ..Widget::new(SHOW, Role::Button, show, t!("Show this range"))
    });
    let close = rect(show.x + 66.0, r.y + 2.5, 28.0, 28.0);
    if ui.hot == Some(CANCEL) {
        g.rrect(close, 14.0, Some(t.nav_pill), edge(t));
    }
    let icon = rect(close.x + 7.0, close.y + 7.0, 14.0, 14.0);
    g.icon("close", icon, t.text);
    ui.add(Widget {
        action: CANCEL,
        ..Widget::new(CANCEL, Role::Button, close, t!("Cancel"))
    });
}

/// The nearest 1024th of a DIP. Computing with that is exact at all usual scales.
fn exact(v: f32) -> f32 {
    (v * 1024.0).round() / 1024.0
}

/// There is a tooltip, of the mouse or of a moment chosen by keyboard.
pub fn floats(m: &Monitor) -> bool {
    m.timebar.hover.is_some()
}

/// Where `draw_over` draws what follows the mouse now. The upper and lower edge stay the same as
/// long as the rest of the screen does. `None` when nothing follows it.
pub fn over(m: &Monitor, r: Rect) -> Option<Rect> {
    let st = &m.timebar;
    let plot = plot_rect(m.layout.graph);
    let (left, right) = (plot.x, plot.x + plot.w);
    let hover = st.hover.as_ref().filter(|h| h.x.is_some());
    let line = hover.map(|h| m.x_at(h.t).clamp(left, right));
    let (a, b) = match st.drag {
        Some(Drag::Select { t, x0, x }) => {
            let ends = [x0, m.x_at(t), x].map(|x| x.clamp(left, right));
            let [a, b, c] = ends;
            (a.min(b).min(c), a.max(b).max(c))
        }
        _ => (line?, line?),
    };
    let tip_h = TIP_MAX + lines_max(m) as f32 * LINE;
    let tip = tooltip_place(m, line.unwrap_or(left), tip_h, r);
    let (mut from, mut to) = (a - 2.0, b + 2.0);
    if line.is_some() {
        // With its shadow.
        (from, to) = (from.min(tip.x - 10.0), to.max(tip.x + tip.w + 10.0));
    }
    let top = (plot.y - 2.0).min(tip.y - 7.0);
    let bottom = (plot.y + plot.h + 8.0).max(tip.y + tip.h + 13.0);
    // Inside the screen, which is what it is cut to.
    let (from, to) = (from.max(r.x), to.min(r.x + r.w));
    let (top, bottom) = (top.max(r.y), bottom.min(r.y + r.h));
    Some(rect(from, top, to - from, bottom - top))
}

/// What lies over the rest of the screen `r`, such as the tooltip. Drawn last. What follows the
/// mouse has to be inside `over`.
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
            let [a, b] = [start, x].map(|x| exact(x.clamp(left, right)));
            let area = rect(a.min(b), plot.y, (a - b).abs(), plot.h);
            g.rrect(area, 0.0, Some(faded(t.accent, 0.22)), None);
            for x in [a, b] {
                g.line((x, plot.y), (x, bottom), t.accent, 1.0, false);
            }
        }
    }
    let seen = |x: f32| (left..=right).contains(&x);
    let place = |t: i64| Some(m.x_at(t)).filter(|x| seen(*x)).map(exact);
    let hover = m.timebar.hover.as_ref();
    let hover = hover.and_then(|h| Some((h, place(h.t)?)));
    let tip_x = hover.map(|h| h.1);
    if let Some((_, x)) = hover.filter(|h| h.0.x.is_some()) {
        g.line((x, plot.y), (x, bottom + 6.0), t.text_secondary, 1.0, false);
    }
    if let Some((at, x)) = m.view.pinned.and_then(|p| Some((p, place(p)?))) {
        g.line((x, plot.y), (x, bottom), t.text, 1.5, false);
        // Where it is on the graph is what the headline and the list are about.
        g.rrect(
            rect(x - 4.0, plot.y - 4.0, 8.0, 8.0),
            4.0,
            Some(t.text),
            None,
        );
        let mark = rect(x - 4.0, plot.y - 4.0, 8.0, plot.h + 8.0);
        ui.add(Widget {
            action: PIN,
            value: pinned_text(m).unwrap_or_default(),
            ..Widget::new(moment_id(at), Role::Image, mark, t!("Pinned moment"))
        });
        m.timebar.mark = mark;
    }
    if let Some((h, x)) = m.timebar.hover.as_ref().zip(tip_x) {
        draw_tooltip(m, g, h, x, r, t);
    }
}

/// Value of an app for the graph of `measure`, from a row of `n` seconds. 0 also when unknown.
pub fn app_value(e: &Entry, measure: Measure, n: u32) -> u64 {
    let rate = |a: usize, b: usize| e.v[a].saturating_add(e.v[b]) / u64::from(n.max(1));
    match measure {
        Measure::Cpu => e.v[A_CPU],
        Measure::Mem => e.v[A_MEM],
        Measure::Disk => rate(A_DISK_R, A_DISK_W),
        Measure::Gpu => e.v[A_GPU],
        Measure::Net => rate(A_NET_RX, A_NET_TX),
        Measure::Procs => e.v[A_PROCS],
        // An app has no temperature: what it does to that of the PC is its use of the CPU.
        Measure::Temp => e.v[A_CPU],
        Measure::Power => e.v[A_ENERGY] / u64::from(n.max(1)),
    }
}

/// Text for an `app_value`. Memory is a size here, not a share as on the graph.
pub fn app_text(measure: Measure, v: u64) -> String {
    match measure {
        Measure::Mem => fmt::bytes(v.saturating_mul(1024)),
        Measure::Temp => value_text(Measure::Cpu, v),
        _ => value_text(measure, v),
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
    let measure = m.view.measure;
    // Of the chosen disk or graphics card, if there is one.
    let own = own::device(&m.view).map(|_| own::apps(&row.by_dev, &m.view).unwrap_or_default());
    let (apps, n) = own
        .as_ref()
        .map_or((apps, row.sys.n), |(apps, n)| (&apps[..], *n));
    let text = |v: u64| app_text(measure, v);
    let per_sec = matches!(measure, Measure::Disk | Measure::Net | Measure::Power);
    let total = value(&m.view, row).map(|v| {
        let v = if per_sec {
            v / f64::from(row.sys.n.max(1))
        } else {
            v
        };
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
        let none = if id == 0 {
            t!("Not assigned")
        } else {
            t!("Unknown app")
        };
        names.meta(id).map_or(none.into(), |a| a.name.clone())
    };
    Tip {
        total: total.map(|v| total_text(measure, v, &row.sys)),
        none: used.is_empty().then_some(if total == Some(0) {
            t!("No app used it")
        } else {
            t!("Not known per app")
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
    let y = exact(top.min(r.y + r.h - GAP - h).max(r.y + GAP));
    if left >= w || left >= right {
        let w = w.min(left);
        rect(x - 5.0 - w, y, w, h)
    } else {
        rect(x + POINTER, y, w.min(right), h)
    }
}

/// Height of one of `lines` in the tooltip.
const LINE: f32 = 20.0;
/// The most that `draw_tooltip` needs without `lines`: two lines, 5 apps, the note and the footer.
const TIP_MAX: f32 = 48.0 + 24.0 * TOP as f32 + 20.0 + 40.0;

fn tooltip_place(m: &Monitor, x: f32, h: f32, r: Rect) -> Rect {
    let area = m.layout.graph;
    tooltip_rect(x, 320.0, h, area.y + 0.6 * area.h, r)
}

fn draw_tooltip(m: &Monitor, g: &mut Gfx, h: &Hover, x: f32, r: Rect, t: &Theme) {
    const PAD: f32 = 16.0;
    const ROW: f32 = 24.0;
    let known = m.timebar.moment.as_ref().filter(|_| !h.gap);
    let current = known.filter(|k| k.t == h.t);
    let row = known.and_then(|k| k.row.as_ref());
    let tip = row.map(|(row, apps)| tip(m, row, apps));
    let tip = tip.unwrap_or_else(|| Tip {
        none: current.map(|_| t!("Not known per app")),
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
        .filter(|_| rows > 0 && m.view.measure == Measure::Temp)
        .map(|_| t!("Apps by CPU use"));
    let footer = tip.others.is_some() || (rows == TOP && row.is_none());
    let lines = if h.gap {
        // Whether the PC was off or only this program is not known.
        vec![(from_to(m, hole_at(m, h.t)).into(), String::new())]
    } else {
        lines(m, h.t)
    };
    let mut height = 48.0 + rows as f32 * ROW + lines.len() as f32 * LINE;
    height += if note.is_some() { 20.0 } else { 0.0 };
    height += if footer { 40.0 } else { 0.0 };
    if rows > 0 && !footer {
        height += 8.0;
    }
    let at = tooltip_place(m, x, height, r);
    if high_contrast_theme(t) {
        g.rrect(at, 8.0, Some(t.tooltip), Some((t.on_tooltip, 1.0)));
    } else {
        // Its shadow; the panel itself is covered.
        popup(g, at, 8.0, t);
        g.rrect(at, 8.0, Some(t.tooltip), None);
    }

    let wide = at.w - 2.0 * PAD;
    let pair = |g: &mut Gfx, y: f32, a: &str, b: &str, font: Font, ink: (Color, Color)| {
        let w = g.text_right(b, rect(at.x + PAD, y, wide, ROW), font, ink.1);
        let w = w.ceil() + 1.0;
        let left = rect(at.x + PAD, y, (wide - w - 10.0).max(0.0), ROW);
        g.text(a, left, font, ink.0, Align::Left);
    };
    let time = if h.gap {
        t!("Nothing recorded").into()
    } else {
        when(m, h.t, m.timebar.level == Level::S1)
    };
    // Until the row itself is known, the value is that of the point.
    let total = if h.gap {
        String::new()
    } else {
        let of_row = current.and(tip.total);
        let of_point = || point_text(m, h.t);
        of_row.or_else(of_point).unwrap_or_default()
    };
    let solid = t.on_tooltip;
    let soft = faded(solid, 0.75);
    pair(g, at.y + 12.0, &time, &total, SMALL, (soft, solid));
    let mut y = at.y + 36.0;
    for (name, value) in &lines {
        pair(g, y - 2.0, name, value, SMALL, (soft, solid));
        y += LINE;
    }
    y += 4.0;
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
        let text = tn!(
            n = *count,
            "Click graph to see {n} other",
            "Click graph to see {n} others"
        );
        let y = at.y + at.h - PAD - ROW + 4.0;
        pair(g, y, &text, sum, SMALL, (ink(0.75), ink(0.75)));
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::rc::Rc;
    use std::sync::mpsc::{channel, Receiver};
    use std::sync::{Arc, OnceLock};

    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Gdi::{InvalidateRect, UpdateWindow};
    use windows::Win32::System::Threading::{GetCurrentThread, GetCurrentThreadId};
    use windows::Win32::System::WindowsProgramming::QueryThreadCycleTime;
    use windows::Win32::UI::Controls::WM_MOUSELEAVE;
    use windows::Win32::UI::WindowsAndMessaging::*;

    use super::*;
    use crate::db::Db;
    use crate::pack;
    use crate::recorder::{self, test_dir, Shared, WriterMsg};
    use crate::rollup::sparse;
    use crate::ui::gfx::testutil::*;
    use crate::ui::screens::{Cmd, Panel};
    use crate::ui::theme::{resolve, Accent, Mode};
    use crate::ui::window;
    use std::time::{Duration, Instant};

    const T0: i64 = 1_800_000_000;
    const GB: u64 = 1024 * 1024; // in KiB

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

    fn sys(n: u32, cpu: u64) -> SysVals {
        let mut sys = SysVals {
            n,
            ..SysVals::default()
        };
        for (i, v) in [
            (S_CPU, cpu),
            (S_MEM, 16 * GB),
            (S_MEM_TOTAL, 32 * GB),
            (S_DISK_R, 3000 * u64::from(n)),
            (S_DISK_W, 1000 * u64::from(n)),
            (S_NET_RX, 30_000 * u64::from(n)),
            (S_NET_TX, 7_000 * u64::from(n)),
        ] {
            sys.v[i] = Some(v);
        }
        sys
    }

    /// Row of one second, with a full list every minute as the recorder writes them.
    fn row(t: i64, cpu: u64) -> Row {
        let app = |id| entry(id, &[(A_CPU, cpu / 2), (A_MEM, GB), (A_PROCS, 1)]);
        let apps = if t % 60 == 0 {
            pack::encode(&[app(1), entry(2, &[(A_MEM, 7), (A_PROCS, 3)])], true)
        } else {
            pack::encode(&[entry(1, &[(A_CPU, cpu / 2)])], false)
        };
        Row {
            t,
            sys: sys(1, cpu),
            dev: pack::encode(&[], true),
            apps,
            by_dev: Vec::new(),
        }
    }

    fn push(m: &Monitor, row: Row) {
        let ring = &mut lock(&m.shared.live).ring;
        ring.push_back(row);
        if ring.len() > 330 {
            ring.pop_front();
        }
    }

    fn tick(m: &mut Monitor, t: i64) {
        push(m, row(t, 1000));
        m.on_event(&Event::Tick);
    }

    /// A screen whose ring holds the last 330 seconds before `T0`, and the questions it asks.
    fn screen() -> (Monitor, Receiver<WriterMsg>) {
        let shared = Shared::new(None);
        shared.recording.store(true, Relaxed);
        let (tx, rx) = channel();
        shared.writer.set(tx).ok().unwrap();
        lock(&shared.live)
            .ring
            .extend((T0 - 330..T0).map(|t| row(t, 1000)));
        (Monitor::new(shared), rx)
    }

    /// The questions since the last call, without those for the graphs of the app list.
    fn asked(rx: &Receiver<WriterMsg>) -> Vec<(Query, u64)> {
        rx.try_iter()
            .filter_map(|msg| match msg {
                WriterMsg::Query(Query::Rows { .. }, _) => None,
                WriterMsg::Query(q, id) => Some((q, id)),
                _ => None,
            })
            .collect()
    }

    fn reply(m: &mut Monitor, id: u64, reply: Reply) -> bool {
        lock(&m.shared.replies).push((id, reply));
        m.on_event(&Event::QueryDone)
    }

    /// Seconds are stored for a day and minutes for ten.
    const STORED: [Option<(i64, i64)>; 3] = [
        Some((T0 - DAY, T0 - 1)),
        Some((T0 - 10 * DAY, T0 - 60)),
        Some((T0 - 10 * DAY, T0 - 300)),
    ];

    fn pt(t: i64, avg: f64, n: u32) -> Pt {
        Pt {
            t,
            avg,
            peak: avg,
            n,
        }
    }

    /// Answers everything, the graph with one point of `avg` for the whole range. Returns the
    /// graph questions.
    fn serve(m: &mut Monitor, rx: &Receiver<WriterMsg>, avg: f64) -> Vec<Query> {
        let mut graphs = Vec::new();
        for _ in 0..20 {
            for (q, id) in asked(rx) {
                let answer = match q {
                    Query::Bounds | Query::BoundsOf { .. } => Reply::Bounds(STORED),
                    Query::Graph { from, to, .. } => {
                        graphs.push(q);
                        Reply::Graph(vec![pt(from, avg, (to - from - 20) as u32)])
                    }
                    _ => Reply::Failed,
                };
                reply(m, id, answer);
            }
        }
        graphs
    }

    fn choose(m: &mut Monitor, p: Period) {
        let at = PERIODS.iter().position(|x| x.0 == p).unwrap();
        m.on_event(&Event::Action(PICK + at as u32));
    }

    fn press(m: &mut Monitor, id: u32, vk: VIRTUAL_KEY, ctrl: bool, shift: bool) -> bool {
        m.focus = Some(id);
        m.on_event(&Event::Key {
            vk: vk.0,
            ctrl,
            shift,
        })
    }

    fn plot(m: &Monitor) -> Rect {
        plot_rect(m.layout.graph)
    }

    /// Presses, moves and releases as the window reports it, with the action that follows a
    /// click on one widget.
    fn drag(m: &mut Monitor, from: (f32, f32), to: (f32, f32)) {
        let on = |m: &Monitor, p: (f32, f32)| target(m, p.0, p.1);
        let down = on(m, from);
        m.on_event(&Event::MouseDown {
            x: from.0,
            y: from.1,
        });
        if from != to {
            m.on_event(&Event::MouseMove { x: to.0, y: to.1 });
        }
        let up = on(m, to);
        m.on_event(&Event::MouseUp { x: to.0, y: to.1 });
        if let Some(id) = down.filter(|id| Some(*id) == up) {
            let action = if id == SLIDER { SLIDER } else { PIN };
            m.on_event(&Event::Action(action));
        }
    }

    /// The places that `draw` sets.
    fn lay_slider(m: &mut Monitor) {
        let r = m.layout.time_controls;
        m.timebar.slider = r;
        m.timebar.track = rect(r.x + 200.0, r.y, 500.0, r.h);
    }

    #[test]
    fn periods() {
        assert_eq!(period_range(Period::Hours3, T0, None), (T0 - 10_800, T0));
        assert_eq!(
            period_range(Period::AllTime, 900, Some((100, 900))),
            (100, 900)
        );
        assert_eq!(period_range(Period::AllTime, T0, None), (T0 - 300, T0));
        // One row, just stored; and only rows from the future, after the clock was set back.
        for t in [T0 - 5, T0 + 9000] {
            assert_eq!(
                period_range(Period::AllTime, T0, Some((t, t))),
                (T0 - 300, T0)
            );
        }
        for (p, label) in PERIODS {
            let (from, to) = period_range(p, 5, Some((i64::MIN, i64::MAX)));
            assert!(from < to && !label.is_empty());
        }
    }

    #[test]
    fn zooming_by_drag() {
        let all = &Axis::plain((0, 1000), 1000.0);
        assert_eq!(zoom(all, 100.0, 300.0), Some((100, 300)));
        assert_eq!(zoom(all, 300.0, 100.0), Some((100, 300)));
        assert_eq!(zoom(all, 100.0, 103.0), None, "a click");
        // From and to the outside.
        assert_eq!(zoom(all, -50.0, 200.0), Some((0, 200)));
        assert_eq!(zoom(all, 900.0, 5000.0), Some((900, 1000)));
        assert_eq!(zoom(all, -50.0, -10.0), None);
        assert_eq!(zoom(all, 1010.0, 1090.0), None);
        // Never shorter than ten seconds, also at the edges.
        assert_eq!(zoom(all, 500.0, 504.0), Some((497, 507)));
        assert_eq!(zoom(all, 0.0, 5.0), Some((0, 10)));
        assert_eq!(zoom(all, 995.0, 1000.0), Some((990, 1000)));
        assert_eq!(zoom(&Axis::plain((0, 4), 1000.0), 0.0, 5.0), Some((0, 4)));
    }

    #[test]
    fn frame_moves_and_resizes() {
        let whole = (0, 1000);
        assert_eq!(moved(whole, (200, 300), Grip::All, 50), (250, 350));
        assert_eq!(moved(whole, (200, 300), Grip::All, -999), (0, 100));
        assert_eq!(moved(whole, (200, 300), Grip::All, 999), (900, 1000));
        assert_eq!(moved(whole, (200, 300), Grip::Left, 999), (290, 300));
        assert_eq!(moved(whole, (200, 300), Grip::Left, -999), (0, 300));
        assert_eq!(moved(whole, (200, 300), Grip::Right, -999), (200, 210));
        assert_eq!(moved(whole, (200, 300), Grip::Right, 999), (200, 1000));
        assert_eq!(moved((0, 4), (0, 4), Grip::Left, 3), (0, 4));
    }

    #[test]
    fn five_minutes_never_ask() {
        let (mut m, rx) = screen();
        for t in T0..T0 + 700 {
            tick(&mut m, t);
        }
        choose(&mut m, Period::Min5);
        let p = plot(&m);
        drag(&mut m, (p.x + 400.0, p.y + 9.0), (p.x + 500.0, p.y + 9.0));
        assert!(
            matches!(m.view.range, Range::Fixed(..)),
            "a part of the ring"
        );
        assert!(m.points().len() > 30);
        assert_eq!(asked(&rx).len(), 0);
        assert_eq!(m.timebar.note, None);
    }

    #[test]
    fn a_long_range_is_asked_for_only_when_needed() {
        let (mut m, rx) = screen();
        choose(&mut m, Period::Hours3);
        assert_eq!(m.view.range, Range::Live(10_800));
        let graphs = serve(&mut m, &rx, 500.0);
        let [Query::Graph {
            level: Level::S1,
            from,
            to,
            buckets,
            ..
        }] = graphs[..]
        else {
            panic!("{graphs:?}");
        };
        assert_eq!((from, to), (T0 - 10_800, T0));
        assert_eq!(buckets, plot(&m).w as u32);
        // It follows the clock with the rows of the ring for a tenth of its length.
        for t in T0..T0 + 1079 {
            tick(&mut m, t);
        }
        assert_eq!(asked(&rx).len(), 0);
        assert_eq!(m.visible().1, T0 + 1079);
        let seconds: u32 = m.points().iter().filter(|p| p.t > T0).map(|p| p.n).sum();
        assert!(seconds > 1000, "{seconds}");
        tick(&mut m, T0 + 1079);
        assert_eq!(serve(&mut m, &rx, 500.0).len(), 1);
        // The clock goes back.
        tick(&mut m, T0);
        assert_eq!(serve(&mut m, &rx, 500.0).len(), 1);
        // The window becomes much wider, and then stays so.
        m.layout.graph.w *= 2.0;
        for t in T0 + 1..T0 + 9 {
            tick(&mut m, t);
            assert_eq!(serve(&mut m, &rx, 500.0).len(), usize::from(t == T0 + 1));
        }
        // A fixed range stands still.
        m.set_view(View {
            range: Range::Fixed(T0 - 9000, T0 - 5000),
            ..m.view
        });
        assert_eq!(serve(&mut m, &rx, 500.0).len(), 1);
        for t in T0 + 9..T0 + 1000 {
            tick(&mut m, t);
        }
        assert_eq!(asked(&rx).len(), 0);
    }

    #[test]
    fn the_level_reaches_back_to_the_range() {
        let (mut m, rx) = screen();
        // The seconds of that time are gone; the minute it starts in began before it.
        let from = T0 - 5 * DAY + 30;
        m.set_view(View {
            range: Range::Fixed(from, from + 20),
            ..m.view
        });
        let graphs = serve(&mut m, &rx, 1.0);
        let Query::Graph {
            level, from: asked, ..
        } = graphs[0]
        else {
            panic!();
        };
        assert_eq!((level, asked), (Level::M1, from - 30));
    }

    #[test]
    fn old_answers_change_nothing() {
        let (mut m, rx) = screen();
        let first = m.points().to_vec();
        choose(&mut m, Period::Hours3);
        let (_, bounds_a) = asked(&rx)[0];
        assert_eq!(m.points(), first, "the picture stays while it waits");
        choose(&mut m, Period::Day1);
        let (_, bounds_b) = asked(&rx)[0];
        assert!(!reply(&mut m, bounds_a, Reply::Bounds(STORED)));
        assert_eq!(asked(&rx).len(), 0);
        reply(&mut m, bounds_b, Reply::Bounds(STORED));
        let (_, day) = asked(&rx)[0];
        assert_eq!(m.points(), first);
        // Another tab and back, with the first answer still on its way.
        let measure = |m: &mut Monitor, measure| m.set_view(View { measure, ..m.view });
        measure(&mut m, Measure::Disk);
        measure(&mut m, Measure::Cpu);
        let now = asked(&rx);
        assert_eq!(now.len(), 2);
        reply(&mut m, now[1].1, Reply::Bounds(STORED));
        let (_, last) = asked(&rx)[0];
        assert!(!reply(
            &mut m,
            day,
            Reply::Graph(vec![pt(T0 - DAY, 7.0, 86_380)])
        ));
        assert!(!reply(&mut m, now[0].1, Reply::Failed));
        assert!(!reply(&mut m, last + 100, Reply::Failed));
        assert_eq!(m.points(), first);
        assert!(m.timebar.waiting());
        assert!(reply(
            &mut m,
            last,
            Reply::Graph(vec![pt(T0 - DAY, 9.0, 86_380)])
        ));
        assert_eq!(m.points()[1], pt(T0 - DAY, 9.0, 86_380));
        assert!(!m.timebar.waiting());
        // A new question for the same range that fails leaves the points where they are.
        ask_bounds(&mut m);
        let (_, id) = asked(&rx)[0];
        let before = m.points().to_vec();
        reply(&mut m, id, Reply::Failed);
        assert_eq!(m.points(), before);
        assert_eq!(m.timebar.level, Level::M1);
    }

    #[test]
    fn no_history() {
        // Still being opened: asked again after 2, 4, 8 ... ticks.
        let (mut m, rx) = screen();
        choose(&mut m, Period::Hours3);
        let mut at = Vec::new();
        for t in 0..200 {
            for (_, id) in asked(&rx) {
                at.push(t);
                assert!(reply(&mut m, id, Reply::Failed));
            }
            tick(&mut m, T0 + t);
        }
        assert_eq!(at, [0, 2, 6, 14, 30, 62, 126, 190]);
        assert_eq!(m.timebar.note, Some("History is being opened"));
        assert!(m.points().len() > 20, "what the ring has");
        assert!(spoken(&m).contains("History is being opened. Nothing recorded, "));
        serve(&mut m, &rx, 1.0);
        for t in 200..264 {
            tick(&mut m, T0 + t);
            serve(&mut m, &rx, 1.0);
        }
        assert_eq!(m.timebar.note, None, "it is there now");
        // Off, and without a writer.
        for writer in [true, false] {
            let (mut m, rx) = screen();
            m.shared.recording.store(false, Relaxed);
            if !writer {
                drop(rx);
                choose(&mut m, Period::Day1);
            } else {
                choose(&mut m, Period::Day1);
                let id = asked(&rx)[0].1;
                reply(&mut m, id, Reply::Failed);
            }
            assert_eq!(m.timebar.note, Some("History is off"));
            choose(&mut m, Period::AllTime);
            if !m.timebar.waiting() {
                assert_eq!(m.view.range, LIVE);
            }
            choose(&mut m, Period::Min5);
            assert_eq!(m.timebar.note, None);
            assert_eq!(m.points().len(), 302);
        }
    }

    #[test]
    fn all_time_grows() {
        let (mut m, rx) = screen();
        choose(&mut m, Period::AllTime);
        assert_eq!(m.view.range, LIVE, "the old one until the answer");
        let graphs = serve(&mut m, &rx, 1.0);
        assert_eq!(m.view.range, Range::Live(10 * DAY));
        assert!(matches!(
            graphs[..],
            [Query::Graph {
                level: Level::M1,
                ..
            }]
        ));
        assert_eq!(range_text(&m), "all time");
        for bounds in [[None; 3], [Some((T0 - 3, T0 - 3)), None, None]] {
            let (mut m, rx) = screen();
            choose(&mut m, Period::AllTime);
            let id = asked(&rx)[0].1;
            reply(&mut m, id, Reply::Bounds(bounds));
            assert_eq!(m.view.range, LIVE);
            assert!(!m.timebar.waiting() && asked(&rx).is_empty());
            assert_eq!(m.points().len(), 302);
            // It begins at the oldest row, however long the window stays open.
            for t in T0..T0 + 1000 {
                tick(&mut m, t);
                for (q, id) in asked(&rx) {
                    let answer = match q {
                        Query::BoundsOf { .. } => Reply::Bounds([Some((T0 - 3, t)), None, None]),
                        _ => Reply::Graph(Vec::new()),
                    };
                    reply(&mut m, id, answer);
                    for (_, id) in asked(&rx) {
                        reply(&mut m, id, Reply::Graph(Vec::new()));
                    }
                }
            }
            let start = m.visible().0;
            assert!((T0 - 3..T0 + 10).contains(&start), "{}", start - T0);
        }
    }

    #[test]
    fn zoom_pin_and_back() {
        let (mut m, rx) = screen();
        choose(&mut m, Period::Hours3);
        serve(&mut m, &rx, 500.0);
        let p = plot(&m);
        let y = p.y + 20.0;
        let whole = m.visible();
        drag(&mut m, (p.x + p.w * 0.25, y), (p.x + p.w * 0.5, y));
        let Range::Fixed(from, to) = m.view.range else {
            panic!();
        };
        assert!((from - (whole.0 + 2700)).abs() < 16 && (to - (whole.0 + 5400)).abs() < 16);
        assert_eq!(m.view.pinned, None, "a drag is not a click");
        assert_eq!(
            serve(&mut m, &rx, 500.0).len(),
            1,
            "the slider keeps its points"
        );
        assert_eq!(span(&m), whole);
        // Further in, then out in one step.
        drag(&mut m, (p.x + 10.0, y), (p.x + 300.0, y));
        assert_eq!(span(&m), whole);
        assert!(m.visible().1 < to);
        m.on_event(&Event::Action(ZOOM_OUT));
        assert_eq!(m.view.range, Range::Live(10_800));
        assert_eq!(m.timebar.period, Period::Hours3);
        serve(&mut m, &rx, 500.0);

        // From beside the plot, and to outside of the window.
        drag(&mut m, (2.0, y), (p.x + 100.0, y));
        assert_eq!(m.visible().0, whole.0);
        assert!(zoom_out(&mut m));
        serve(&mut m, &rx, 500.0);
        drag(&mut m, (p.x + p.w - 100.0, y), (5000.0, y - 900.0));
        assert_eq!(m.visible().1, whole.1);
        // Cut off: nothing is selected, and the button is not down any more.
        let view = m.view;
        m.on_event(&Event::MouseDown { x: p.x + 9.0, y });
        m.on_event(&Event::MouseMove { x: p.x + 90.0, y });
        assert!(m.on_event(&Event::MouseLeave));
        m.on_event(&Event::MouseMove { x: p.x + 190.0, y });
        assert_eq!(m.view, view);
        assert!(m.timebar.drag.is_none());

        // Esc: pinned, then zoomed, then not ours.
        assert!(zoom_out(&mut m));
        serve(&mut m, &rx, 500.0);
        show_part(&mut m, (whole.0, whole.0 + 5000));
        serve(&mut m, &rx, 500.0);
        drag(&mut m, (p.x + 200.0, y), (p.x + 201.0, y));
        assert_eq!(m.view.pinned, Some(m.points()[1].t));
        assert!(spoken(&m).contains("pinned at"));
        let esc = |m: &mut Monitor| press(m, GRAPH, VK_ESCAPE, false, false);
        assert!(esc(&mut m));
        assert_eq!(m.view.pinned, None);
        assert!(m.timebar.back.is_some());
        assert!(esc(&mut m));
        assert_eq!(m.view.range, Range::Live(10_800));
        assert!(!esc(&mut m));

        // Return to live from a pin in a part, and from a custom range.
        serve(&mut m, &rx, 500.0);
        show_part(&mut m, (whole.0, whole.0 + 5000));
        set_pin(&mut m, Some(whole.0 + 7));
        m.on_event(&Event::Action(RETURN));
        assert_eq!((m.view.range, m.view.pinned), (Range::Live(10_800), None));
        m.set_view(View {
            range: Range::Fixed(T0 - 9000, T0 - 8000),
            ..m.view
        });
        assert_eq!(m.timebar.period, Period::Custom);
        m.on_event(&Event::Action(RETURN));
        assert_eq!((m.view.range, m.timebar.period), (LIVE, Period::Min5));
    }

    #[test]
    fn a_click_is_not_also_an_action() {
        let (mut m, _rx) = screen();
        let p = plot(&m);
        let at = |i: i64| (p.x + (i as f32 + 0.5) / 300.0 * p.w, p.y + 5.0);
        drag(&mut m, at(100), at(100));
        assert_eq!(m.view.pinned, Some(T0 - 200));
        drag(&mut m, at(50), at(50));
        assert_eq!(m.view.pinned, Some(T0 - 250), "it moves there");
        // By key or a screen reader the action comes alone.
        m.on_event(&Event::Action(PIN));
        assert_eq!(m.view.pinned, None);
        m.on_event(&Event::Action(PIN));
        assert_eq!(m.view.pinned, Some(T0 - 1), "the newest");
        // Beside the plot, and in a gap, there is nothing to pin.
        let view = m.view;
        drag(&mut m, (p.x + p.w + 20.0, p.y), (p.x + p.w + 20.0, p.y));
        lock(&m.shared.live).ring.clear();
        push(&m, row(T0 + 200, 5));
        m.on_event(&Event::Tick);
        drag(&mut m, at(250), at(250));
        assert_eq!(m.view, view);
        m.timebar.hover = None;
        m.on_event(&Event::MouseMove {
            x: at(250).0,
            y: at(250).1,
        });
        assert!(m.timebar.hover.as_ref().unwrap().gap);
        assert!(m.timebar.moment.is_none());
    }

    #[test]
    fn slider_by_mouse() {
        let (mut m, rx) = screen();
        choose(&mut m, Period::Hours3);
        serve(&mut m, &rx, 500.0);
        lay_slider(&mut m);
        let track = m.timebar.track;
        let y = track.y + 10.0;
        let whole = m.visible();
        let at = |part: f32| (track.x + track.w * part, y);
        // The whole frame cannot be moved, its edges can.
        drag(&mut m, at(0.5), at(0.6));
        assert!(m.timebar.back.is_none());
        drag(&mut m, at(1.0), at(0.5));
        assert_eq!(m.visible(), (whole.0, whole.0 + 5400));
        serve(&mut m, &rx, 500.0);
        drag(&mut m, at(0.25), at(0.5));
        assert_eq!(m.visible(), (whole.0 + 2700, whole.0 + 8100));
        // While it moves, one question at a time, and the last place counts.
        serve(&mut m, &rx, 500.0);
        m.on_event(&Event::MouseDown { x: at(0.5).0, y });
        for part in [0.51, 0.55, 0.6] {
            m.on_event(&Event::MouseMove { x: at(part).0, y });
        }
        assert_eq!(asked(&rx).len(), 1);
        m.on_event(&Event::MouseLeave);
        assert_eq!(m.visible(), (whole.0 + 3780, whole.0 + 9180));
        serve(&mut m, &rx, 500.0);
        // A click beside the frame brings it there.
        drag(&mut m, at(0.05), at(0.05));
        assert_eq!(m.visible(), (whole.0, whole.0 + 5400));
        // Back to all of it: live again.
        serve(&mut m, &rx, 500.0);
        drag(&mut m, at(0.5), at(2.0));
        assert_eq!(m.view.range, Range::Live(10_800));
    }

    /// Hours with values, each of them `(from, to)`, on a slider of 800 DIPs.
    fn with_breaks(hours: &[(i64, i64)]) -> Axis {
        let mut pts = Vec::new();
        for m in 0..=hours.last().unwrap().1 * 60 {
            let on = hours.iter().any(|h| (h.0 * 60..h.1 * 60).contains(&m));
            pts.push(pt(m * 60, 1000.0, if on { 60 } else { 0 }));
        }
        Axis::of(&pts, 60, 800.0).unwrap()
    }

    fn recorded(axis: &Axis, part: (i64, i64)) -> i64 {
        let holes = axis.breaks();
        let lost = holes.map(|b| (b.1.min(part.1) - b.0.max(part.0)).max(0));
        part.1 - part.0 - lost.sum::<i64>()
    }

    #[test]
    fn a_wide_frame_keeps_its_width_over_a_break() {
        let axis = with_breaks(&[(0, 10), (20, 30), (31, 40)]);
        assert_eq!(axis.breaks().count(), 1, "one hour is to scale");
        let start = (3600, 5 * 3600);
        let wide = axis.x(start.1) - axis.x(start.0);
        assert!(wide > 56.0);
        for dx in 0..800 {
            let part = slid(&axis, start, dx.into());
            let now = axis.x(part.1) - axis.x(part.0);
            // A second in the break is less than this too.
            assert!((now - wide).abs() < 0.1, "{dx}: {now} instead of {wide}");
            let least = recorded(&axis, start) - (28.0 * axis.per_px) as i64 - 60;
            assert!(recorded(&axis, part) >= least, "{dx}: {part:?}");
        }
        // Over it and back again is where it was, to within a second.
        let back = slid(&axis, slid(&axis, start, 400.0), -400.0);
        assert!((back.0 - start.0).abs() <= 1 && (back.1 - start.1).abs() <= 1);
    }

    #[test]
    fn a_narrow_frame_never_stands_in_a_break() {
        let axis = with_breaks(&[(0, 10), (20, 30)]);
        let len = 1200;
        let mut part = (0, len);
        let whole = axis.range();
        for dx in 0..800 {
            let part = slid(&axis, (0, len), dx.into());
            assert!((recorded(&axis, part) - len).abs() <= 1, "{dx}: {part:?}");
        }
        for dx in 0..800 {
            let part = slid(&axis, (whole.1 - len, whole.1), (-dx).into());
            assert!((recorded(&axis, part) - len).abs() <= 1, "-{dx}: {part:?}");
        }
        // Small steps, as of a key, get to the other side in both directions.
        for (dx, end) in [(1.0, whole.1), (-1.0, whole.0)] {
            for _ in 0..2000 {
                part = slid(&axis, part, dx);
                assert!((recorded(&axis, part) - len).abs() <= 60, "{part:?}");
            }
            assert!(part.0 == end || part.1 == end, "{part:?}");
        }
    }

    #[test]
    fn a_break_at_the_end_does_not_take_the_frame() {
        // Begins and ends without values.
        let axis = with_breaks(&[(10, 20), (30, 40), (50, 50)]);
        let breaks: Vec<_> = axis.breaks().collect();
        assert_eq!(breaks.len(), 3);
        let start = (12 * 3600, 12 * 3600 + 600);
        assert_eq!(slid(&axis, start, -800.0).0, breaks[0].1);
        assert_eq!(slid(&axis, start, 800.0).1, breaks[2].0);
    }

    #[test]
    fn a_new_tab_gets_points_for_the_slider_too() {
        let (mut m, rx) = screen();
        choose(&mut m, Period::Hours3);
        serve(&mut m, &rx, 500.0);
        show_part(&mut m, (T0 - 9000, T0 - 5000));
        serve(&mut m, &rx, 500.0);
        m.set_view(View {
            measure: Measure::Mem,
            ..m.view
        });
        assert_eq!(serve(&mut m, &rx, (8 * GB) as f64).len(), 2);
        let back = m.timebar.back.as_ref().unwrap();
        assert_eq!((back.measure, back.stale), (Measure::Mem, false));
        assert_eq!(back.pts[1].avg, 2500.0, "a share, as on the graph");
        assert_eq!(back.pts.last().unwrap().t, back.span.1);
        // In the ring alone, without the database.
        let (mut m, rx) = screen();
        show_part(&mut m, (T0 - 100, T0 - 50));
        m.set_view(View {
            measure: Measure::Mem,
            ..m.view
        });
        assert_eq!(asked(&rx).len(), 0);
        assert_eq!(m.timebar.back.as_ref().unwrap().pts.len(), 302);
    }

    #[test]
    fn keys() {
        let (mut m, rx) = screen();
        let go = |m: &mut Monitor, id, vk, ctrl, shift| assert!(press(m, id, vk, ctrl, shift));
        let pin = |m: &Monitor| m.view.pinned.unwrap() - T0;
        go(&mut m, GRAPH, VK_LEFT, false, false);
        assert_eq!(pin(&m), -1, "the newest");
        go(&mut m, moment_id(T0 - 1), VK_LEFT, false, false);
        go(&mut m, GRAPH, VK_LEFT, true, false);
        assert_eq!(pin(&m), -12);
        go(&mut m, GRAPH, VK_RIGHT, false, false);
        assert_eq!(pin(&m), -11);
        assert_eq!(m.timebar.moment.as_ref().unwrap().t, T0 - 11);
        go(&mut m, GRAPH, VK_HOME, false, false);
        assert_eq!(pin(&m), -300);
        go(&mut m, GRAPH, VK_LEFT, false, false);
        assert_eq!(pin(&m), -300);
        go(&mut m, GRAPH, VK_END, false, false);
        go(&mut m, GRAPH, VK_RIGHT, true, false);
        assert_eq!(pin(&m), -1);
        assert!(!press(&mut m, 0x110, VK_LEFT, false, false), "a tab");
        go(&mut m, GRAPH, VK_ESCAPE, false, false);

        assert!(press(&mut m, SLIDER, VK_LEFT, false, false));
        assert!(m.timebar.back.is_none(), "all of it cannot be moved");
        go(&mut m, SLIDER, VK_RIGHT, true, false);
        assert_eq!(m.visible(), (T0 - 270, T0));
        go(&mut m, SLIDER + 1, VK_LEFT, false, true);
        assert_eq!(m.visible(), (T0 - 270, T0 - 27));
        go(&mut m, SLIDER, VK_LEFT, false, false);
        assert_eq!(m.visible(), (T0 - 294, T0 - 51));
        go(&mut m, SLIDER, VK_HOME, false, false);
        assert_eq!(m.visible(), (T0 - 300, T0 - 57));
        go(&mut m, SLIDER, VK_END, false, false);
        assert_eq!(m.visible().1, T0);
        go(&mut m, SLIDER, VK_HOME, true, false);
        assert_eq!(m.view.range, LIVE, "all of it again");
        m.on_event(&Event::Action(SLIDER));
        assert_eq!(m.visible(), (T0 - 225, T0 - 75));
        for _ in 0..20 {
            m.on_event(&Event::Action(SLIDER));
        }
        let (from, to) = m.visible();
        assert_eq!(to - from, MIN_SECS);
        assert_eq!(asked(&rx).len(), 0);
    }

    #[test]
    fn custom_fields() {
        let (mut m, _rx) = screen();
        choose(&mut m, Period::Custom);
        assert_eq!(m.view.range, LIVE);
        assert_eq!(m.timebar.focus.take(), Some(FROM));
        let filled = |m: &Monitor| {
            let f = m.timebar.form.as_ref().unwrap();
            (f.from.text.clone(), f.to.text.clone())
        };
        assert_eq!(filled(&m), (local_text(T0 - 300), local_text(T0)));
        let write = |m: &mut Monitor, id, text: &str| {
            press(m, id, VK_A, true, false);
            for c in text.chars() {
                assert!(m.on_event(&Event::Char(c)));
            }
        };
        write(&mut m, FROM, "yesterday");
        assert!(press(&mut m, TO, VK_RETURN, false, false));
        let error = |m: &Monitor| m.timebar.form.as_ref().unwrap().error;
        let expect = Some((FROM, "Write it like 2026-12-26 14:30"));
        assert_eq!(error(&m), expect);
        assert_eq!(m.timebar.focus.take(), Some(FROM));
        let (from, to) = (T0 - 7200, T0 - 3600);
        write(&mut m, FROM, &local_text(from));
        assert_eq!(error(&m), None, "it goes when the box changes");
        write(&mut m, TO, &local_text(to));
        m.on_event(&Event::Action(SHOW));
        assert_eq!(m.view.range, Range::Fixed(from, to));
        assert!(m.timebar.form.is_none() && m.timebar.back.is_none());
        // Esc closes it and changes nothing.
        choose(&mut m, Period::Custom);
        assert_eq!(filled(&m), (local_text(from), local_text(to)));
        press(&mut m, FROM, VK_ESCAPE, false, false);
        assert!(m.timebar.form.is_none());
        assert_eq!(m.view.range, Range::Fixed(from, to));
    }

    #[test]
    fn custom_ranges_in_words() {
        let now = fmt::parse_local("2026-12-26 14:30").unwrap();
        let read = |from: &str, to: &str| custom_range(from, to, now);
        let (a, b) = ("2026-12-26 12:00", "2026-12-26 13:00");
        assert_eq!(read(a, &format!(" {b} ")), Ok((now - 9000, now - 5400)));
        for (from, to, id, error) in [
            (b, a, TO, "The end must be later than the start"),
            (a, a, TO, "The end must be later than the start"),
            ("2027-01-01 00:00", b, FROM, "This time is still to come"),
            (a, "2026-12-26 14:31", TO, "This time is still to come"),
            ("", b, FROM, "Write it like 2026-12-26 14:30"),
            (a, "26.12.2026 14:00", TO, "Write it like 2026-12-26 14:30"),
            ("2026-02-30 10:00", b, FROM, "There is no such date"),
            ("2026-13-01 10:00", b, FROM, "There is no such date"),
            ("2026-12-26 24:00", b, FROM, "There is no such time"),
            ("2026-12-26 10:60", b, FROM, "There is no such time"),
        ] {
            assert_eq!(read(from, to), Err((id, error)), "{from} {to}");
        }
        // Clocks went from 02:00 to 03:00.
        let spring = |s: &str| fmt::parse_local(s).filter(|_| !s.contains(" 02:"));
        let text = wrong("2026-03-08 02:30", spring);
        assert_eq!(text, "Clocks went forward and skipped this time");
        // And from 03:00 to 02:00: 5000 and 8600 are both 02:30.
        let autumn = |t: i64| if t == 5000 || t == 8600 { "02:30" } else { "" }.to_string();
        for t in [5000, 8600] {
            assert_eq!(widest("02:30", t, true, autumn), 5000);
            assert_eq!(widest("02:30", t, false, autumn), 8600);
        }
        assert_eq!(widest("01:00", 77, true, |_| "02:30".into()), 77);
    }

    #[test]
    fn hover_reads_the_ring() {
        let (mut m, rx) = screen();
        let p = plot(&m);
        let x = |t: i64| p.x + ((t - (T0 - 300)) as f32 + 0.5) / 300.0 * p.w;
        let y = p.y + 9.0;
        assert!(m.on_event(&Event::MouseMove { x: x(T0 - 80), y }));
        let (row, apps) = m.timebar.moment.as_ref().unwrap().row.as_ref().unwrap();
        assert_eq!(row.t, T0 - 80);
        // The second app is in the full lists only.
        assert_eq!(apps.len(), 2);
        assert_eq!((apps[0].v[A_CPU], apps[1].v[A_PROCS]), (500, 3));
        // The same point: nothing to draw.
        let same = Event::MouseMove {
            x: x(T0 - 80) + 0.4,
            y: y + 3.0,
        };
        assert!(!m.on_event(&same));
        // Under a resting pointer the graph moves on.
        tick(&mut m, T0);
        assert_eq!(m.timebar.moment.as_ref().unwrap().t, T0 - 79);
        assert!(m.on_event(&Event::MouseLeave));
        assert!(m.timebar.hover.is_none());
        assert_eq!(asked(&rx).len(), 0);
        // No full list before it in the ring: the database has one, or else it has to do.
        lock(&m.shared.live).ring.retain(|r| r.t > T0 - 239);
        assert!(from_ring(&m, T0 - 230, true).is_none());
        assert_eq!(from_ring(&m, T0 - 230, false).unwrap().1.len(), 1);
        assert!(from_ring(&m, T0 - 180, true).is_some());
        assert!(from_ring(&m, T0 - 239, false).is_none());
    }

    #[test]
    fn hover_asks_seldom() {
        let (mut m, rx) = screen();
        choose(&mut m, Period::Hours3);
        for (_, id) in asked(&rx) {
            reply(&mut m, id, Reply::Bounds(STORED));
        }
        // A point every 14 seconds, but nothing from 2000 to 4000.
        let id = asked(&rx)[0].1;
        let from = T0 - 10_800;
        let pts = (0..700).map(|i| pt(from + 14 * i, 1000.0, 14));
        let pts = pts.filter(|p| !(2000..4000).contains(&(p.t - from)));
        reply(&mut m, id, Reply::Graph(pts.collect()));
        let p = plot(&m);
        let go = |m: &mut Monitor, s: i64| {
            let x = m.x_at(from + s) + 0.01;
            m.on_event(&Event::MouseMove { x, y: p.y + 9.0 })
        };
        let time = |q: &(Query, u64)| match q.0 {
            Query::Moment {
                t,
                level: Level::S1,
            } => t - from,
            _ => panic!("{q:?}"),
        };
        for s in (500..1000).step_by(14) {
            assert!(go(&mut m, s));
        }
        let first = asked(&rx);
        assert_eq!(first.len(), 1, "one question at a time");
        let answer = |t: i64| Reply::Moment(Some((row(from + t, 5), Vec::new())));
        // Its answer is of no use any more, but the newest moment is asked for at once.
        assert!(!reply(&mut m, first[0].1, answer(time(&first[0]))));
        assert!(m.timebar.moment.is_none());
        let next = asked(&rx);
        assert_eq!((next.len(), time(&next[0])), (1, 980));
        assert!(reply(&mut m, next[0].1, answer(980)));
        assert_eq!(m.timebar.moment.as_ref().unwrap().t, from + 980);
        // The pointer rests.
        for t in T0 + 1..T0 + 20 {
            tick(&mut m, t);
        }
        assert_eq!(asked(&rx).len(), 0);
        // In a gap there is nothing to ask for.
        assert!(go(&mut m, 3000));
        assert_eq!(asked(&rx).len(), 0);
        assert!(m.timebar.hover.as_ref().unwrap().gap);
        // An answer that is none.
        go(&mut m, 5000);
        let id = asked(&rx)[0].1;
        assert!(reply(&mut m, id, Reply::Failed));
        assert!(m.timebar.moment.as_ref().unwrap().row.is_none());
        tick(&mut m, T0 + 20);
        assert_eq!(asked(&rx).len(), 0, "not again and again");
    }

    #[test]
    fn points_and_gaps() {
        let mark = |t| Pt { t, ..Pt::default() };
        let pts = [
            mark(0),
            pt(10, 1.0, 5),
            pt(16, 2.0, 5),
            pt(40, 3.0, 1),
            mark(100),
        ];
        let at = |t| point_at(&pts, 1, t).map(|p| p.t);
        let expect = [
            (0, None),
            (9, None),
            (10, Some(10)),
            (15, Some(10)), // one second missing is no gap
            (20, Some(16)),
            (21, None),
            (40, Some(40)),
            (41, None),
            (100, None),
        ];
        for (t, p) in expect {
            assert_eq!(at(t), p, "{t}");
        }
        assert_eq!(point_at(&pts, 60, 90).map(|p| p.t), Some(40));
        assert!(point_at(&[], 1, 5).is_none());
    }

    #[test]
    fn unknown_is_not_zero_in_the_tooltip() {
        let (mut m, _rx) = screen();
        let apps: Vec<Entry> = (1..9)
            .map(|id| entry(id, &[(A_CPU, id.into()), (A_DISK_R, 6000 * u64::from(id))]))
            .collect();
        let row = Row {
            sys: sys(60, 1234),
            ..row(T0, 0)
        };
        let of = |m: &Monitor| tip(m, &row, &apps);
        let cpu = of(&m);
        assert_eq!(cpu.total.as_deref(), Some("12.3%"));
        assert_eq!(cpu.top.len(), 5);
        assert_eq!(cpu.top[0].1, "0.1%");
        assert_eq!(cpu.others, Some((3, "0.1%".into())));
        // Bytes of a minute are shown per second.
        m.view.measure = Measure::Disk;
        assert_eq!(of(&m).total.as_deref(), Some("3.9 KB/s"));
        assert_eq!(of(&m).top[0].1, "800 B/s");
        // No app has a value although there was traffic.
        m.view.measure = Measure::Net;
        let net = of(&m);
        assert_eq!((net.top.len(), net.none), (0, Some("Not known per app")));
        assert_eq!(net.others, Some((8, String::new())));
        // No GPU was read at all.
        m.view.measure = Measure::Gpu;
        assert_eq!(of(&m).total, None);
        assert_eq!(of(&m).none, Some("Not known per app"));
    }

    #[test]
    fn the_tooltip_is_about_the_chosen_disk() {
        let (mut m, _rx) = screen();
        (m.view.measure, m.view.device) = (Measure::Disk, Some(3));
        let mut row = row(T0, 0);
        let apps = [entry(1, &[(A_DISK_R, 9999)])];
        assert_eq!(tip(&m, &row, &apps).none, Some("Not known per app"));
        let of = |apps: Vec<_>| DevUse {
            dev: 3,
            secs: 60,
            apps,
        };
        row.by_dev = pack::encode_use(&[of(vec![(0, 60, 0), (1, 600, 60)])]);
        let top = tip(&m, &row, &apps).top;
        assert_eq!(top[0].1, "11 B/s");
        assert_eq!(top[1], ("Not assigned".into(), "1 B/s".into()));
    }

    #[test]
    fn tooltip_stays_inside_and_beside_the_line() {
        for (w, h) in [(640.0, 484.0), (853.0, 843.0), (1920.0, 924.0)] {
            let r = rect(0.0, 44.0, w, h);
            for x in 16..(w as i32 - 84) {
                let x = x as f32;
                for (high, top) in [(48.0, 200.0), (230.0, 500.0), (230.0, 0.0)] {
                    let at = tooltip_rect(x, 320.0, high, top, r);
                    assert!(at.x >= 8.0 && at.x + at.w <= w - 8.0, "{x} {at:?}");
                    assert!(at.y >= r.y && at.y + at.h <= r.y + r.h, "{x} {at:?}");
                    assert!(at.x > x || at.x + at.w < x, "{x} {at:?}");
                    assert!(at.w >= 290.0, "{x} {at:?}");
                }
            }
        }
    }

    // --- Tests with pictures or real windows. Run them by hand, in a release build. ---

    const APPS: [(&str, u64); 12] = [
        ("Video Editor", 5200),
        ("Web Browser", 900),
        ("Code Editor", 420),
        ("Music Player", 160),
        ("Desktop Window Manager", 130),
        ("Backup Service With A Rather Long Name For A Tooltip", 90),
        ("Mail", 40),
        ("Chat", 30),
        ("File Sync", 22),
        ("Printer Helper", 9),
        ("Clock", 4),
        ("System", 60),
    ];

    /// Made-up use at `t`: busy for some hours of each day, with waves and spikes.
    fn load_at(t: i64) -> f64 {
        let part = |secs: i64| (t.rem_euclid(secs)) as f64 / secs as f64;
        let wave = |secs: i64| 0.5 + 0.5 * (part(secs) * std::f64::consts::TAU).sin();
        let noise = (t as u64).wrapping_mul(6364136223846793005) >> 40;
        let noise = noise as f64 / (1u64 << 24) as f64;
        let busy = if part(DAY) > 0.3 && part(DAY) < 0.8 {
            1.0
        } else {
            0.12
        };
        let burst = if part(190) > 0.55 { 1.0 } else { 0.25 };
        (0.06 + busy * wave(7000) * wave(900) * burst * (0.7 + 0.3 * noise)).min(1.0)
    }

    /// 130 apps at `t`, for a row of `n` seconds.
    fn apps_at(t: i64, n: u64) -> Vec<Entry> {
        let load = load_at(t);
        (0..130u32)
            .map(|i| {
                let share = APPS.get(i as usize).map_or(u64::from(i % 5 == 0), |a| a.1);
                let used = (share as f64 * load) as u64;
                let mem = 20_000 + u64::from(i * 7919 % 300_000);
                let mut e = entry(i + 1, &[(A_MEM, mem), (A_PROCS, u64::from(1 + i % 4))]);
                for (k, v) in [
                    (A_CPU, used),
                    (A_DISK_R, used * 800 * n),
                    (A_GPU, used / 3),
                    (A_NET_RX, used * 90 * n),
                ] {
                    if v > 0 {
                        e.v[k] = v;
                        e.mask |= 1 << k;
                    }
                }
                e
            })
            .collect()
    }

    fn row_at(t: i64, n: u32, last: Option<&mut HashMap<u32, Entry>>) -> Row {
        let apps = apps_at(t, n.into());
        let sum = |k: usize| apps.iter().map(|e| e.v[k]).sum::<u64>();
        let mut sys = sys(n, sum(A_CPU).min(10_000));
        for (i, v) in [
            (S_CPU_PK, (sum(A_CPU) * 5 / 4).min(10_000)),
            (
                S_MEM,
                (12.0 * GB as f64 + load_at(t) * 14.0 * GB as f64) as u64,
            ),
            (S_DISK_R, sum(A_DISK_R)),
            (S_GPU, sum(A_GPU)),
            (S_VRAM, 6 * GB),
            (S_VRAM_TOTAL, 24 * GB),
            (S_NET_RX, sum(A_NET_RX)),
            (S_PROCS, 312),
        ] {
            sys.v[i] = Some(v);
        }
        let apps = match last {
            Some(last) => {
                let full = t % 60 == 0 || last.is_empty();
                pack::encode(&sparse(last, &apps, full), full)
            }
            None => pack::encode(&apps, true),
        };
        Row {
            t,
            sys,
            dev: pack::encode(&[entry(1, &[(D_DISK_R, 5000)])], true),
            apps,
            by_dev: Vec::new(),
        }
    }

    /// Seconds for 6 hours, minutes for 30 days and 5 minutes for 400 days, up to `now`, with a
    /// night and a holiday in which the PC was off.
    fn fill(dir: &std::path::Path, now: i64) -> Db {
        let mut db = crate::db::open(dir).unwrap().0.unwrap();
        let off = |t: i64| {
            let ago = (now - t) / 3600;
            (50..58).contains(&ago) || (24 * 11..24 * 14).contains(&ago) || ago == 1
        };
        for (level, secs) in [
            (Level::S1, 6 * 3600),
            (Level::M1, 30 * DAY),
            (Level::M5, 400 * DAY),
        ] {
            let step = level.secs();
            let mut last = HashMap::new();
            let first = (now - secs).div_euclid(step) * step;
            let times: Vec<i64> = (first..now - step).step_by(step as usize).collect();
            for part in times.chunks(5000) {
                let rows: Vec<Row> = part
                    .iter()
                    .filter(|t| !off(**t))
                    .map(|t| row_at(*t, step as u32, (step == 1).then_some(&mut last)))
                    .collect();
                db.write_rows(level, &rows).unwrap();
            }
        }
        for (i, (name, _)) in APPS.iter().enumerate() {
            let path = format!(r"C:\Apps\{name}.exe");
            db.insert_app(i as u32 + 1, &path, now).unwrap();
        }
        db
    }

    fn names(shared: &Shared) {
        let app = |i: usize, name: &str| {
            let path = format!(r"C:\Apps\{name}.exe");
            (i as u32 + 1, path, Some(name.to_string()), None)
        };
        let known = APPS.iter().enumerate().map(|(i, a)| app(i, a.0));
        lock(&shared.apps).load(known.collect());
    }

    /// Windows' high contrast mode, as `window::contrast_theme` makes it from black, white and
    /// cyan.
    fn contrast() -> Theme {
        let mut t = resolve(Mode::Dark, Accent::Teal);
        for c in [
            &mut t.bg_top,
            &mut t.bg_bottom,
            &mut t.nav,
            &mut t.nav_pill,
            &mut t.tab_idle,
            &mut t.period_button,
            &mut t.search,
            &mut t.panel,
            &mut t.card,
            &mut t.tile,
            &mut t.tooltip,
            &mut t.on_accent,
            &mut t.on_return_live,
        ] {
            *c = Color(0xFF00_0000);
        }
        for c in [
            &mut t.text,
            &mut t.text_secondary,
            &mut t.on_tooltip,
            &mut t.focus,
        ] {
            *c = Color(0xFFFF_FFFF);
        }
        for c in [&mut t.accent, &mut t.return_live] {
            *c = Color(0xFF1A_EBFF);
        }
        t
    }

    const DEFAULT: (f32, f32) = (853.0, 959.0);
    const SMALLEST: (f32, f32) = (640.0, 600.0);

    /// Draws the screen as the window does, without the bars above and below it. `act` gets it
    /// between two frames, when the places of everything are known.
    fn picture(
        name: &str,
        m: &mut Monitor,
        size: (f32, f32),
        zoom: u32,
        t: &Theme,
        mut act: impl FnMut(&mut Monitor),
    ) {
        let s = zoom as f32 / 100.0;
        let px = |v: f32| (v * s) as u32;
        let mut g = Gfx::offscreen(px(size.0), px(size.1), 96.0 * s).expect("gfx");
        let mut ui = Ui::default();
        let r = rect(0.0, 44.0, size.0, size.1 - 116.0);
        for frame in 0..3 {
            if frame == 1 {
                act(m);
            }
            g.begin(t.bg_bottom);
            let (w, h) = size;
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
        for (i, a) in ui.widgets.iter().enumerate() {
            let ar = a.rect;
            assert!(!a.name.is_empty(), "{name}: {a:?}");
            assert!(ar.x >= 0.0 && ar.x + ar.w <= size.0, "{name}: {a:?}");
            for b in ui.widgets[i + 1..].iter().filter(|_| ui.menu.is_none()) {
                assert_ne!(a.id, b.id, "{name}");
                let apart = ar.x + ar.w <= b.rect.x + 0.01
                    || b.rect.x + b.rect.w <= ar.x + 0.01
                    || ar.y + ar.h <= b.rect.y + 0.01
                    || b.rect.y + b.rect.h <= ar.y + 0.01;
                // The mark of the pinned moment lies on the graph.
                assert!(apart || a.id == GRAPH, "{name}: {a:?} over {b:?}");
            }
        }
        let path = out_dir().join(format!("time-{name}.bmp"));
        g.save_bmp(&path);
        println!("{}", path.display());
    }

    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn timebar_visual() {
        let dir = test_dir("timebar-visual");
        let db = fill(&dir, T0);
        // Answers what is asked, as the writer does.
        let answer = |m: &mut Monitor, rx: &Receiver<WriterMsg>| {
            for _ in 0..6 {
                for (q, id) in asked(rx) {
                    let out = match q {
                        Query::Bounds => Reply::Bounds(db.bounds().unwrap()),
                        Query::BoundsOf { measure, device } => {
                            Reply::Bounds(db.bounds_of(measure, device).unwrap())
                        }
                        Query::Graph {
                            level,
                            from,
                            to,
                            buckets,
                            measure,
                            device,
                        } => {
                            let pts = db.graph(level, from, to, buckets, measure, device);
                            Reply::Graph(pts.unwrap())
                        }
                        Query::Moment { level, t } => Reply::Moment(db.moment(level, t).unwrap()),
                        _ => Reply::Failed,
                    };
                    reply(m, id, out);
                }
            }
        };
        let open = || {
            let (m, rx) = screen();
            names(&m.shared);
            let mut last = HashMap::new();
            let rows = (T0 - 360..T0).map(|t| row_at(t, 1, Some(&mut last)));
            let rows: Vec<Row> = rows.collect();
            lock(&m.shared.live).ring = rows[30..].iter().cloned().collect();
            (Monitor::new(m.shared.clone()), rx)
        };
        let over = |m: &mut Monitor, part: f32| {
            let p = plot(m);
            m.on_event(&Event::MouseMove {
                x: p.x + p.w * part,
                y: p.y + p.h * 0.5,
            });
        };
        let light = resolve(Mode::Light, Accent::Teal);
        let dark = resolve(Mode::Dark, Accent::Teal);
        for (look, t) in [("light", light), ("dark", dark), ("contrast", contrast())] {
            for (size, zoom) in [
                (DEFAULT, 100),
                (DEFAULT, 150),
                (SMALLEST, 100),
                (SMALLEST, 150),
            ] {
                let tag = |what: &str| format!("{look}-{}-{zoom}-{what}", size.0);
                let (mut m, rx) = open();
                picture(&tag("live"), &mut m, size, zoom, &t, |_| {});
                picture(&tag("menu"), &mut m, size, zoom, &t, |m| {
                    m.on_event(&Event::Action(PERIOD));
                });
                for (what, part) in [
                    ("hover", 0.72),
                    ("hover-left", 0.004),
                    ("hover-right", 0.999),
                ] {
                    picture(&tag(what), &mut m, size, zoom, &t, |m| over(m, part));
                }
                picture(&tag("pinned"), &mut m, size, zoom, &t, |m| {
                    set_pin(m, Some(T0 - 60));
                });
                picture(&tag("zoomed"), &mut m, size, zoom, &t, |m| {
                    show_part(m, (T0 - 250, T0 - 40));
                    over(m, 0.6);
                });
                for p in &PERIODS[1..7] {
                    choose(&mut m, p.0);
                    answer(&mut m, &rx);
                    let name = tag(&p.1.replace(' ', "-"));
                    picture(&name, &mut m, size, zoom, &t, |m| {
                        over(m, 0.5);
                        answer(m, &rx);
                    });
                }
                choose(&mut m, Period::Days3);
                answer(&mut m, &rx);
                picture(&tag("gap"), &mut m, size, zoom, &t, |m| over(m, 0.25));
                picture(&tag("select"), &mut m, size, zoom, &t, |m| {
                    let p = plot(m);
                    let y = p.y + 30.0;
                    m.on_event(&Event::MouseDown { x: p.x + 90.0, y });
                    m.on_event(&Event::MouseMove { x: p.x + 280.0, y });
                });
                m.on_event(&Event::MouseLeave);
                choose(&mut m, Period::Custom);
                picture(&tag("custom"), &mut m, size, zoom, &t, |_| {});
                picture(&tag("custom-error"), &mut m, size, zoom, &t, |m| {
                    let form = m.timebar.form.as_mut().unwrap();
                    form.to.text = "2020-01-01 10:00".into();
                    m.on_event(&Event::Action(SHOW));
                });
                let (mut m, _) = open();
                m.shared.recording.store(false, Relaxed);
                choose(&mut m, Period::Hours3);
                picture(&tag("history-off"), &mut m, size, zoom, &t, |_| {});
            }
        }
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Answers all that is asked, as the writer does. Returns the graph questions.
    fn work(m: &mut Monitor, rx: &Receiver<WriterMsg>, db: &mut Db) {
        for _ in 0..40 {
            for msg in rx.try_iter().collect::<Vec<_>>() {
                let (id, answer) = match msg {
                    WriterMsg::Query(q, id) => (id, recorder::answer(db, &q)),
                    WriterMsg::Db(job, id) => (id, job(db)),
                    _ => continue,
                };
                reply(m, id, answer.unwrap());
            }
        }
    }

    /// From and to in seconds before `T0`, and whether watts and temperatures were recorded.
    type Stretch = (i64, i64, bool);

    /// A PC whose history has only these stretches. Seconds of the last three days, and minutes.
    fn history(name: &str, parts: &[Stretch]) -> (std::path::PathBuf, Db, Vec<Row>) {
        let dir = test_dir(name);
        let mut db = crate::db::open(&dir).unwrap().0.unwrap();
        let one = |t: i64, n: u32, watts: bool| {
            let mut row = row_at(t, n, None);
            let load = load_at(t.div_euclid(20) * 20);
            let heat = |cold: f64| (cold + 400.0 * load) as u64;
            row.sys.v[S_NET_TX] = Some(900 * u64::from(n));
            if watts {
                for (i, w) in [
                    (S_E_CPU, 900.0),
                    (S_E_GPU, 1500.0),
                    (S_E_EST, 300.0),
                    (S_E_LOSS, 90.0),
                ] {
                    row.sys.v[i] = Some((w * (0.3 + load)) as u64 * u64::from(n));
                }
                row.sys.v[S_CPU_TEMP] = Some(heat(420.0));
                let n = u64::from(n);
                let devs = [
                    entry(1, &[(D_DISK_R, 90_000 * n), (D_TEMP, heat(350.0))]),
                    entry(3, &[(D_GPU, 2000), (D_TEMP, heat(400.0))]),
                ];
                row.dev = pack::encode(&devs, true);
            }
            row
        };
        let mut ring = Vec::new();
        for &(from, to, watts) in parts {
            let (a, b) = (T0 - from, T0 - to);
            let minutes = (a.div_euclid(60) * 60..b).step_by(60);
            let rows: Vec<Row> = minutes.map(|t| one(t, 60, watts)).collect();
            db.write_rows(Level::M1, &rows).unwrap();
            let fives = (a.div_euclid(300) * 300..b).step_by(300);
            let rows: Vec<Row> = fives.map(|t| one(t, 300, watts)).collect();
            db.write_rows(Level::M5, &rows).unwrap();
            if from <= 3 * DAY {
                let rows: Vec<Row> = (a..b).map(|t| one(t, 1, watts)).collect();
                db.write_rows(Level::S1, &rows).unwrap();
                ring.extend(rows.into_iter().filter(|r| r.t >= T0 - 330));
            }
        }
        (dir, db, ring)
    }

    /// The window on that PC.
    fn open_on(ring: Vec<Row>) -> (Monitor, Receiver<WriterMsg>) {
        let shared = crate::ui::monitor::tests::shared([]);
        shared.recording.store(true, Relaxed);
        let (tx, rx) = channel();
        shared.writer.set(tx).ok().unwrap();
        names(&shared);
        lock(&shared.live).ring = ring.into();
        (Monitor::new(shared), rx)
    }

    /// Some minutes of a first try, 34 hours of nothing, and 20 minutes with watts.
    const TRIED: [Stretch; 2] = [(125_600, 125_300, false), (1200, 0, true)];

    fn look_at(m: &mut Monitor, rx: &Receiver<WriterMsg>, db: &mut Db, what: (Measure, Period)) {
        m.set_view(View {
            measure: what.0,
            ..m.view
        });
        choose(m, what.1);
        work(m, rx, db);
        assert!(!m.timebar.waiting() && m.view.measure == what.0);
    }

    /// Width of all that is not a break, as a part of the graph.
    fn used(m: &Monitor) -> f64 {
        let axis = m.axis();
        let parts = axis.parts().iter().filter(|p| !p.empty);
        parts.map(|p| p.right - p.left).sum::<f64>() / axis.width()
    }

    #[test]
    fn no_graph_spends_its_width_on_time_without_data() {
        let (dir, mut db, ring) = history("breaks", &TRIED);
        let (mut m, rx) = open_on(ring);
        // It begins with the first value of what is shown.
        look_at(&mut m, &rx, &mut db, (Measure::Power, Period::AllTime));
        assert_eq!(m.visible(), (T0 - 1200, T0));
        assert_eq!((m.axis().breaks().count(), m.timebar.level), (0, Level::S1));
        look_at(&mut m, &rx, &mut db, (Measure::Cpu, Period::AllTime));
        assert_eq!(m.visible(), (T0 - 125_600, T0));
        assert_eq!(
            m.axis().breaks().collect::<Vec<_>>(),
            [(T0 - 125_300, T0 - 1200)]
        );
        for period in [Period::AllTime, Period::Day1, Period::Days30] {
            for measure in [
                Measure::Cpu,
                Measure::Mem,
                Measure::Disk,
                Measure::Gpu,
                Measure::Net,
                Measure::Procs,
                Measure::Temp,
                Measure::Power,
            ] {
                look_at(&mut m, &rx, &mut db, (measure, period));
                let what = format!("{measure:?} {period:?}: {:?}", m.axis());
                assert!(used(&m) > 0.9, "{what}");
                // And has the points for that width: at most 3 DIPs from one to the next.
                let points = m.points().iter().filter(|p| p.n > 0).count();
                assert!(points as f32 > plot(&m).w / 3.0, "{points} points, {what}");
                assert_eq!(m.timebar.level, Level::S1, "{what}");
            }
        }
        // The temperature and the watts come for the same stretches.
        let t = m.points()[300].t;
        assert_eq!((strip::shown(&m), lines(&m, t).len()), (false, 4));
        look_at(&mut m, &rx, &mut db, (Measure::Cpu, Period::Days30));
        let t = m.points()[m.points().len() - 100].t;
        assert_eq!((strip::shown(&m), lines(&m, t).len()), (true, 1));
        look_at(&mut m, &rx, &mut db, (Measure::Power, Period::Days30));
        // The slider has the same axis, there and back.
        lay_slider(&mut m);
        let axis = slider_axis(&m);
        assert_eq!(axis.breaks().count(), 1);
        let track = m.timebar.track;
        let y = track.y + 9.0;
        let at = |part: f64| (track.x + (axis.width() * part) as f32, y);
        drag(&mut m, at(0.0), at(0.5));
        work(&mut m, &rx, &mut db);
        let (from, to) = m.visible();
        assert!((axis.x(from) - axis.width() / 2.0).abs() < 1.0, "{from}");
        assert_eq!(to, T0);
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn dragging_over_a_closed_time_keeps_the_frame_and_a_full_graph() {
        let closed = [
            (40_000, 30_000, true),
            (20_000, 12_000, true),
            (9000, 0, true),
        ];
        let (dir, mut db, ring) = history("break-drag", &closed);
        // A narrow frame, as wide as a finger, and one over a fifth of the slider.
        for secs in [900, 5400] {
            let (mut m, rx) = open_on(ring.clone());
            look_at(&mut m, &rx, &mut db, (Measure::Cpu, Period::AllTime));
            show_part(&mut m, (T0 - 39_000, T0 - 39_000 + secs));
            work(&mut m, &rx, &mut db);
            lay_slider(&mut m);
            assert_eq!(slider_axis(&m).breaks().count(), 2);
            let px = |m: &Monitor| {
                let (a, b) = frame_px(m, m.visible());
                (a, b - a)
            };
            let (left, wide) = px(&m);
            let (x, y) = (left + wide / 2.0, m.timebar.track.y + 9.0);
            m.on_event(&Event::MouseDown { x, y });
            let (mut last, mut places) = (left, 0);
            for dx in (0..500).step_by(5) {
                let x = x + dx as f32;
                m.on_event(&Event::MouseMove { x, y });
                work(&mut m, &rx, &mut db);
                let (left, now) = px(&m);
                assert!((now - wide).abs() < 0.2, "{secs} {dx}: {now}, not {wide}");
                assert!(left >= last - 0.1, "{secs} {dx}: it goes back");
                places += u32::from(left > last);
                last = left;
                let shown: i64 = m.points().iter().map(|p| i64::from(p.n)).sum();
                assert!(
                    shown > secs / 2,
                    "{secs} {dx}: {shown} seconds on the graph"
                );
                assert!(m.headline().0 != "Not known", "{secs} {dx}");
            }
            m.on_event(&Event::MouseUp { x: x + 495.0, y });
            assert!(places > 40, "it follows the mouse");
            assert_eq!(m.visible().1, T0, "at the end");
        }
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn events_in_a_break_share_one_mark() {
        let (dir, mut db, ring) = history("break-more", &TRIED);
        // One event in each stretch, and three while nothing was recorded.
        for t in [T0 - 125_500, T0 - 90_000, T0 - 50_000, T0 - 9000, T0 - 600] {
            let sql = "INSERT INTO event(t,until,kind,key,subject,detail,n,read)
                       VALUES(?1,?1,1,'k','x','',1,0)";
            db.conn().execute(sql, [t]).unwrap();
        }
        let (mut m, rx) = open_on(ring);
        look_at(&mut m, &rx, &mut db, (Measure::Cpu, Period::AllTime));
        let axis = m.axis();
        badges::load(&mut m, axis.width() as f32);
        work(&mut m, &rx, &mut db);
        let marks = badges::known(&m);
        assert_eq!(marks, [(T0 - 125_500, 1), (T0 - 9000, 3), (T0 - 600, 1)]);
        let hole = *axis.parts().iter().find(|p| p.empty).unwrap();
        assert_eq!(axis.mark(marks[1].0), (hole.left + hole.right) / 2.0);
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_break_can_be_pointed_at() {
        let (dir, mut db, ring) = history("break-mouse", &TRIED);
        let (mut m, rx) = open_on(ring);
        look_at(&mut m, &rx, &mut db, (Measure::Cpu, Period::AllTime));
        let p = plot(&m);
        let hole = *m.axis().parts().iter().find(|p| p.empty).unwrap();
        let mid = p.x + ((hole.left + hole.right) / 2.0) as f32;
        m.on_event(&Event::MouseMove {
            x: mid,
            y: p.y + 9.0,
        });
        let h = m.timebar.hover.as_ref().unwrap();
        assert!(h.gap);
        assert_eq!(hole_at(&m, h.t), (T0 - 125_300, T0 - 1200));
        let text = from_to(&m, hole_at(&m, h.t));
        assert!(spoken(&m).ends_with(&format!(". Nothing recorded, {text}")));
        // Nothing to pin there; the keys go over it.
        drag(&mut m, (mid, p.y + 9.0), (mid, p.y + 9.0));
        assert_eq!(m.view.pinned, None);
        set_pin(&mut m, Some(T0 - 1200));
        assert!(press(&mut m, GRAPH, VK_LEFT, false, false));
        assert!((T0 - 125_310..T0 - 125_290).contains(&m.view.pinned.unwrap()));
        set_pin(&mut m, None);
        // Selecting from before it to behind it.
        let left = p.x + hole.left as f32 - 9.0;
        drag(&mut m, (left, p.y + 9.0), (p.x + p.w / 2.0, p.y + 9.0));
        let (from, to) = m.visible();
        assert!(
            (T0 - 125_330..T0 - 125_300).contains(&from),
            "{}",
            from - T0
        );
        assert!((T0 - 850..T0 - 700).contains(&to), "{}", to - T0);
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn odd_histories() {
        let hour = 3600;
        // Recording paused two hours ago; two nights; one row; the ring empty in all of them.
        let cases: [(&str, &[Stretch], Period, usize); 4] = [
            ("paused", &[(20 * hour, 2 * hour, true)], Period::Day1, 2),
            (
                "nights",
                &[
                    (60 * hour, 48 * hour, true),
                    (36 * hour, 24 * hour, true),
                    (12 * hour, 0, true),
                ],
                Period::Days3,
                3,
            ),
            ("single", &[(9 * hour, 9 * hour - 1, true)], Period::Day1, 2),
            ("other", &[(9 * hour, 8 * hour, false)], Period::Day1, 2),
        ];
        for (name, parts, period, breaks) in cases {
            let (dir, mut db, ring) = history(name, parts);
            let (mut m, rx) = open_on(ring);
            push(&m, unknown_row(T0 - 1));
            m.on_event(&Event::Tick);
            look_at(&mut m, &rx, &mut db, (Measure::Cpu, period));
            assert_eq!(m.axis().breaks().count(), breaks, "{name}");
            assert!(name == "single" || used(&m) > 0.85, "{name}");
            let points = m.points().iter().filter(|p| p.n > 0).count();
            assert!(
                points > 200 || name == "single" && points == 1,
                "{name}: {points}"
            );
            drop(db);
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// A second in which nothing is known.
    fn unknown_row(t: i64) -> Row {
        Row {
            t,
            sys: SysVals {
                n: 1,
                ..SysVals::default()
            },
            dev: pack::encode(&[], true),
            apps: pack::encode(&[], true),
            by_dev: Vec::new(),
        }
    }

    /// Every tab with "All", "1 day" and "1 month", on a PC that was tried two days ago, and on one
    /// that is off at night and was off for a long weekend.
    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn breaks_visual() {
        let tag = std::env::var("BREAKS_TAG").unwrap_or("after".into());
        let dark = resolve(Mode::Dark, Accent::Teal);
        let hour = 3600;
        let days = (0..9i64).rev().filter(|d| !(3..6).contains(d));
        let used: Vec<_> = days
            .map(|d| (d * DAY + 10 * hour, (d * DAY - 2 * hour).max(0), true))
            .collect();
        for (pc, parts) in [("tried", &TRIED[..]), ("used", &used[..])] {
            let (dir, mut db, ring) = history(&format!("breaks-{pc}"), parts);
            let (mut m, rx) = open_on(ring);
            for (measure, tab) in [
                (Measure::Cpu, "cpu"),
                (Measure::Mem, "mem"),
                (Measure::Disk, "disk"),
                (Measure::Gpu, "gpu"),
                (Measure::Net, "net"),
                (Measure::Procs, "procs"),
                (Measure::Temp, "temp"),
                (Measure::Power, "power"),
            ] {
                for (period, range) in [
                    (Period::AllTime, "all"),
                    (Period::Day1, "day"),
                    (Period::Days30, "month"),
                ] {
                    look_at(&mut m, &rx, &mut db, (measure, period));
                    let name = format!("breaks-{tag}-{pc}-{tab}-{range}");
                    picture(&name, &mut m, DEFAULT, 100, &dark, |m| {
                        work(m, &rx, &mut db)
                    });
                }
            }
            // The pointer on a break, and a time without a value.
            look_at(&mut m, &rx, &mut db, (Measure::Cpu, Period::AllTime));
            let mid = |m: &Monitor| {
                let part = *m.axis().parts().iter().find(|p| p.empty).unwrap();
                plot(m).x + ((part.left + part.right) / 2.0) as f32
            };
            picture(
                &format!("breaks-{tag}-{pc}-hover"),
                &mut m,
                DEFAULT,
                100,
                &dark,
                |m| {
                    work(m, &rx, &mut db);
                    let (x, y) = (mid(m), plot(m).y + 60.0);
                    m.on_event(&Event::MouseMove { x, y });
                },
            );
            m.set_view(View {
                measure: Measure::Power,
                range: Range::Fixed(T0 - 125_600, T0 - 125_300),
                ..m.view
            });
            work(&mut m, &rx, &mut db);
            picture(
                &format!("breaks-{tag}-{pc}-empty"),
                &mut m,
                DEFAULT,
                100,
                &dark,
                |m| work(m, &rx, &mut db),
            );
            drop(db);
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// CPU time of this thread so far, from its cycles: `GetThreadTimes` counts whole clock ticks,
    /// which work that takes less than one hits or misses by chance.
    fn cpu() -> Duration {
        static PER_SEC: OnceLock<f64> = OnceLock::new();
        let cycles = || {
            let mut n = 0;
            // SAFETY: the pointer is to a local.
            unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut n) }.unwrap();
            n
        };
        let per_sec = PER_SEC.get_or_init(|| {
            // The fastest of some short runs is one that nothing interrupted.
            let run = |_| {
                let (from, start) = (cycles(), Instant::now());
                while start.elapsed() < Duration::from_millis(5) {}
                (cycles() - from) as f64 / start.elapsed().as_secs_f64()
            };
            (0..20).map(run).fold(0.0, f64::max)
        });
        Duration::from_secs_f64(cycles() as f64 / per_sec)
    }

    /// Handles messages for `ms` milliseconds, waiting in between.
    fn live_for(ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        loop {
            pump();
            let left = end.saturating_duration_since(Instant::now()).as_millis() as u32;
            if left == 0 {
                return;
            }
            // SAFETY: plain call.
            unsafe { MsgWaitForMultipleObjectsEx(None, left, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
        }
    }

    /// The screen in the window, which the test can look into.
    #[derive(Clone)]
    struct Seen(Rc<RefCell<Monitor>>, Rc<Cell<(u32, Option<i64>)>>);

    impl Seen {
        fn new(shared: &Arc<Shared>) -> Seen {
            let m = Monitor::new(shared.clone());
            Seen(Rc::new(RefCell::new(m)), Rc::default())
        }

        /// Frames so far, and the time under the mouse in the last one.
        fn frames(&self) -> (u32, Option<i64>) {
            self.1.get()
        }
    }

    impl crate::ui::screens::Screen for Seen {
        fn draw(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
            self.0.borrow_mut().draw(g, ui, r, t);
        }
        fn draw_over(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
            let mut m = self.0.borrow_mut();
            m.draw_over(g, ui, r, t);
            let hover = m.timebar.hover.as_ref().map(|h| h.t);
            self.1.set((self.1.get().0 + 1, hover));
        }
        fn over(&self, r: Rect) -> Option<Rect> {
            self.0.borrow().over(r)
        }
        fn on_event(&mut self, ev: &Event) -> bool {
            self.0.borrow_mut().on_event(ev)
        }
        fn on_reply(&mut self, id: u64, reply: Reply) -> bool {
            self.0.borrow_mut().on_reply(id, reply)
        }
        fn commands(&mut self) -> Vec<Cmd> {
            take(&mut self.0.borrow_mut().commands)
        }
    }

    /// Refuses to let a window of this thread become the active one.
    unsafe extern "system" fn stay_behind(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
        if code == HCBT_ACTIVATE as i32 {
            return LRESULT(1);
        }
        // SAFETY: passes on what the system gave.
        unsafe { CallNextHookEx(None, code, w, l) }
    }

    /// Real messages of a mouse that sends 1000 moves a second.
    #[test]
    #[ignore = "opens a window, and measures"]
    fn mouse_moves_draw_120_frames_a_second() {
        // SAFETY: a plain call for this thread; the hook ends with it.
        unsafe { SetWindowsHookExW(WH_CBT, Some(stay_behind), None, GetCurrentThreadId()) }
            .unwrap();
        let shared: Arc<Shared> = Shared::new(None);
        let mut last = HashMap::new();
        let rows = (T0 - 330..T0).map(|t| row_at(t, 1, Some(&mut last)));
        lock(&shared.live).ring.extend(rows);
        let seen = Seen::new(&shared);
        let make = window::Make {
            panel: Box::new(window::layers::panel),
            ..window::Make::only(Box::new(seen.clone()))
        };
        let hwnd = window::open_with(shared.clone(), make, None, false).unwrap();
        let scale = window::scale_of(hwnd).unwrap();
        // The pointer of the desktop is elsewhere, so Windows says at once that it has left.
        // Counts the timer messages.
        let run = |ms: u64| {
            let (end, mut timers) = (Instant::now() + Duration::from_millis(ms), 0);
            while Instant::now() < end {
                let mut msg = MSG::default();
                // SAFETY: `msg` outlives the calls.
                unsafe {
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        timers += u32::from(msg.message == WM_TIMER);
                        if msg.message != WM_MOUSELEAVE {
                            DispatchMessageW(&msg);
                        }
                    }
                    MsgWaitForMultipleObjectsEx(None, 2, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                }
            }
            timers
        };
        run(500);
        const SECS: u64 = 4;
        for panel in [false, true] {
            if panel {
                let open = Cmd::Open(Panel::Cost);
                seen.0.borrow_mut().commands.push(open);
                // SAFETY: plain call to a window of this thread.
                unsafe { SendMessageW(hwnd, crate::ui::WM_TICK, None, None) };
                run(300);
            }
            let p = plot(&seen.0.borrow());
            let wide = if panel { 300.0 } else { p.w };
            let place = move |i: u64| {
                let part = (i as f32 / 900.0 * std::f32::consts::TAU).sin() * 0.45 + 0.5;
                let (x, y) = (p.x + wide * part, p.y + 40.0);
                ((x * scale) as i32, (y * scale) as i32)
            };
            let (window, moves) = (hwnd.0 as isize, SECS * 1000);
            let (before, used) = (seen.frames().0, cpu());
            let mouse = std::thread::spawn(move || {
                let start = Instant::now();
                for i in 0..moves {
                    while start.elapsed() < Duration::from_millis(i) {
                        std::hint::spin_loop();
                    }
                    let (x, y) = place(i);
                    let at = LPARAM((y as isize) << 16 | x as isize);
                    let hwnd = HWND(window as _);
                    // SAFETY: plain call.
                    unsafe { PostMessageW(Some(hwnd), WM_MOUSEMOVE, WPARAM(0), at) }.unwrap();
                }
            });
            run(SECS * 1000);
            let used = (cpu() - used).as_secs_f64() * 1000.0 / SECS as f64;
            mouse.join().unwrap();
            // The last one is on the screen soon after, and then it is quiet.
            run(60);
            let (frames, drawn) = seen.frames();
            let per_sec = (frames - before) as f64 / SECS as f64;
            println!(
                "panel {panel}: 1000 moves, {per_sec:.0} frames and {used:.0} ms of CPU a second"
            );
            let x = place(moves - 1).0 as f32 / scale;
            let m = seen.0.borrow();
            let there = hover_at(&m, x).expect("over the graph").t;
            assert_eq!(drawn, Some(there), "not the last place");
            drop(m);
            assert!((60.0..126.0).contains(&per_sec));
            assert_eq!(run(500), 0, "a timer goes on");
            assert_eq!(seen.frames().0, frames);
        }
        // A press does not wait for the next frame.
        let before = seen.frames().0;
        for (msg, x) in [
            (WM_MOUSEMOVE, 160),
            (WM_LBUTTONDOWN, 160),
            (WM_LBUTTONUP, 160),
        ] {
            // SAFETY: plain calls to a window of this thread.
            unsafe {
                SendMessageW(hwnd, msg, None, Some(LPARAM(200 << 16 | x)));
                let _ = UpdateWindow(hwnd);
            }
        }
        assert!(seen.frames().0 >= before + 2);
        window::Window::close(hwnd);
    }

    #[test]
    #[ignore = "records for a minute with a window, and measures"]
    fn timebar_live() {
        let dir = test_dir("timebar-live");
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let made = Instant::now();
        let now = now.unwrap().as_secs() as i64;
        let db = fill(&dir, now);
        println!("made {} MB in {:?}", db.size_bytes() >> 20, made.elapsed());
        db.close_clean();
        // SAFETY: a plain call for this thread; the hook ends with it.
        unsafe { SetWindowsHookExW(WH_CBT, Some(stay_behind), None, GetCurrentThreadId()) }
            .unwrap();
        let shared: Arc<Shared> = Shared::new(Some(dir.clone()));
        let mut last = HashMap::new();
        let rows = (now - 330..now).map(|t| row_at(t, 1, Some(&mut last)));
        lock(&shared.live).ring.extend(rows);
        let threads = recorder::start(shared.clone());
        let screen = Box::new(Seen::new(&shared));
        let m = screen.0.clone();
        let hwnd =
            window::open_with(shared.clone(), window::Make::only(screen), None, false).unwrap();
        shared.ui_hwnd.store(hwnd.0 as isize, Relaxed);
        live_for(4000);
        // As a screen reader does it.
        let press = |name: &str| {
            let find = |ui: &Ui| ui.active().iter().find(|w| w.name == name).map(|w| w.id);
            let id = window::with_ui(hwnd, find).flatten();
            let id = id.unwrap_or_else(|| panic!("no {name}"));
            // SAFETY: plain call to a window of this thread.
            unsafe { SendMessageW(hwnd, window::WM_WIDGET, Some(WPARAM(id as usize)), None) };
        };
        let send = |ev: Event| {
            if m.borrow_mut().on_event(&ev) {
                // SAFETY: plain call.
                let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            }
        };
        // Until the answer is there and drawn.
        let arrive = |hwnd: HWND| {
            let start = Instant::now();
            while m.borrow().timebar.waiting() {
                assert!(start.elapsed() < Duration::from_secs(20));
                // SAFETY: plain call.
                unsafe { MsgWaitForMultipleObjectsEx(None, 50, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
                pump();
            }
            // SAFETY: plain call.
            let _ = unsafe { UpdateWindow(hwnd) };
            start.elapsed()
        };
        let hover = |what: &str| {
            let p = plot(&m.borrow());
            let (start, before, mut moves) = (Instant::now(), cpu(), 0);
            while start.elapsed() < Duration::from_secs(5) {
                // 125 moves a second, there and back.
                let at = (moves as f32 / 700.0 * std::f32::consts::TAU).sin() * 0.45 + 0.5;
                let x = p.x + p.w * at;
                send(Event::MouseMove { x, y: p.y + 40.0 });
                live_for(8);
                moves += 1;
            }
            let used = (cpu() - before).as_secs_f64() / start.elapsed().as_secs_f64();
            println!(
                "hover, {what}: {moves} moves, {:.0} ms of CPU per second",
                used * 1000.0
            );
            let now = memory();
            println!(
                "  {:.1} MB private bytes, {:.1} MB private working set",
                mb(now.private),
                mb(now.private_ws)
            );
            // How long until the apps are there once the pointer rests.
            let start = Instant::now();
            let known = || {
                let m = m.borrow();
                let moment = m.timebar.moment.as_ref().map(|k| k.t);
                let hover = m.timebar.hover.as_ref();
                hover.is_none_or(|h| h.gap || Some(h.t) == moment)
            };
            while !known() && start.elapsed() < Duration::from_secs(3) {
                live_for(5);
            }
            println!("  apps known {:?} after the last move", start.elapsed());
            send(Event::MouseLeave);
        };
        let idle = |secs: u64| {
            let before = cpu();
            live_for(secs * 1000);
            (cpu() - before).as_secs_f64() / secs as f64 * 1000.0
        };
        println!("at rest: {:.1} ms of CPU per second", idle(5));
        hover("5 minutes");
        for (period, name) in &PERIODS[2..8] {
            let mut took = Vec::new();
            for _ in 0..3 {
                press("5 minutes");
                pump();
                if ["3 hours", "3 days", "1 year"].contains(name) {
                    press("Time period");
                    pump();
                }
                let start = Instant::now();
                press(name);
                arrive(hwnd);
                took.push(start.elapsed().as_secs_f64() * 1000.0);
            }
            let m = m.borrow();
            assert_eq!(m.timebar.period, *period);
            assert_eq!(m.timebar.note, None);
            let data = m.points().iter().filter(|p| p.n > 0).count();
            println!("{name}: {took:.1?} ms to the picture, {data} points");
            assert!(data > 100);
        }
        for name in ["3 hours", "30 days"] {
            if name == "3 hours" {
                press("Time period");
                pump();
            }
            press(name);
            arrive(hwnd);
            hover(name);
            // The app list follows a pinned moment.
            let p = plot(&m.borrow());
            let (x, y) = (p.x + p.w * 0.3, p.y + 40.0);
            send(Event::MouseDown { x, y });
            send(Event::MouseUp { x, y });
            live_for(500);
            assert!(m.borrow().view.pinned.is_some());
            window::with_ui(hwnd, |ui| {
                let rows = ui.widgets.iter().filter(|w| w.role == Role::ListItem);
                let rows: Vec<_> = rows.map(|w| (&w.name, &w.value)).collect();
                assert!(!rows.is_empty());
                println!("  {rows:?}");
            });
            hover(&format!("{name}, pinned"));
            set_pin(&mut m.borrow_mut(), None);
        }
        println!("30 days at rest: {:.1} ms of CPU per second", idle(5));
        // Zoom in by mouse, pin, move the pin, and back to live.
        let p = plot(&m.borrow());
        let y = p.y + 30.0;
        send(Event::MouseDown { x: p.x + 500.0, y });
        send(Event::MouseMove { x: p.x + 560.0, y });
        send(Event::MouseUp { x: p.x + 560.0, y });
        println!("zoom: {:?} to the picture", arrive(hwnd));
        let (from, to) = m.borrow().visible();
        println!("  {}", range_text(&m.borrow()));
        assert!(to - from < 3 * DAY);
        send(Event::MouseDown { x: p.x + 300.0, y });
        send(Event::MouseUp { x: p.x + 300.0, y });
        live_for(300);
        let pinned = m.borrow().view.pinned.expect("pinned");
        assert!((from..to).contains(&pinned));
        window::with_ui(hwnd, |ui| {
            for w in ui
                .widgets
                .iter()
                .filter(|w| TIMEBAR_IDS.contains(&w.action))
            {
                println!("  {:?} {:?} {:?}", w.role, w.name, w.value);
            }
        });
        // Through the window: a click pins, and the action that follows it does not unpin.
        let message = |msg: u32, w: usize, l: isize| {
            // SAFETY: plain call to a window of this thread.
            unsafe { SendMessageW(hwnd, msg, Some(WPARAM(w)), Some(LPARAM(l))) };
            live_for(50);
        };
        let scale = window::scale_of(hwnd).unwrap();
        let at = |x: f32, y: f32| ((y * scale) as isize) << 16 | (x * scale) as isize;
        let pinned = || m.borrow().view.pinned;
        let before = pinned();
        message(WM_LBUTTONDOWN, 0, at(p.x + 200.0, y));
        message(WM_LBUTTONUP, 0, at(p.x + 200.0, y));
        assert!(pinned().is_some() && pinned() < before);
        let clicked = pinned();
        for _ in 0..3 {
            message(WM_KEYDOWN, VK_RIGHT.0.into(), 0);
        }
        println!("keys: {:?} s further", pinned().unwrap() - clicked.unwrap());
        assert!(pinned() > clicked);
        window::with_ui(hwnd, |ui| {
            let mark = ui.focused().expect("a focus");
            assert_eq!(mark.name, "Pinned moment");
        });
        message(WM_KEYDOWN, VK_RETURN.0.into(), 0);
        assert_eq!(pinned(), None);
        window::with_ui(hwnd, |ui| assert_eq!(ui.focus, Some(GRAPH)));
        message(WM_KEYDOWN, VK_RETURN.0.into(), 0);
        assert!(pinned().is_some());
        press("Return to live");
        arrive(hwnd);
        assert_eq!(m.borrow().view.range, Range::Live(30 * DAY));
        assert_eq!(m.borrow().view.pinned, None);
        shared.ui_hwnd.store(0, Relaxed);
        window::Window::close(hwnd);
        live_for(100);
        drop(m);
        threads.stop();
        let _ = std::fs::remove_dir_all(dir);
    }
}
