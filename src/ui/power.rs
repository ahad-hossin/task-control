//! Temp and Power tabs. P6.
//!
//! A part of the Monitor screen: how the parts work together is in `monitor.rs`. Widget IDs and
//! actions from `monitor::POWER_IDS`.
//!
//! The Power tab has the ordinary graph, whose line is the total, and below that line a layer for
//! each part: what the CPU and the graphics card measure, and what is estimated for the other
//! parts and for the loss of the power supply. The details line names the layers and is their key.
//! The Temp tab has the ordinary graph of one sensor, and the details line names them all.

use std::borrow::Cow;
use std::mem::take;
use std::sync::{Arc, Mutex};

use crate::lang;
use crate::model::{Level, Measure, Row, D_TEMP, S_CPU_TEMP, S_E_CPU, S_E_EST, S_E_GPU, S_E_LOSS};
use crate::pack;
use crate::recorder::{lock, Reply, Shared, DEV_GPU};
use crate::sensors::pawnio::State as Driver;
use crate::sensors::{self, split};
use crate::ui::dialog::{Dialog, Look};
use crate::ui::fmt;
use crate::ui::gfx::{Gfx, Rect};
use crate::ui::graph::{self, plot_rect, Pt};
use crate::ui::kit::{faded, rect};
use crate::ui::monitor::{Item, Monitor, Part, View, POWER_IDS};
use crate::ui::screens::{Cmd, Page, Panel};
use crate::ui::strip::{spans, Track};
use crate::ui::theme::{Color, Theme};
use crate::ui::timebar::point_at;
use crate::ui::widgets::Event;
use crate::ui::{compare, cost};

/// Buttons, which are their actions too, and the tag of the question.
pub const COST: u32 = POWER_IDS.start;
const TURN_ON: u32 = POWER_IDS.start + 1;
const INSTALL: u32 = POWER_IDS.start + 2;

/// From the bottom of the graph up. The last two are estimates.
const LAYERS: [(&str, usize); 4] = [
    ("CPU", S_E_CPU),
    ("GPU", S_E_GPU),
    (n!("Other parts"), S_E_EST),
    (n!("Power supply"), S_E_LOSS),
];
const ESTIMATED: usize = 2;
/// Seconds until the energy of today is asked for again.
const AGAIN: u32 = 300;

#[derive(Default)]
pub struct State {
    /// The layers, in 0.1 W.
    track: Track<4>,
    /// See `temps`.
    temps: Vec<(u32, u64)>,
    /// 0.1 J since midnight, and the question for it that is on its way.
    today: Option<u64>,
    asked_today: Option<u64>,
    /// Ticks until it is asked again.
    wait: u32,
    /// The CPU temperature is being switched on.
    turning: Option<u64>,
    /// Why that did not work.
    failed: Arc<Mutex<Option<String>>>,
}

/// Color of a layer.
pub fn tone(layer: usize, t: &Theme) -> Color {
    const PARTS: [f32; 4] = [0.7, 0.46, 0.28, 0.14];
    faded(t.accent, PARTS[layer.min(3)])
}

/// `0.1 W`, with the sign of an estimate.
fn watts(layer: usize, v: f64) -> String {
    let text = fmt::watts(v.round() as u64);
    if layer >= ESTIMATED {
        format!("~{text}")
    } else {
        text
    }
}

fn values(row: &Row) -> [Option<f64>; 4] {
    LAYERS.map(|(_, i)| row.sys.v[i].map(|v| v as f64))
}

fn restart(m: &mut Monitor) {
    let mut track = take(&mut m.power.track);
    track.restart(m, values);
    m.power.track = track;
}

/// Device and 0.1 °C of every sensor in the newest row.
pub fn temps(shared: &Shared) -> Vec<(u32, u64)> {
    let live = lock(&shared.live);
    let devs = live.ring.back().and_then(|r| pack::decode(&r.dev).ok());
    let devs = devs.map_or(Vec::new(), |d| d.1);
    let warm = devs.iter().filter(|e| e.mask >> D_TEMP & 1 == 1);
    warm.map(|e| (e.id, e.v[D_TEMP])).collect()
}

/// `m.view` has changed from `old`.
pub fn view_changed(m: &mut Monitor, old: &View) {
    if m.view.measure == Measure::Temp {
        m.power.temps = temps(&m.shared);
    }
    if m.view.measure != Measure::Power {
        m.power.track = Track::default();
        return;
    }
    let same = old.measure == Measure::Power;
    if same && m.view.range == old.range {
        return;
    }
    if !same {
        m.power.wait = 0;
    }
    if same && m.timebar.waiting() {
        (m.power.track.asked, m.power.track.old) = (None, true);
    } else {
        restart(m);
    }
}

/// The graph has got new points from the database.
pub fn points_changed(m: &mut Monitor, level: Level) {
    if m.view.measure != Measure::Power {
        return;
    }
    let parts = m.db_parts(level);
    let job = Box::new(move |db: &mut crate::db::Db| {
        let mut out = Vec::new();
        for (from, to, buckets) in parts {
            out.extend(split::graph(db.conn(), level, from, to, buckets)?);
        }
        Ok(Reply::Power(out))
    });
    match m.ask_db(Part::Power, job) {
        Some(id) => m.power.track.asked = Some((id, level)),
        None => restart(m),
    }
}

/// True when the screen must be redrawn. For a `Key`, also that nobody else shall use it.
pub fn on_event(m: &mut Monitor, ev: &Event) -> bool {
    match *ev {
        Event::Tick if m.view.measure == Measure::Temp => {
            m.power.temps = temps(&m.shared);
            false
        }
        Event::Tick if m.view.measure == Measure::Power => {
            if m.power.asked_today.is_none() {
                if m.power.wait == 0 {
                    let now = cost::unix_now();
                    let from = fmt::day_start(now).unwrap_or(now);
                    m.power.asked_today = m.ask_db(Part::Power, cost::job(from, now));
                    m.power.wait = AGAIN;
                } else {
                    m.power.wait -= 1;
                }
            }
            let mut track = take(&mut m.power.track);
            let redraw = track.tick(m, values);
            m.power.track = track;
            redraw
        }
        Event::Action(COST) => {
            m.commands.push(Cmd::Open(Panel::Cost));
            true
        }
        Event::Action(TURN_ON) => {
            m.commands.push(Cmd::Ask(Dialog {
                owner: Page::Monitor.owner(),
                tag: INSTALL,
                title: t!("Turn on CPU temperature?").into(),
                text:
                    t!("To read the CPU temperature, Task Control needs a driver (PawnIO, by \
                       namazso, signed by Microsoft). If it is not on this PC yet, it is installed \
                       now.\nIt can be removed at any time in Settings or by removing Task Control.")
                        .into(),
                check: None,
                buttons: vec![
                    (t!("Cancel").into(), Look::Plain),
                    (t!("Turn on").into(), Look::Main),
                ],
            }));
            true
        }
        Event::Answer {
            tag: INSTALL,
            button: 1,
            ..
        } if m.power.turning.is_none() => {
            let (shared, failed) = (m.shared.clone(), m.power.failed.clone());
            *lock(&failed) = None;
            // It installs a driver and waits for it: not on this thread.
            let id = m.work(Part::Power, move || {
                if let Err(why) = sensors::set_cpu_temp(&shared, true) {
                    *lock(&failed) = Some(why);
                }
                Reply::Done
            });
            m.power.turning = Some(id);
            true
        }
        _ => false,
    }
}

/// The answer to a request of this file. True when the screen must be redrawn.
pub fn on_reply(m: &mut Monitor, id: u64, reply: Reply) -> bool {
    if m.power.asked_today.take_if(|a| *a == id).is_some() {
        // Nothing recorded today is not "0 kWh".
        m.power.today = match reply {
            Reply::Costs(c) if c.secs > 0 => Some(c.total),
            _ => None,
        };
        return true;
    }
    if m.power.turning.take_if(|a| *a == id).is_some() {
        return true;
    }
    let Some((_, level)) = m.power.track.asked.filter(|q| q.0 == id) else {
        return false; // a later question has taken its place
    };
    let Reply::Power(all) = reply else {
        restart(m);
        return true;
    };
    let mut pts: [Vec<Pt>; 4] = Default::default();
    for p in &all {
        let parts = [Some(p.cpu), p.gpu, Some(p.est), Some(p.loss)];
        for (pts, w) in pts.iter_mut().zip(parts) {
            // Watts to the unit of the graph.
            let avg = w.map(|w| w * 10.0);
            pts.extend(avg.map(|avg| Pt {
                t: p.t,
                avg,
                peak: avg,
                n: p.n,
            }));
        }
    }
    let mut track = take(&mut m.power.track);
    track.answer(m, pts, level, values);
    m.power.track = track;
    true
}

/// Watts of each layer at the time of the point `p` of the first one. `None` is unknown.
fn layers_at(track: &Track<4>, p: &Pt) -> [Option<f64>; 4] {
    let other = |i: usize| point_at(&track.pts[i], track.step, p.t).map(|q| q.avg);
    [Some(p.avg), other(1), other(2), other(3)]
}

/// Draws the layers of the Power tab into `r`. The ordinary graph comes over them: its line is
/// their sum.
pub fn draw_graph(m: &Monitor, g: &mut Gfx, r: Rect, t: &Theme) {
    let track = &m.power.track;
    if track.old || m.timebar.waiting() {
        return; // the graph still shows another view
    }
    let plot = plot_rect(r);
    let scale = compare::scale(m, graph::scale(m.points(), Measure::Power));
    let base = plot.y + plot.h;
    // On whole pixels, or a pale line would show between two neighbors.
    let px = g.scale();
    let snap = |v: f32| (v * px).round() / px;
    g.push_clip(plot);
    for (a, b, p) in spans(m, &track.pts[0], track.step) {
        let (a, b) = (snap(a), snap(b));
        let (mut sum, mut y) = (0.0, base);
        for (layer, v) in layers_at(track, p).into_iter().enumerate() {
            let Some(v) = v.filter(|v| *v > 0.0) else {
                continue;
            };
            sum += v;
            let top = snap(base - scale.y(sum) * plot.h);
            g.rrect(
                rect(a, top, b - a, y - top),
                0.0,
                Some(tone(layer, t)),
                None,
            );
            y = top;
        }
    }
    g.pop_clip();
}

/// For the tooltip and the screen reader: the parts at a time on the graph.
pub fn lines(m: &Monitor, t: i64) -> Vec<(&'static str, String)> {
    let track = &m.power.track;
    if m.view.measure != Measure::Power || track.old {
        return Vec::new();
    }
    let Some(p) = point_at(&track.pts[0], track.step, t) else {
        return Vec::new();
    };
    let all = layers_at(track, p).into_iter().enumerate();
    all.filter_map(|(i, v)| Some((lang::get(LAYERS[i].0), watts(i, v?))))
        .collect()
}

/// The most lines that `lines` can give for this view.
pub fn lines_max(m: &Monitor) -> usize {
    if m.view.measure == Measure::Power {
        LAYERS.len()
    } else {
        0
    }
}

/// The details line of the Temp and Power tabs.
pub fn items(m: &Monitor) -> Vec<Item> {
    let item = |label: Cow<'static, str>, value: Option<String>, tone| Item {
        label,
        value: value.unwrap_or("\u{2013}".into()),
        room: "",
        tone,
    };
    let mut out = Vec::new();
    if m.view.measure == Measure::Power {
        let card = m.details.devices.iter().any(|d| d.kind == DEV_GPU);
        for (layer, (name, i)) in LAYERS.into_iter().enumerate() {
            let v = m.sys.v[i];
            // A PC without a graphics card has no line for one.
            if v.is_some() || i != S_E_GPU || card {
                let value = v.map(|v| watts(layer, v as f64));
                out.push(Item {
                    room: "~888 W",
                    ..item(lang::get(name).into(), value, Some(layer))
                });
            }
        }
        if let Some(dj) = m.power.today {
            let text = cost::kwh(dj);
            let text = if text.starts_with('<') {
                text
            } else {
                format!("~{text}")
            };
            out.push(item(t!("Today").into(), Some(text), None));
        }
        return out;
    }
    let cpu = m.sys.v[S_CPU_TEMP].map(fmt::temp);
    let state = match &*lock(&m.shared.cpu_temp) {
        _ if cpu.is_some() => None,
        _ if m.power.turning.is_some() => Some(t!("Turning on\u{2026}").to_string()),
        Driver::Working => Some(t!("Turning on\u{2026}").into()),
        Driver::Unsupported => Some(t!("This processor is not supported").into()),
        Driver::NoAnswer(why) => Some(why.clone()),
        Driver::Ready { .. } => Some("\u{2013}".into()),
        Driver::Off | Driver::NotInstalled => lock(&m.power.failed).clone(),
    };
    if let Some(value) = cpu.or(state) {
        out.push(item("CPU".into(), Some(value), None));
    }
    for &(id, temp) in &m.power.temps {
        let name = m.details.devices.iter().find(|d| d.id == id);
        let name = name.map_or(t!("Sensor").into(), |d| d.name.clone());
        out.push(item(name.into(), Some(fmt::temp(temp)), None));
    }
    out
}

/// ID, which is the action too, and text of the button before that line. That of the Power tab is
/// its main control, beside the headline.
pub fn button(m: &Monitor) -> Option<(u32, &'static str)> {
    match m.view.measure {
        Measure::Power => Some((COST, t!("Cost"))),
        Measure::Temp => {
            let off = matches!(
                *lock(&m.shared.cpu_temp),
                Driver::Off | Driver::NotInstalled | Driver::NoAnswer(_)
            );
            let can = off && m.power.turning.is_none() && m.sys.v[S_CPU_TEMP].is_none();
            can.then_some((TURN_ON, t!("Turn on CPU temperature")))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::*;
    use crate::ui::monitor::tests::*;
    use crate::ui::theme::{resolve, Accent, Mode};

    /// With the watts of CPU, GPU, parts and loss, in 0.1 W.
    fn powered(t: i64, parts: [Option<u64>; 4]) -> Row {
        let mut r = row(t, 1000);
        for ((_, i), v) in LAYERS.into_iter().zip(parts) {
            r.sys.v[i] = v;
        }
        r
    }

    fn label(items: &[Item]) -> Vec<String> {
        let text = |i: &Item| format!("{} {}", i.label, i.value);
        items.iter().map(text).collect()
    }

    #[test]
    fn layers_add_up_to_the_line() {
        let rows = (0..20).map(|i| {
            powered(
                T0 + i,
                [Some(800 + i as u64), Some(2100), Some(310), Some(36)],
            )
        });
        let mut m = Monitor::new(shared(rows));
        open(&mut m, Measure::Power);
        let data: Vec<Pt> = m.points().iter().filter(|p| p.n > 0).copied().collect();
        assert_eq!(data.len(), 20);
        for p in data {
            let own = point_at(&m.power.track.pts[0], 1, p.t).unwrap();
            let sum: f64 = layers_at(&m.power.track, own).into_iter().flatten().sum();
            assert_eq!(sum, p.avg, "at {}", p.t - T0);
        }
        assert_eq!(
            lines(&m, T0 + 4),
            [
                ("CPU", "80.4 W".to_string()),
                ("GPU", "210 W".into()),
                ("Other parts", "~31.0 W".into()),
                ("Power supply", "~3.6 W".into()),
            ]
        );
        assert_eq!(
            label(&items(&m)),
            [
                "CPU 81.9 W",
                "GPU 210 W",
                "Other parts ~31.0 W",
                "Power supply ~3.6 W"
            ]
        );
        // On another tab nothing is kept and nothing is said.
        open(&mut m, Measure::Cpu);
        assert!(lines(&m, T0 + 4).is_empty() && m.power.track.pts[0].is_empty());
    }

    #[test]
    fn unknown_watts_are_not_zero() {
        let rows = (0..5).map(|i| powered(T0 + i, [Some(800), None, Some(0), Some(36)]));
        let mut m = Monitor::new(shared(rows));
        open(&mut m, Measure::Power);
        // There is a graphics card, so its line stays and says that it is not known.
        assert_eq!(
            label(&items(&m)),
            [
                "CPU 80.0 W",
                "GPU \u{2013}",
                "Other parts ~0.0 W",
                "Power supply ~3.6 W"
            ]
        );
        let said = lines(&m, T0 + 2);
        assert_eq!(said.len(), 3, "{said:?}");
        assert!(said.iter().all(|l| l.0 != "GPU"));
        // No reading at all: no point and no parts.
        tick(&mut m, powered(T0 + 5, [None; 4]));
        assert!(lines(&m, T0 + 5).is_empty());
        assert_eq!(items(&m)[0].value, "\u{2013}");
        // Nothing recorded today is no "0 kWh".
        m.power.asked_today = Some(7);
        assert!(on_reply(&mut m, 7, Reply::Costs(split::Costs::default())));
        assert!(items(&m).iter().all(|i| i.label != "Today"));
        m.power.asked_today = Some(8);
        let costs = split::Costs {
            total: 36_000_000 * 19 / 10,
            secs: 60,
            ..Default::default()
        };
        on_reply(&mut m, 8, Reply::Costs(costs));
        assert_eq!(label(&items(&m)).last().unwrap(), "Today ~1.90 kWh");
    }

    #[test]
    fn history_comes_from_the_database() {
        let rows = (0..10).map(|i| powered(T0 + i, [Some(500), Some(1000), Some(300), Some(40)]));
        let mut m = Monitor::new(shared(rows));
        open(&mut m, Measure::Power);
        m.power.track.asked = Some((5, Level::M1));
        let old = split::PowerPt {
            t: T0 - 120,
            n: 60,
            cpu: 84.0,
            gpu: None,
            est: 31.0,
            loss: 12.0,
        };
        assert!(on_reply(&mut m, 5, Reply::Power(vec![old])));
        let track = &m.power.track;
        assert_eq!((track.step, track.pts[0][0].avg), (60, 840.0));
        assert!(track.pts[1].iter().all(|p| p.t >= T0), "no GPU then");
        // An answer that comes too late is not used.
        assert!(!on_reply(&mut m, 5, Reply::Power(Vec::new())));
        assert_eq!(m.power.track.pts[0][0].avg, 840.0);
        // The database fails: what the ring has.
        m.power.track.asked = Some((6, Level::M1));
        assert!(on_reply(&mut m, 6, Reply::Failed));
        assert!(m.power.track.pts[0].iter().all(|p| p.t >= T0));
    }

    #[test]
    fn buttons() {
        let one = powered(T0, [Some(500), None, Some(300), Some(40)]);
        let mut m = Monitor::new(shared([one]));
        open(&mut m, Measure::Power);
        assert_eq!(button(&m), Some((COST, "Cost")));
        m.on_event(&Event::Action(COST));
        assert_eq!(take(&mut m.commands), [Cmd::Open(Panel::Cost)]);

        // A disk has a temperature and the CPU has none: the tab opens with the disk.
        let mut warm = row(T0, 100);
        let (_, mut devs) = pack::decode(&warm.dev).unwrap();
        devs[1].v[D_TEMP] = 385;
        devs[1].mask |= 1 << D_TEMP;
        warm.dev = pack::encode(&devs, true);
        let mut m = Monitor::new(shared([warm.clone()]));
        open(&mut m, Measure::Temp);
        assert_eq!(m.view.device, Some(2));
        assert_eq!(
            label(&items(&m)),
            [format!("WDC WD80EFAX {}", fmt::temp(385))]
        );
        assert_eq!(button(&m), Some((TURN_ON, "Turn on CPU temperature")));
        // It only asks. The answer "Turn on" installs a driver, so no test gives it.
        m.on_event(&Event::Action(TURN_ON));
        let asked = take(&mut m.commands);
        assert!(matches!(&asked[..], [Cmd::Ask(d)] if d.tag == INSTALL && d.buttons.len() == 2));
        m.on_event(&Event::Answer {
            tag: INSTALL,
            button: 0,
            checked: false,
        });
        assert!(m.power.turning.is_none());
        // Why it did not work is said, and the button stays.
        *lock(&m.power.failed) = Some("Windows refused the driver".into());
        assert_eq!(label(&items(&m))[0], "CPU Windows refused the driver");
        *lock(&m.shared.cpu_temp) = Driver::Unsupported;
        assert_eq!(button(&m), None);
        assert_eq!(label(&items(&m))[0], "CPU This processor is not supported");
        // With a temperature of the CPU there is nothing to turn on.
        *lock(&m.shared.cpu_temp) = Driver::Off;
        warm.t += 1;
        warm.sys.v[S_CPU_TEMP] = Some(520);
        tick(&mut m, warm);
        assert_eq!(button(&m), None);
        assert_eq!(label(&items(&m))[0], format!("CPU {}", fmt::temp(520)));
    }

    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn power_visual() {
        let light = resolve(Mode::Light, Accent::Teal);
        let dark = resolve(Mode::Dark, Accent::Teal);
        let rows = |gpu: bool| {
            let mut rows = busy_rows(300);
            for r in &mut rows {
                let cpu = r.sys.v[S_CPU].unwrap();
                let v = &mut r.sys.v;
                let card = 250 + v[S_GPU].unwrap() * 3 / 4;
                v[S_E_GPU] = gpu.then_some(card);
                v[S_E_EST] = Some(310);
                let dc = v[S_E_CPU].unwrap() + v[S_E_GPU].unwrap_or(0) + 310;
                v[S_E_LOSS] = Some(dc / 9);
                let (_, mut devs) = pack::decode(&r.dev).unwrap();
                for (e, temp) in devs.iter_mut().zip([410, 365, 480 + cpu / 60]) {
                    e.v[D_TEMP] = temp;
                    e.mask |= 1 << D_TEMP;
                }
                r.dev = pack::encode(&devs, true);
            }
            rows
        };
        let on = |measure: Measure, gpu: bool| {
            let mut m = Monitor::new(shared(rows(gpu)));
            open(&mut m, measure);
            m.power.today = Some(36_000_000 * 19 / 10);
            m
        };
        for (t, name) in [
            (&light, "light"),
            (&dark, "dark"),
            (&contrast(), "contrast"),
        ] {
            for zoom in [100, 150] {
                let mut m = on(Measure::Power, true);
                picture(&format!("power-{name}-{zoom}"), &mut m, DEFAULT, zoom, t);
                let mut m = on(Measure::Temp, true);
                picture(&format!("temp-{name}-{zoom}"), &mut m, DEFAULT, zoom, t);
            }
        }
        let mut m = on(Measure::Power, true);
        picture("power-small", &mut m, SMALLEST, 100, &light);
        let at = plot_rect(m.layout.graph);
        m.on_event(&Event::MouseMove {
            x: at.x + at.w * 0.55,
            y: at.y + 40.0,
        });
        picture("power-hover", &mut m, SMALLEST, 100, &light);
        let mut m = on(Measure::Power, false);
        picture("power-no-gpu", &mut m, DEFAULT, 100, &dark);
        // The CPU temperature is off: only the parts, and the button.
        let mut cold = rows(true);
        for r in &mut cold {
            r.sys.v[S_CPU_TEMP] = None;
        }
        let mut m = Monitor::new(shared(cold));
        open(&mut m, Measure::Temp);
        picture("temp-off", &mut m, DEFAULT, 100, &light);
        picture("temp-off-small", &mut m, SMALLEST, 100, &dark);
    }
}
