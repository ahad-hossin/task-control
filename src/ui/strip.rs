//! The line of the temperature on the graph of the CPU, GPU, Disk and Power tabs. P5.
//!
//! A part of the Monitor screen: how the parts work together is in `monitor.rs`. It follows the
//! points of the graph: from the live ring where that is enough, and else it asks the database
//! whenever the time bar has got new points, for the same range and level.
//!
//! The line is that of one part of the PC: the chosen one, or the hottest that belongs to the
//! tab. A fact below the graph is its key, and turns it off and on.

use std::borrow::Cow;
use std::mem::take;

use crate::model::{Level, Measure, Row, S_CPU_TEMP};
use crate::recorder::{lock, Query, Reply, WriterMsg, DEV_DISK, DEV_GPU};
use crate::sensors::pawnio::State as Driver;
use crate::ui::gfx::{Align, Gfx, Rect};
use crate::ui::graph::{self, plot_rect, Pt};
use crate::ui::kit::{edge, faded, font, rect};
use crate::ui::monitor::{self, Monitor, Part, View, LIVE, STRIP_IDS};
use crate::ui::screens::{Cmd, Panel};
use crate::ui::theme::Theme;
use crate::ui::timebar::{point_at, Range};
use crate::ui::widgets::{Event, Role, Ui, Widget};
use crate::ui::{fmt, parts, power};

/// Widgets, which are their actions too.
const LINE: u32 = STRIP_IDS.start;
const TURN_ON: u32 = STRIP_IDS.start + 1;

/// Setting: "0" hides the line.
const SHOWN: &str = "temp_line";
/// Setting: "1" once the user was told that the temperature of the CPU is off.
const TOLD: &str = "temp_off_told";
/// Another part takes the line over when it is this much hotter, in 0.1 °C, so that two of about
/// the same temperature do not take turns.
const HOTTER: u64 = 50;
/// So many rows in a row without a reading, and another part takes over.
const MISSED: u8 = 5;

/// Points that are drawn beside those of the graph, `N` for each time, over the same range.
pub struct Track<const N: usize> {
    pub pts: [Vec<Pt>; N],
    /// Seconds per database row of `pts`.
    pub step: i64,
    /// Newest row taken from the ring, and its values.
    seen: Option<i64>,
    pub last: [Option<f64>; N],
    /// Request ID and level of the question that is on its way.
    pub asked: Option<(u64, Level)>,
    /// `pts` are those of a range before. They stay for as long as those on the graph do.
    pub old: bool,
}

impl<const N: usize> Default for Track<N> {
    fn default() -> Track<N> {
        Track {
            pts: [const { Vec::new() }; N],
            step: 1,
            seen: None,
            last: [None; N],
            asked: None,
            old: false,
        }
    }
}

impl<const N: usize> Track<N> {
    /// Adds what the ring has from the time `have` on, where `pts` end.
    fn add_rows(&mut self, m: &Monitor, have: i64, values: impl Fn(&Row) -> [Option<f64>; N]) {
        for row in lock(&m.shared.live).ring.iter().filter(|r| r.t >= have) {
            self.last = values(row);
            self.seen = Some(row.t);
            for (pts, v) in self.pts.iter_mut().zip(self.last) {
                m.add_to(pts, self.step, row.t, v);
            }
        }
        let from = m.visible().0;
        for pts in &mut self.pts {
            pts.retain(|p| end_of(p, self.step) > from);
        }
    }

    /// Only what the ring has.
    pub fn restart(&mut self, m: &Monitor, values: impl Fn(&Row) -> [Option<f64>; N]) {
        *self = Track::default();
        self.add_rows(m, i64::MIN, values);
    }

    /// True when the screen must be redrawn also without a new row.
    pub fn tick(&mut self, m: &Monitor, values: impl Fn(&Row) -> [Option<f64>; N]) -> bool {
        if m.timebar.waiting() || self.asked.is_some() {
            return false;
        }
        let back = self.seen.is_some_and(|t| t >= m.now()); // the clock has moved back
        if self.old || back {
            self.restart(m, values);
            return true;
        }
        self.add_rows(m, self.seen.map_or(i64::MIN, |t| t + 1), values);
        false
    }

    /// The answer of the database, to which the newest rows are added.
    pub fn answer(
        &mut self,
        m: &Monitor,
        pts: [Vec<Pt>; N],
        level: Level,
        values: impl Fn(&Row) -> [Option<f64>; N],
    ) {
        let ends = pts.iter().filter_map(|p| p.last());
        let have = ends.map(|p| p.t + i64::from(p.n)).max();
        (self.pts, self.step) = (pts, level.secs());
        (self.asked, self.old) = (None, false);
        self.add_rows(m, have.unwrap_or(i64::MIN), values);
    }
}

fn end_of(p: &Pt, step: i64) -> i64 {
    p.t.saturating_add(i64::from(p.n).max(step))
}

/// Left and right edge on the graph of each point that can be seen there. As with `graph::draw`, a
/// point holds until the next one unless a gap comes first.
pub fn spans<'a>(m: &Monitor, pts: &'a [Pt], step: i64) -> Vec<(f32, f32, &'a Pt)> {
    let plot = plot_rect(m.layout.graph);
    // `x_at` looks at all points of the graph, so it is asked only twice.
    let (from, to) = m.visible();
    let (left, right) = (m.x_at(from), m.x_at(to));
    let per_sec = f64::from(right - left) / (to as f64 - from as f64);
    let x = |t: i64| {
        let x = f64::from(left) + (t as f64 - from as f64) * per_sec;
        (x as f32).clamp(plot.x, plot.x + plot.w)
    };
    let mut out = Vec::with_capacity(pts.len());
    for (i, p) in pts.iter().enumerate() {
        let end = match (end_of(p, step), pts.get(i + 1)) {
            (end, Some(next)) if next.t.saturating_sub(end) <= step => next.t,
            (end, _) => end,
        };
        let (a, b) = (x(p.t), x(end));
        if b > a {
            out.push((a, b, p));
        }
    }
    out
}

/// The tab, and the device whose temperature belongs to it: `None` is the CPU.
type Source = (Measure, Option<u32>);

#[derive(Default)]
pub struct State {
    of: Option<Source>,
    track: Track<1>,
    /// Rows in a row without a reading.
    missed: u8,
    /// The user is being told that the temperature of the CPU is off, for the first time.
    telling: bool,
}

/// The parts of the PC whose temperature belongs to the tab.
fn parts_of(m: &Monitor) -> Vec<Option<u32>> {
    let kind = match m.view.measure {
        Measure::Cpu => return vec![None],
        Measure::Disk => DEV_DISK,
        Measure::Gpu | Measure::Power => DEV_GPU,
        _ => return Vec::new(),
    };
    if m.view.device.is_some() {
        return vec![m.view.device];
    }
    let cpu = (m.view.measure == Measure::Power).then_some(None);
    let devs = m.details.devices.iter().filter(|d| d.kind == kind);
    cpu.into_iter().chain(devs.map(|d| Some(d.id))).collect()
}

fn source(m: &Monitor) -> Option<Source> {
    let measure = m.view.measure;
    let all = parts_of(m);
    if let [one] = all[..] {
        return Some((measure, one));
    }
    let old = m.strip.of.filter(|of| of.0 == measure);
    // What is hot now says nothing about then: see `points_changed`.
    if old.is_some() && matches!(m.view.range, Range::Fixed(..)) {
        return old;
    }
    let devs = power::temps(m).into_iter().map(|(id, v)| (Some(id), v));
    let cpu = m.sys.v[S_CPU_TEMP].map(|v| (None, v));
    let now: Vec<_> = cpu.into_iter().chain(devs).collect();
    let mut now = now.iter().filter(|n| all.contains(&n.0));
    let mine = old.and_then(|of| now.clone().find(|n| n.0 == of.1));
    let best = now.by_ref().max_by_key(|n| n.1);
    match (mine, best) {
        (Some(mine), Some(best)) if best.1 <= mine.1 + HOTTER => old,
        // One missed reading is no reason to change.
        (None, _) if old.is_some() && m.strip.missed < MISSED => old,
        (_, best) => best.map(|b| (measure, b.0)).or(old),
    }
}

/// What a row says about the source.
fn values(m: &Monitor) -> impl Fn(&Row) -> [Option<f64>; 1] {
    let view = View {
        measure: Measure::Temp,
        device: m.strip.of.and_then(|of| of.1),
        ..m.view
    };
    move |row| [monitor::value(&view, row)]
}

fn restart(m: &mut Monitor) {
    let mut track = take(&mut m.strip.track);
    track.restart(m, values(m));
    m.strip.track = track;
    m.strip.missed = 0;
}

/// `m.view` has changed from `old`.
pub fn view_changed(m: &mut Monitor, old: &View) {
    let of = source(m);
    let same = of == m.strip.of;
    if same && m.view.range == old.range {
        return;
    }
    m.strip.of = of;
    if of.is_none() {
        m.strip.track = Track::default();
    } else if same && m.timebar.waiting() {
        (m.strip.track.asked, m.strip.track.old) = (None, true);
    } else {
        restart(m);
    }
}

/// The graph has got new points from the database.
pub fn points_changed(m: &mut Monitor, level: Level) {
    let Some(of) = m.strip.of else { return };
    if !monitor::shown(Measure::Temp) {
        return; // no sensor has answered in this run
    }
    let (from, to, buckets) = m.db_range(level);
    let all = parts_of(m);
    let id = if all.len() > 1 && matches!(m.view.range, Range::Fixed(..)) {
        // The one that was hottest then.
        let job = Box::new(move |db: &mut crate::db::Db| {
            let mut best = (f64::MIN, of.1, Vec::new());
            for part in all {
                let pts = db.graph(level, from, to, buckets, Measure::Temp, part)?;
                let top = pts.iter().map(|p| p.peak).fold(f64::MIN, f64::max);
                if top > best.0 {
                    best = (top, part, pts);
                }
            }
            Ok(Reply::Hottest(best.1, best.2))
        });
        m.ask_db(Part::Strip, job)
    } else {
        let query = Query::Graph {
            level,
            from,
            to,
            buckets,
            measure: Measure::Temp,
            device: of.1,
        };
        m.ask(Part::Strip, query)
    };
    match id {
        Some(id) => m.strip.track.asked = Some((id, level)),
        None => restart(m),
    }
}

fn setting(m: &Monitor, key: &str) -> Option<String> {
    lock(&m.shared.settings).get(key).cloned()
}

fn store(m: &Monitor, key: &str, value: &str) {
    // It counts for this run also when there is no file to keep it in.
    lock(&m.shared.settings).insert(key.into(), value.into());
    if let Some(writer) = m.shared.writer.get() {
        let _ = writer.send(WriterMsg::Setting(key.into(), value.into()));
    }
}

/// True when the screen must be redrawn. For a `Key`, also that nobody else shall use it.
pub fn on_event(m: &mut Monitor, ev: &Event) -> bool {
    match *ev {
        Event::Tick => {}
        Event::Action(LINE) => {
            store(m, SHOWN, if on(m) { "0" } else { "1" });
            return true;
        }
        Event::Action(TURN_ON) => {
            m.strip.telling = false;
            m.commands.push(Cmd::Open(Panel::Settings));
            return true;
        }
        _ => return false,
    }
    let of = source(m);
    if of != m.strip.of && !m.timebar.waiting() {
        m.strip.of = of;
        restart(m);
        if m.view.range != LIVE {
            points_changed(m, m.timebar.level); // the ring is only the end of it
        }
        return true;
    }
    let mut track = take(&mut m.strip.track);
    let redraw = of.is_some() && track.tick(m, values(m));
    let missed = track.last[0].is_none();
    m.strip.track = track;
    m.strip.missed = if missed {
        m.strip.missed.saturating_add(1)
    } else {
        0
    };
    redraw
}

/// The answer to a request of this file. True when the screen must be redrawn.
pub fn on_reply(m: &mut Monitor, id: u64, reply: Reply) -> bool {
    let Some((_, level)) = m.strip.track.asked.filter(|q| q.0 == id) else {
        return false; // a later question has taken its place
    };
    let pts = match reply {
        Reply::Graph(pts) => pts,
        Reply::Hottest(part, pts) => {
            m.strip.of = m.strip.of.map(|of| (of.0, part));
            pts
        }
        _ => {
            restart(m);
            return true;
        }
    };
    let mut track = take(&mut m.strip.track);
    track.answer(m, [pts], level, values(m));
    m.strip.track = track;
    true
}

/// There is a temperature that belongs to the tab.
fn known(m: &Monitor) -> bool {
    let track = &m.strip.track;
    m.strip.of.is_some() && (track.last[0].is_some() || !track.pts[0].is_empty())
}

/// The user wants to see the line.
fn on(m: &Monitor) -> bool {
    setting(m, SHOWN).as_deref() != Some("0")
}

/// Whether the line is on the graph.
pub fn shown(m: &Monitor) -> bool {
    known(m) && on(m)
}

/// Whether the graph leaves room for the scale of the line. It does so too while the line is on
/// its way, so that the graph does not jump.
pub fn has_scale(m: &Monitor) -> bool {
    let coming = m.timebar.waiting() || m.strip.track.asked.is_some();
    let coming = coming && m.strip.of.is_some() && monitor::shown(Measure::Temp);
    on(m) && (known(m) || coming)
}

fn name(m: &Monitor, of: Source) -> Cow<'static, str> {
    let part = |id| m.details.devices.iter().find(|d| Some(d.id) == id);
    match of {
        (Measure::Disk | Measure::Gpu, id) if parts_of(m).len() > 1 => {
            // Which of them it is.
            part(id).map_or("Temperature".into(), |d| d.name.clone().into())
        }
        (Measure::Disk, _) => "Disk temperature".into(),
        (_, Some(_)) => "GPU temperature".into(),
        (_, None) => "CPU temperature".into(),
    }
}

/// For the tooltip and the screen reader: name and temperature at a time on the graph.
pub fn line(m: &Monitor, t: i64) -> Option<(Cow<'static, str>, String)> {
    let track = &m.strip.track;
    let p = point_at(&track.pts[0], track.step, t).filter(|_| !track.old && on(m))?;
    Some((name(m, m.strip.of?), fmt::temp(p.avg.round() as u64)))
}

/// The value at the end of the line, in 0.1 °C.
fn latest(m: &Monitor) -> Option<f64> {
    match m.view.range {
        Range::Live(_) => m.strip.track.last[0],
        Range::Fixed(..) => m.strip.track.pts[0].last().map(|p| p.avg),
    }
}

/// `latest` in words, with the part where the tab has more than one kind: `GPU 71 °C`.
pub fn text(m: &Monitor) -> Option<String> {
    let of = m.strip.of.filter(|_| known(m))?;
    let value = fmt::temp(latest(m)?.round() as u64);
    Some(match of {
        (Measure::Power, Some(_)) => format!("GPU {value}"),
        (Measure::Power, None) => format!("CPU {value}"),
        _ => value,
    })
}

/// Where the line of a part gets red, in 0.1 °C. `None` is the CPU.
pub fn critical(m: &Monitor, part: Option<u32>) -> f64 {
    let kind = m.details.devices.iter().find(|d| Some(d.id) == part);
    let (key, or) = match kind.map(|d| d.kind) {
        // Without a limit of the user's: what the makers say is too hot under full load.
        Some(DEV_DISK) => ("temp_max_disk", 70.0),
        Some(_) => ("temp_max_gpu", 90.0),
        None => ("temp_max_cpu", 95.0),
    };
    let set = setting(m, key).and_then(|v| v.parse().ok());
    set.filter(|v| (40.0..=120.0).contains(v)).unwrap_or(or) * 10.0
}

/// Draws the line over the graph, its scale into `Layout::strip` and its value at its end. Not in
/// the per-core view.
pub fn draw(m: &Monitor, g: &mut Gfx, r: Rect, t: &Theme) {
    let Some(of) = m.strip.of.filter(|_| shown(m)) else {
        return;
    };
    let track = &m.strip.track;
    if m.timebar.waiting() && !track.old {
        return; // the graph still shows another view
    }
    let small = font(12, 400);
    let critical = critical(m, of.1);
    let steps = spans(m, &track.pts[0], track.step);
    let scale = graph::heat_scale(&steps, critical);
    let graph = m.layout.graph;
    let plot = plot_rect(graph);
    for v in [scale.0, scale.1] {
        let at = rect(r.x, graph::heat_y(plot, scale, v) - 8.0, r.w, 16.0);
        let text = fmt::temp(v as u64);
        g.text(&text, at, small, t.text_secondary, Align::Left);
    }
    let merged = steps.iter().any(|s| i64::from(s.2.n) > track.step);
    graph::draw_temp(g, graph, &steps, scale, critical, merged, t);

    let Some(v) = latest(m) else { return };
    let y = graph::heat_y(plot, scale, v);
    let mut taken = vec![plot.y, plot.y + plot.h];
    let of_use = graph::scale(m.points(), m.view.measure);
    taken.extend(of_use.mid.map(|_| plot.y + plot.h / 2.0));
    let x = plot.x + plot.w + 8.0;
    let at = rect(x, beside(y, &taken) - 8.0, graph.x + graph.w - x, 16.0);
    let text = fmt::temp(v.round() as u64);
    let color = graph::heat(v, critical, t);
    g.text(&text, at, small, color, Align::Right);
}

/// The place nearest to `y` for the middle of a label that must not touch those at `taken`, which
/// are sorted by nothing but include both ends of the plot.
fn beside(y: f32, taken: &[f32]) -> f32 {
    const APART: f32 = 16.0;
    let ends = taken
        .iter()
        .fold((f32::MAX, f32::MIN), |e, v| (e.0.min(*v), e.1.max(*v)));
    let free = |at: f32| {
        (ends.0..=ends.1).contains(&at) && taken.iter().all(|v| (v - at).abs() >= APART - 0.01)
    };
    let places = taken.iter().flat_map(|v| [v - APART, v + APART]);
    let places = std::iter::once(y).chain(places).filter(|at| free(*at));
    places
        .min_by(|a, b| (a - y).abs().total_cmp(&(b - y).abs()))
        .unwrap_or(y)
}

/// Draws the key of the line, which turns it off and on, or once that there is none for the CPU.
/// `r` is the room for it in the line below the graph. Returns where the rest starts.
pub fn draw_fact(m: &mut Monitor, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
    const KEY: f32 = 18.0;
    let Some(of) = m.strip.of.filter(|_| known(m)) else {
        if !tells(m) {
            return r.x;
        }
        let text = "CPU temperature is off";
        let at = rect(r.x - 8.0, r.y, parts::plain_width(g, text), r.h);
        let name = "CPU temperature is off. Open the settings to turn it on";
        parts::plain(g, ui, TURN_ON, at, text, None, name, t);
        return at.x + at.w + 8.0;
    };
    let (on, now) = (on(m), text(m));
    let text = now.as_deref().unwrap_or("\u{2013}");
    let small = font(12, 500);
    // Room for a long value, so that the facts after it stay in place.
    let room = g.text_width("GPU 88 \u{b0}C", small);
    let room = if of.0 == Measure::Power { room } else { 0.0 };
    let w = g.text_width(text, small).max(room).ceil() + 1.0;
    let at = rect(r.x - 8.0, r.y, KEY + w + 16.0, r.h);
    let heat = ui.heat(LINE).min(1.0);
    if heat > 0.0 {
        g.rrect(at, 8.0, Some(faded(t.text, 0.06 * heat)), edge(t));
    }
    let y = r.y + r.h / 2.0;
    if on {
        let color = latest(m).map_or(t.text_secondary, |v| graph::heat(v, critical(m, of.1), t));
        g.rrect(rect(r.x, y - 1.5, 12.0, 3.0), 1.5, Some(color), None);
    } else {
        let ring = Some((t.text_secondary, 1.0));
        g.rrect(rect(r.x + 0.5, y - 2.0, 11.0, 4.0), 2.0, None, ring);
    }
    let lit = ui.hot == Some(LINE);
    let ink = if lit { t.text } else { t.text_secondary };
    g.text(text, rect(r.x + KEY, r.y, w, r.h), small, ink, Align::Left);
    ui.add(Widget {
        action: LINE,
        selected: on,
        value: now.unwrap_or("unknown".into()),
        ..Widget::new(
            LINE,
            Role::Switch,
            at,
            format!("{} on the graph", name(m, of)),
        )
    });
    at.x + at.w + 8.0
}

/// Whether to say that the temperature of the CPU is off: until it was clicked, and only in the
/// first run that could say it.
fn tells(m: &mut Monitor) -> bool {
    let off = matches!(
        *lock(&m.shared.cpu_temp),
        Driver::Off | Driver::NotInstalled
    );
    // The settings are read by the time the devices have their IDs.
    let ready = !m.details.devices.is_empty() && m.sys.v[S_CPU_TEMP].is_none();
    let wanted = setting(m, "cpu_temp").as_deref() == Some("1");
    if m.view.measure != Measure::Cpu || !off || !ready || wanted {
        return false;
    }
    if setting(m, TOLD).is_none() {
        store(m, TOLD, "1");
        m.strip.telling = true;
    }
    m.strip.telling
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;
    use crate::model::*;
    use crate::pack;
    use crate::recorder::WriterMsg;
    use crate::ui::monitor::tests::*;
    use crate::ui::theme::{resolve, Accent, Mode};
    use crate::ui::timebar;

    /// With the temperature of the CPU, and of GPU 3 if it is not 0.
    fn warm(t: i64, cpu: Option<u64>, gpu: u64) -> Row {
        let mut r = row(t, 1000);
        r.sys.v[S_CPU_TEMP] = cpu;
        let mut dev = pack::decode(&r.dev).unwrap().1;
        for e in dev.iter_mut().filter(|e| e.id == 3 && gpu > 0) {
            e.v[D_TEMP] = gpu;
            e.mask |= 1 << D_TEMP;
        }
        r.dev = pack::encode(&dev, true);
        r
    }

    /// With the temperatures of these devices, in 0.1 °C.
    fn heated(t: i64, cpu: Option<u64>, devs: &[(u32, u64)]) -> Row {
        let mut r = warm(t, cpu, 0);
        r.sys.v[S_E_CPU] = Some(500);
        let mut all = pack::decode(&r.dev).unwrap().1;
        for (id, temp) in devs {
            let e = all.iter_mut().find(|e| e.id == *id).unwrap();
            e.v[D_TEMP] = *temp;
            e.mask |= 1 << D_TEMP;
        }
        r.dev = pack::encode(&all, true);
        r
    }

    fn set(m: &Monitor, key: &str, value: &str) {
        lock(&m.shared.settings).insert(key.into(), value.into());
    }

    /// Draws a frame and gives its widgets.
    fn frame(m: &mut Monitor) -> Vec<Widget> {
        let t = resolve(Mode::Dark, Accent::Teal);
        let mut g = Gfx::offscreen(853, 959, 96.0).expect("gfx");
        let mut ui = Ui::default();
        g.begin(t.bg_top);
        ui.begin();
        m.draw(&mut g, &mut ui, rect(0.0, 0.0, 785.0, 843.0), &t);
        assert!(!g.end());
        ui.widgets
    }

    #[test]
    fn each_tab_has_the_temperature_that_belongs_to_it() {
        let temps = [(1, 380), (2, 510), (3, 640), (4, 450)];
        let mut m = Monitor::new(shared((0..3).map(|i| heated(T0 + i, Some(600), &temps))));
        let now = |m: &Monitor| (shown(m), text(m));
        assert_eq!(now(&m), (true, Some(fmt::temp(600))));
        for (measure, expect, says) in [
            (Measure::Disk, fmt::temp(510), "WDC WD80EFAX"),
            (Measure::Gpu, fmt::temp(640), "NVIDIA GeForce RTX 4090"),
            (
                Measure::Power,
                format!("GPU {}", fmt::temp(640)),
                "GPU temperature",
            ),
        ] {
            open(&mut m, measure);
            assert_eq!(now(&m), (true, Some(expect)));
            assert_eq!(line(&m, T0 + 1).unwrap().0, says);
        }
        // The chosen one, also when it is not the hottest.
        open(&mut m, Measure::Disk);
        m.set_view(View {
            device: Some(1),
            ..m.view
        });
        assert_eq!(now(&m), (true, Some(fmt::temp(380))));
        assert_eq!(line(&m, T0 + 1).unwrap().0, "Disk temperature");
        // Nothing there has one. The Temp tab is its own line.
        for measure in [Measure::Mem, Measure::Net, Measure::Procs, Measure::Temp] {
            open(&mut m, measure);
            assert_eq!(now(&m), (false, None));
            assert_eq!(line(&m, T0 + 1), None);
            assert!(!has_scale(&m) && frame(&mut m).iter().all(|w| w.id != LINE));
        }
    }

    #[test]
    fn the_hottest_part_changes_only_when_it_is_clear() {
        let mut m = Monitor::new(shared([heated(T0, Some(600), &[(3, 620)])]));
        open(&mut m, Measure::Power);
        assert_eq!(m.strip.of, Some((Measure::Power, Some(3))));
        tick(&mut m, heated(T0 + 1, Some(670), &[(3, 620)]));
        assert_eq!(m.strip.of, Some((Measure::Power, Some(3))));
        tick(&mut m, heated(T0 + 2, Some(671), &[(3, 620)]));
        assert_eq!(m.strip.of, Some((Measure::Power, None)));
        assert_eq!(m.strip.track.pts[0].len(), 3, "its own past");
        assert_eq!(line(&m, T0).unwrap().1, fmt::temp(600));
        // Its sensor is gone for good.
        for i in 3..12 {
            tick(&mut m, heated(T0 + i, None, &[(3, 620)]));
        }
        assert_eq!(m.strip.of, Some((Measure::Power, Some(3))));
    }

    #[test]
    fn limits_say_where_it_is_red() {
        let m = Monitor::new(shared([row(T0, 100)]));
        let all = |m: &Monitor| [None, Some(3), Some(1)].map(|part| critical(m, part));
        assert_eq!(all(&m), [950.0, 900.0, 700.0]);
        set(&m, "temp_max_cpu", "85");
        set(&m, "temp_max_gpu", "abc");
        set(&m, "temp_max_disk", "4000");
        assert_eq!(all(&m), [850.0, 900.0, 700.0]);
    }

    #[test]
    fn a_click_hides_the_line_and_shows_it_again() {
        let mut m = Monitor::new(shared((0..9).map(|i| warm(T0 + i, Some(650), 0))));
        let (tx, rx) = channel();
        m.shared.writer.set(tx).unwrap();
        let key = |all: &[Widget]| all.iter().find(|w| w.id == LINE).cloned().unwrap();
        let w = key(&frame(&mut m));
        assert_eq!(
            (w.role, w.selected, w.value),
            (Role::Switch, true, fmt::temp(650))
        );
        assert_eq!(w.name, "CPU temperature on the graph");
        assert!(w.rect.h >= 28.0);
        let narrow = m.layout.graph;
        let said = frame(&mut m).iter().any(|w| {
            w.role == Role::Image && w.name == format!("CPU use: 10.0%, {}", fmt::temp(650))
        });
        assert!(said);
        assert!(m.on_event(&Event::Action(LINE)));
        // The value stays, so that there is something to click.
        let w = key(&frame(&mut m));
        assert_eq!((w.selected, w.value), (false, fmt::temp(650)));
        assert!(m.layout.graph.w > narrow.w && m.layout.graph.h == narrow.h);
        assert_eq!((shown(&m), line(&m, T0 + 3)), (false, None));
        let kept = rx.try_iter().find_map(|msg| match msg {
            WriterMsg::Setting(key, value) => Some((key, value)),
            _ => None,
        });
        assert_eq!(kept, Some((SHOWN.into(), "0".into())));
        // Also in the next window.
        assert!(!shown(&Monitor::new(m.shared.clone())));
        m.on_event(&Event::Action(LINE));
        assert!(shown(&m));
    }

    #[test]
    fn says_once_that_the_temperature_is_off() {
        let told = |m: &mut Monitor| frame(m).iter().any(|w| w.id == TURN_ON);
        let shared = shared([row(T0, 100)]);
        let mut m = Monitor::new(shared.clone());
        assert!(told(&mut m) && told(&mut m));
        open(&mut m, Measure::Gpu);
        assert!(!told(&mut m));
        open(&mut m, Measure::Cpu);
        m.on_event(&Event::Action(TURN_ON));
        assert_eq!(take(&mut m.commands), [Cmd::Open(Panel::Settings)]);
        assert!(!told(&mut m));
        assert!(
            !told(&mut Monitor::new(shared.clone())),
            "not at each start"
        );
        // Not where it cannot be turned on, or is about to come.
        lock(&shared.settings).clear();
        *lock(&shared.cpu_temp) = Driver::Unsupported;
        assert!(!told(&mut Monitor::new(shared.clone())));
        *lock(&shared.cpu_temp) = Driver::Off;
        set(&m, "cpu_temp", "1");
        assert!(!told(&mut Monitor::new(shared)));
    }

    #[test]
    fn gaps_stay_gaps_and_labels_do_not_touch() {
        let known = |i: i64| !(3..6).contains(&i);
        let rows = (0..10).map(|i| warm(T0 + i, known(i).then_some(500), 0));
        let m = Monitor::new(shared(rows));
        let steps = spans(&m, &m.strip.track.pts[0], 1);
        assert_eq!(steps.len(), 7);
        let holes = steps.windows(2).filter(|w| w[1].0 > w[0].1).count();
        assert_eq!(holes, 1);
        // Each is where the graph has the same second.
        for (a, _, p) in &steps {
            assert!((a - m.x_at(p.t)).abs() < 0.01);
        }

        let ends = [100.0, 184.0];
        assert_eq!(beside(140.0, &ends), 140.0);
        assert_eq!(beside(101.0, &ends), 116.0);
        assert_eq!(beside(184.0, &ends), 168.0);
        let three = [100.0, 184.0, 142.0];
        assert_eq!(beside(143.0, &three), 158.0);
        assert_eq!(beside(128.0, &three), 126.0);
    }

    #[test]
    fn a_time_in_the_past_has_the_part_that_was_hottest_then() {
        let temps = [(1, 380), (2, 510)];
        let shared = shared((0..9).map(|i| heated(T0 + i, Some(600), &temps)));
        let (tx, rx) = channel();
        shared.writer.set(tx).unwrap();
        let mut m = Monitor::new(shared);
        open(&mut m, Measure::Disk);
        m.set_view(View {
            range: Range::Fixed(T0 - 9000, T0 - 5000),
            ..m.view
        });
        rx.try_iter().for_each(drop);
        points_changed(&mut m, Level::M1);
        let asked = rx.try_iter().find_map(|msg| match msg {
            WriterMsg::Db(_, id) => Some(id),
            _ => None,
        });
        let then = Pt {
            t: T0 - 8000,
            avg: 600.0,
            peak: 700.0,
            n: 60,
        };
        assert!(m.on_reply(asked.unwrap(), Reply::Hottest(Some(1), vec![then])));
        let name = "Samsung SSD 990 PRO 2TB";
        assert_eq!(line(&m, T0 - 7990), Some((name.into(), fmt::temp(600))));
        // What is hot now does not change that.
        push(&m.shared, heated(T0 + 9, Some(600), &temps));
        m.on_event(&Event::Tick);
        assert_eq!(m.strip.of, Some((Measure::Disk, Some(1))));
        m.set_view(View {
            range: LIVE,
            ..m.view
        });
        assert_eq!(m.strip.of, Some((Measure::Disk, Some(2))));
    }

    #[test]
    fn follows_the_ring() {
        let rows = (0..10).map(|i| warm(T0 + i, (i != 5).then_some(400 + i as u64), 0));
        let mut m = Monitor::new(shared(rows));
        m.set_view(View {
            measure: Measure::Mem,
            ..m.view
        });
        assert!(!shown(&m));
        open(&mut m, Measure::Cpu);
        assert!(shown(&m));
        assert_eq!(m.strip.track.pts[0].len(), 9, "a gap for the one not known");
        assert_eq!(
            line(&m, T0 + 3),
            Some(("CPU temperature".into(), fmt::temp(403)))
        );
        tick(&mut m, warm(T0 + 10, Some(620), 700));
        assert_eq!(m.strip.track.last[0], Some(620.0));
        let fresh = Monitor::new(m.shared.clone());
        assert_eq!(fresh.strip.track.pts[0], m.strip.track.pts[0]);
        // The first GPU that has a temperature.
        open(&mut m, Measure::Gpu);
        assert_eq!(
            (m.strip.of, m.strip.track.last[0]),
            (Some((Measure::Gpu, Some(3))), Some(700.0))
        );
        tick(&mut m, warm(T0 + 11, Some(620), 0));
        assert_eq!(
            (m.strip.track.last[0], m.strip.track.pts[0].len()),
            (None, 1),
            "missed once"
        );
        assert!(shown(&m));
        // No temperature at all: no row.
        let mut m = Monitor::new(shared([warm(T0, None, 0)]));
        tick(&mut m, warm(T0 + 1, None, 0));
        assert!(!shown(&m));
        open(&mut m, Measure::Gpu);
        assert!(!shown(&m));
    }

    #[test]
    fn asks_when_the_graph_has_new_points() {
        let shared = shared((0..10).map(|i| warm(T0 + i, Some(450), 0)));
        let (tx, rx) = channel();
        shared.writer.set(tx).unwrap();
        let mut m = Monitor::new(shared);
        let next = || loop {
            match rx.try_recv().expect("a question") {
                WriterMsg::Query(q, id) => return (q, id),
                _ => continue,
            }
        };
        m.set_view(View {
            range: Range::Live(10_800),
            ..m.view
        });
        assert_eq!(m.strip.track.pts[0].len(), 10, "those from before stay");
        assert_eq!(line(&m, T0 + 3), None, "but are not of this range");
        let (_, id) = next();
        m.on_reply(id, Reply::Bounds([Some((T0 - 90_000, T0)); 3]));
        let id = loop {
            let (q, id) = next();
            match q {
                Query::Graph {
                    measure: Measure::Temp,
                    device,
                    level,
                    to,
                    ..
                } => {
                    assert_eq!((device, level, to), (None, Level::S1, T0 + 10));
                    break id;
                }
                Query::Graph { .. } => m.on_reply(id, Reply::Graph(Vec::new())),
                _ => continue,
            };
        };
        let old = Pt {
            t: T0 - 5000,
            avg: 800.0,
            peak: 810.0,
            n: 15,
        };
        assert!(m.on_reply(id, Reply::Graph(vec![old])));
        assert_eq!(m.strip.track.pts[0].first(), Some(&old));
        assert_eq!(line(&m, T0 - 4990).unwrap().1, fmt::temp(800));
        assert_eq!(line(&m, T0 + 3).unwrap().1, fmt::temp(450), "from the ring");
        // An answer that comes too late is not used.
        assert!(!on_reply(&mut m, id, Reply::Graph(Vec::new())));
        assert_eq!(m.strip.track.pts[0].first(), Some(&old));
    }

    #[test]
    fn the_screen_reader_gets_it_for_a_pinned_moment() {
        let mut m = Monitor::new(shared((0..10).map(|i| warm(T0 + i, Some(620), 0))));
        m.set_view(View {
            pinned: Some(T0 + 4),
            ..m.view
        });
        let said = timebar::spoken(&m);
        assert!(
            said.ends_with(&format!("CPU temperature {}", fmt::temp(620))),
            "{said}"
        );
    }

    /// Five minutes in which the parts get as hot as `hot`, from 0 to 1.
    fn day(hot: f64) -> Vec<Row> {
        let mut rows = busy_rows(300);
        let mut heat = 0.0;
        for r in &mut rows {
            let v = &mut r.sys.v;
            let load = v[S_CPU].unwrap() as f64 / 10_000.0;
            // Heat follows the use slowly.
            heat += (load - heat) * 0.06;
            let at = |cold: f64, most: f64| (cold + (most - cold) * heat * 1.25 * hot) as u64;
            v[S_CPU_TEMP] = Some(at(340.0, 960.0));
            v[S_GPU] = Some((load * 8200.0) as u64);
            v[S_E_GPU] = Some(200 + (load * 1900.0) as u64);
            (v[S_E_EST], v[S_E_LOSS]) = (Some(310), Some(90));
            let mut devs = pack::decode(&r.dev).unwrap().1;
            let temps = [at(330.0, 690.0), 360, at(320.0, 900.0), 380];
            for (e, temp) in devs.iter_mut().zip(temps) {
                e.v[D_TEMP] = temp;
                e.mask |= 1 << D_TEMP;
            }
            r.dev = pack::encode(&devs, true);
        }
        rows
    }

    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn strip_visual() {
        let light = resolve(Mode::Light, Accent::Teal);
        let dark = resolve(Mode::Dark, Accent::Teal);
        let tabs = [
            (Measure::Cpu, "cpu"),
            (Measure::Gpu, "gpu"),
            (Measure::Disk, "disk"),
            (Measure::Power, "power"),
            (Measure::Temp, "temp"),
        ];
        for (measure, tab) in tabs {
            for (t, name) in [(&light, "light"), (&dark, "dark")] {
                for (hot, how) in [(0.1, "cold"), (0.5, "warm"), (1.0, "hot")] {
                    let mut m = Monitor::new(shared(day(hot)));
                    open(&mut m, measure);
                    let file = format!("strip-{tab}-{name}-{how}");
                    picture(&file, &mut m, DEFAULT, 100, t);
                    picture(&format!("{file}-small"), &mut m, SMALLEST, 100, t);
                }
            }
        }
        let hot = || Monitor::new(shared(day(1.0)));
        picture("strip-contrast", &mut hot(), DEFAULT, 100, &contrast());
        picture("strip-150", &mut hot(), DEFAULT, 150, &dark);
        let mut m = hot();
        m.on_event(&Event::Action(LINE));
        picture("strip-hidden", &mut m, DEFAULT, 100, &dark);
        m.on_event(&Event::Action(LINE));
        let at = plot_rect(m.layout.graph);
        m.on_event(&Event::MouseMove {
            x: at.x + at.w * 0.6,
            y: at.y + 40.0,
        });
        picture("strip-hover", &mut m, DEFAULT, 100, &dark);
        // No reading for a while.
        let mut rows = day(1.0);
        rows[140..190]
            .iter_mut()
            .for_each(|r| r.sys.v[S_CPU_TEMP] = None);
        let mut m = Monitor::new(shared(rows));
        picture("strip-gap", &mut m, DEFAULT, 100, &dark);
        let mut rows = day(1.0);
        rows.iter_mut().for_each(|r| r.sys.v[S_CPU_TEMP] = None);
        let mut m = Monitor::new(shared(rows));
        picture("strip-off", &mut m, DEFAULT, 100, &dark);
        // A month, with peaks.
        let mut m = hot();
        m.set_view(View {
            range: Range::Live(30 * 86_400),
            ..m.view
        });
        let from = m.visible().0;
        let month = |low: f64, high: f64| -> Vec<Pt> {
            let one = |i: i64| {
                let day = ((i as f64) / 23.0).sin().max(0.0);
                Pt {
                    t: from + i * 3600,
                    avg: low + (high - low) * day * 0.5,
                    peak: low + (high - low) * day * if i % 7 == 0 { 1.0 } else { 0.7 },
                    n: 3600,
                }
            };
            (0..700).map(one).collect()
        };
        m.set_points(month(400.0, 9000.0), 300);
        let mut track = take(&mut m.strip.track);
        track.answer(&m, [month(380.0, 930.0)], Level::M5, values(&m));
        m.strip.track = track;
        picture("strip-month", &mut m, DEFAULT, 100, &dark);
        // Only here: the unit counts for the whole program.
        fmt::set_fahrenheit(true);
        assert_eq!(
            text(&hot()).unwrap(),
            fmt::temp(latest(&hot()).unwrap() as u64)
        );
        assert!(text(&hot()).unwrap().ends_with("\u{b0}F"));
        picture("strip-fahrenheit", &mut hot(), DEFAULT, 100, &light);
        fmt::set_fahrenheit(false);
    }
}
