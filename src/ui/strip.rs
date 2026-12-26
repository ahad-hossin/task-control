//! Strip with the temperature below the graph of the CPU and GPU tabs. P5.
//!
//! A part of the Monitor screen: how the parts work together is in `monitor.rs`. It follows the
//! points of the graph: from the live ring where that is enough, and else it asks the database
//! whenever the time bar has got new points, for the same range and level.

use crate::model::{Level, Measure};
use crate::recorder::{lock, Query, Reply, DEV_GPU};
use crate::ui::fmt;
use crate::ui::gfx::{Align, Gfx, Rect};
use crate::ui::graph::{self, plot_rect, Pt};
use crate::ui::kit::{font, mix, rect};
use crate::ui::monitor::{self, Monitor, Part, View, STRIP_IDS};
use crate::ui::theme::{Color, Theme};
use crate::ui::timebar::{point_at, Range};
use crate::ui::widgets::{Event, Role, Ui, Widget};

/// The tab, and the device whose temperature belongs to it: `None` is the CPU.
type Source = (Measure, Option<u32>);

#[derive(Default)]
pub struct State {
    of: Option<Source>,
    pts: Vec<Pt>,
    /// Seconds per database row of `pts`.
    step: i64,
    /// Newest row taken from the ring, and its value.
    seen: Option<i64>,
    last: Option<u64>,
    /// Request ID and level of the question that is on its way.
    asked: Option<(u64, Level)>,
    /// `pts` are those of a range before.
    old: bool,
    shown: bool,
}

fn source(m: &Monitor) -> Option<Source> {
    let measure = m.view.measure;
    match (measure, m.view.device) {
        (Measure::Cpu, _) => Some((measure, None)),
        (Measure::Gpu, Some(id)) => Some((measure, Some(id))),
        (Measure::Gpu, None) => {
            let gpus = m.details.devices.iter().filter(|d| d.kind == DEV_GPU);
            let gpu = gpus.map(|d| d.id).find(|id| m.warm.contains(id));
            // One missed reading is no reason to change.
            gpu.map(|id| (measure, Some(id)))
                .or(m.strip.of.filter(|of| of.0 == measure))
        }
        _ => None,
    }
}

/// The view with the temperature that belongs to `of`.
fn view_of(m: &Monitor, (_, device): Source) -> View {
    View {
        measure: Measure::Temp,
        device,
        ..m.view
    }
}

/// Adds what the ring has from the time `have` on. `m.strip.pts` end before that.
fn add_rows(m: &mut Monitor, have: i64) {
    let Some(of) = m.strip.of else { return };
    let view = view_of(m, of);
    let mut st = std::mem::take(&mut m.strip);
    let shared = m.shared.clone();
    for row in lock(&shared.live).ring.iter().filter(|r| r.t >= have) {
        let v = monitor::value(&view, row);
        m.add_to(&mut st.pts, st.step, row.t, v);
        (st.seen, st.last) = (Some(row.t), v.map(|v| v as u64));
    }
    let from = m.visible().0;
    st.pts.retain(|p| end_of(p, st.step) > from);
    st.shown = st.last.is_some() || !st.pts.is_empty();
    m.strip = st;
}

fn from_ring(m: &mut Monitor) {
    let st = &mut m.strip;
    (st.step, st.old, st.last) = (1, false, None);
    st.pts.clear();
    add_rows(m, i64::MIN);
}

fn end_of(p: &Pt, step: i64) -> i64 {
    p.t.saturating_add(i64::from(p.n).max(step))
}

/// `m.view` has changed from `old`.
pub fn view_changed(m: &mut Monitor, old: &View) {
    let of = source(m);
    if of == m.strip.of && m.view.range == old.range {
        return;
    }
    m.strip.asked = None;
    let same = of == m.strip.of;
    m.strip.of = of;
    if of.is_none() {
        m.strip = State::default();
    } else if same && m.timebar.waiting() {
        m.strip.old = true; // they stay for as long as those on the graph do
    } else {
        from_ring(m);
    }
}

/// The graph has got new points from the database.
pub fn points_changed(m: &mut Monitor, level: Level) {
    let Some(of) = m.strip.of else { return };
    if !monitor::shown(Measure::Temp) {
        return; // no sensor has answered in this run
    }
    let (from, to, buckets) = m.db_range(level);
    let query = Query::Graph {
        level,
        from,
        to,
        buckets,
        measure: Measure::Temp,
        device: of.1,
    };
    m.strip.asked = m.ask(Part::Strip, query).map(|id| (id, level));
    if m.strip.asked.is_none() {
        from_ring(m);
    }
}

/// True when the screen must be redrawn. For a `Key`, also that nobody else shall use it.
pub fn on_event(m: &mut Monitor, ev: &Event) -> bool {
    if *ev != Event::Tick || m.timebar.waiting() {
        return false;
    }
    let of = source(m);
    let back = m.strip.seen.is_some_and(|t| t >= m.now()); // the clock has moved back
    let again = of != m.strip.of || m.strip.asked.is_none() && (m.strip.old || back);
    if again {
        m.strip.of = of;
        from_ring(m);
    } else if m.strip.asked.is_none() {
        let have = m.strip.seen.map_or(i64::MIN, |t| t + 1);
        add_rows(m, have);
    }
    again // new rows redraw the screen anyway
}

/// The answer to a request of this file. True when the screen must be redrawn.
pub fn on_reply(m: &mut Monitor, id: u64, reply: Reply) -> bool {
    let Some((_, level)) = m.strip.asked.filter(|q| q.0 == id) else {
        return false; // a later question has taken its place
    };
    m.strip.asked = None;
    let Reply::Graph(pts) = reply else {
        from_ring(m);
        return true;
    };
    let st = &mut m.strip;
    let have = pts.last().map_or(i64::MIN, |p| p.t + i64::from(p.n));
    (st.pts, st.step, st.old) = (pts, level.secs(), false);
    add_rows(m, have);
    true
}

/// Whether the row has a place on the screen: on the CPU and GPU tabs, once there is a temperature.
pub fn shown(m: &Monitor) -> bool {
    m.strip.of.is_some() && m.strip.shown
}

fn name(of: Source) -> &'static str {
    match of.0 {
        Measure::Gpu => "GPU temperature",
        _ => "CPU temperature",
    }
}

/// For the tooltip and the screen reader: name and temperature at a time on the graph.
pub fn line(m: &Monitor, t: i64) -> Option<(&'static str, String)> {
    let p = point_at(&m.strip.pts, m.strip.step, t).filter(|_| !m.strip.old)?;
    Some((name(m.strip.of?), fmt::temp(p.avg.round() as u64)))
}

/// Up to here the strip is thin and has the accent color. 0.1 °C.
const WARM: f64 = 600.0;
/// Steps from there to the critical temperature, so that small changes need no rectangle each.
const STEPS: u32 = 10;

/// Where the strip is as high and red as it gets, in 0.1 °C.
fn critical(m: &Monitor, of: Source) -> f64 {
    let (key, or) = match of.0 {
        Measure::Gpu => ("temp_max_gpu", 90.0),
        // Without a limit of the user's: what a processor reaches under full load.
        _ => ("temp_max_cpu", 95.0),
    };
    let set = lock(&m.shared.settings)
        .get(key)
        .and_then(|v| v.parse().ok());
    set.filter(|v: &f64| v.is_finite()).unwrap_or(or) * 10.0
}

/// From 0 to `STEPS`: how far `v` is on the way to `critical`.
fn heat(v: f64, critical: f64) -> u32 {
    let from = WARM.min(critical - 100.0);
    ((v - from) / (critical - from) * f64::from(STEPS))
        .round()
        .clamp(0.0, f64::from(STEPS)) as u32
}

/// Height and color.
fn look(heat: u32, t: &Theme) -> (f32, Color) {
    let part = heat as f32 / STEPS as f32;
    let red = if t.dark {
        graph::RED_DARK
    } else {
        graph::RED_LIGHT
    };
    (3.0 + 5.0 * part, mix(t.accent, red, part))
}

/// Left and right edge of each stretch without a gap or a change, and its heat.
fn stretches(m: &Monitor, critical: f64) -> Vec<(f32, f32, u32)> {
    let plot = plot_rect(m.layout.graph);
    let x = |t: i64| m.x_at(t).clamp(plot.x, plot.x + plot.w);
    let mut out: Vec<(f32, f32, u32)> = Vec::new();
    let mut pts = m.strip.pts.iter().filter(|p| p.n > 0).peekable();
    while let Some(p) = pts.next() {
        let end = end_of(p, m.strip.step);
        // As `graph::draw`: a point holds until the next one unless a gap comes first.
        let end = match pts.peek() {
            Some(next) if next.t.saturating_sub(end) <= m.strip.step => next.t,
            _ => end,
        };
        let (a, b, heat) = (x(p.t), x(end), heat(p.avg, critical));
        match out.last_mut() {
            Some(last) if last.2 == heat && a <= last.1 => last.1 = b,
            _ if b > a => out.push((a, b, heat)),
            _ => {}
        }
    }
    out
}

/// Draws into `Layout::strip`, after the graph and not in the per-core view.
pub fn draw(m: &mut Monitor, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
    let Some(of) = m.strip.of.filter(|_| m.strip.shown) else {
        return;
    };
    // A little below the middle: the label of the graph is close above.
    let mid = r.y + r.h - 4.0;
    for (a, b, heat) in stretches(m, critical(m, of)) {
        let (h, color) = look(heat, t);
        let bar = rect(a, mid - h / 2.0, b - a, h);
        g.rrect(bar, 0.0, Some(mix(t.bg_bottom, color, 0.65)), None);
    }
    let value = match m.view.range {
        Range::Live(_) => m.strip.last,
        Range::Fixed(..) => m.strip.pts.last().map(|p| p.avg.round() as u64),
    };
    let value = value.map(fmt::temp);
    let plot = plot_rect(m.layout.graph);
    let x = plot.x + plot.w + 8.0;
    let at = rect(x, mid - 8.0, r.x + r.w - x, 16.0);
    let text = value.as_deref().unwrap_or("\u{2013}");
    g.text(text, at, font(12, 400), t.text_secondary, Align::Left);
    let said = value.as_deref().unwrap_or("unknown");
    let said = format!("{}: {said}", name(of));
    ui.add(Widget::new(STRIP_IDS.start, Role::Image, r, said));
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

    #[test]
    fn height_and_color() {
        for mode in [Mode::Light, Mode::Dark] {
            let t = resolve(mode, Accent::Teal);
            let at = |v| look(heat(v, 950.0), &t);
            assert_eq!(at(590.0), (3.0, t.accent));
            assert_eq!(at(600.0), (3.0, t.accent));
            let red = if t.dark {
                graph::RED_DARK
            } else {
                graph::RED_LIGHT
            };
            assert_eq!(at(950.0), (8.0, red));
            assert_eq!(at(1100.0), (8.0, red));
            assert!((3.1..7.9).contains(&at(780.0).0));
        }
        // A limit below 60 degrees still leaves room for the way to it.
        assert_eq!((heat(300.0, 500.0), heat(500.0, 500.0)), (0, STEPS));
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
        assert_eq!(m.strip.pts.len(), 9, "a gap for the one not known");
        assert_eq!(line(&m, T0 + 3), Some(("CPU temperature", fmt::temp(403))));
        tick(&mut m, warm(T0 + 10, Some(620), 700));
        assert_eq!(m.strip.last, Some(620));
        let fresh = Monitor::new(m.shared.clone());
        assert_eq!(fresh.strip.pts, m.strip.pts);
        // The first GPU that has a temperature.
        open(&mut m, Measure::Gpu);
        assert_eq!(
            (m.strip.of, m.strip.last),
            (Some((Measure::Gpu, Some(3))), Some(700))
        );
        tick(&mut m, warm(T0 + 11, Some(620), 0));
        assert_eq!((m.strip.last, m.strip.pts.len()), (None, 1), "missed once");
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
        assert_eq!(m.strip.pts.len(), 10, "those from before stay");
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
        assert_eq!(m.strip.pts.first(), Some(&old));
        assert_eq!(line(&m, T0 - 4990).unwrap().1, fmt::temp(800));
        assert_eq!(line(&m, T0 + 3).unwrap().1, fmt::temp(450), "from the ring");
        // An answer that comes too late is not used.
        assert!(!on_reply(&mut m, id, Reply::Graph(Vec::new())));
        assert_eq!(m.strip.pts.first(), Some(&old));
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

    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn strip_visual() {
        let light = resolve(Mode::Light, Accent::Teal);
        let dark = resolve(Mode::Dark, Accent::Teal);
        let hot = || {
            let mut rows = busy_rows(300);
            for r in &mut rows {
                let cpu = r.sys.v[S_CPU].unwrap();
                r.sys.v[S_CPU_TEMP] = Some(420 + cpu / 18);
            }
            Monitor::new(shared(rows))
        };
        for (t, name) in [
            (&light, "light"),
            (&dark, "dark"),
            (&contrast(), "contrast"),
        ] {
            for zoom in [100, 150] {
                picture(
                    &format!("strip-{name}-{zoom}"),
                    &mut hot(),
                    DEFAULT,
                    zoom,
                    t,
                );
            }
        }
        let mut m = hot();
        picture("strip-small", &mut m, SMALLEST, 100, &light);
        let at = plot_rect(m.layout.graph);
        m.on_event(&Event::MouseMove {
            x: at.x + at.w * 0.6,
            y: at.y + 40.0,
        });
        picture("strip-hover", &mut m, DEFAULT, 100, &light);
    }
}
