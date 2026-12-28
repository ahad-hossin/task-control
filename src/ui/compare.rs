//! The period before, as a thin line behind the graph. A part of Monitor.
//!
//! It is as long as the time on the graph and lies directly before it; from a day on it is moved by
//! whole days, so that the hours of the day match. Each of its moments is drawn where that moment
//! plus the move is on the axis of the graph. What would lie in a break of the axis is left out.

use std::sync::mpsc::{channel, Receiver};

use crate::db::pick_level;
use crate::model::{Measure, S_MEM_TOTAL};
use crate::recorder::{DbJob, Reply};
use crate::ui::axis::Axis;
use crate::ui::gfx::{Gfx, Rect};
use crate::ui::graph::{self, Pt, Scale};
use crate::ui::kit::faded;
use crate::ui::monitor::{Item, Monitor, Part, View};
use crate::ui::theme::Theme;
use crate::ui::widgets::{high_contrast_theme, Event, MenuItem};
use crate::ui::{fmt, list, timebar};

/// The action of the line in the menu "More".
pub const MENU: u32 = crate::ui::monitor::TIMEBAR_IDS.start + 0xF000;
/// Width of a dash and of the space after it, where the line is dashed.
const DASH: f32 = 4.0;
const DAY: i64 = 86_400;
/// Seconds asked beyond what is shown, so that a live view asks once a minute.
const AHEAD: i64 = 60;

/// What the line is of. `shift` is how far it is moved.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Of {
    measure: Measure,
    device: Option<u32>,
    shift: i64,
}

struct Have {
    of: Of,
    /// The times that were asked for.
    from: i64,
    to: i64,
    /// In the unit of the graph.
    pts: Vec<Pt>,
    /// Seconds per row. 0: there was no answer.
    step: i64,
}

#[derive(Default)]
pub struct State {
    /// Not stored: off after a start.
    on: bool,
    have: Option<Have>,
    /// Request ID, what for, and where the seconds per row come.
    asked: Option<(u64, Have, Receiver<i64>)>,
}

/// There is a graph, and the time on it has a time before it.
fn offered(m: &Monitor) -> bool {
    !timebar::all_time(m) && !list::table::folded(m) && !m.per_core()
}

fn move_by(len: i64) -> i64 {
    if len < DAY {
        len
    } else {
        len.saturating_add(DAY - 1) / DAY * DAY
    }
}

/// What the graph calls for: the line, and the times it covers.
fn wanted(m: &Monitor) -> Option<(Of, i64, i64)> {
    if !m.compare.on || !offered(m) {
        return None;
    }
    let (from, to) = m.visible();
    let shift = move_by(to.saturating_sub(from));
    let of = Of {
        measure: m.view.measure,
        device: m.view.device,
        shift,
    };
    Some((of, from.saturating_sub(shift), to.saturating_sub(shift)))
}

/// One question at a time, and only for what the last answer does not cover.
fn ask(m: &mut Monitor) {
    let Some((of, from, to)) = wanted(m) else {
        return;
    };
    let have = m.compare.have.as_ref();
    let covered = have.is_some_and(|h| h.of == of && h.from <= from && h.to >= to);
    if covered || m.compare.asked.is_some() {
        return;
    }
    let width = graph::plot_rect(m.layout.graph).w.max(1.0);
    let until = to.saturating_add(AHEAD);
    let shown = (to - from).max(1) as f64;
    let buckets = (f64::from(width) * (until - from) as f64 / shown).ceil() as u32;
    let (tx, rx) = channel();
    let job: DbJob = Box::new(move |db| {
        let oldest = db.bounds()?.map(|b| b.map(|b| b.0));
        let level = pick_level(from, until, oldest);
        let _ = tx.send(level.secs());
        // The step that `from` lies in began before it.
        let from = from - from.rem_euclid(level.secs());
        let pts = db.graph(level, from, until, buckets, of.measure, of.device)?;
        Ok(Reply::Graph(pts))
    });
    let want = Have {
        of,
        from,
        to: until,
        pts: Vec::new(),
        step: 0,
    };
    let id = m.ask_db(Part::Compare, job);
    m.compare.asked = id.map(|id| (id, want, rx));
}

/// The history is not what it was.
pub fn forget(m: &mut Monitor) {
    (m.compare.have, m.compare.asked) = (None, None);
}

pub fn view_changed(m: &mut Monitor, _old: &View) {
    ask(m);
}

pub fn on_event(m: &mut Monitor, ev: &Event) -> bool {
    match *ev {
        Event::Action(MENU) => {
            m.compare.on = !m.compare.on;
            forget(m);
            ask(m);
            true
        }
        Event::Tick => {
            ask(m);
            false
        }
        _ => false,
    }
}

pub fn on_reply(m: &mut Monitor, id: u64, reply: Reply) -> bool {
    let Some((_, mut have, step)) = m.compare.asked.take_if(|a| a.0 == id) else {
        return false;
    };
    // Its unit is that of the tab it was asked for.
    if have.of.measure == m.view.measure {
        if let Reply::Graph(pts) = reply {
            have.pts = m.in_unit(pts);
            have.step = step.try_recv().unwrap_or(1);
        }
        // Without an answer it is asked again when the graph has moved on.
        m.compare.have = Some(have);
    }
    ask(m);
    true
}

/// What can be drawn now.
fn shown(m: &Monitor) -> Option<&Have> {
    let (of, ..) = wanted(m)?;
    let have = m.compare.have.as_ref()?;
    (have.of == of && have.step > 0 && !m.timebar.waiting()).then_some(have)
}

/// The line in times of the graph: stretches without a gap, each of them `(from, to, value)`.
fn runs(have: &Have, axis: &Axis) -> Vec<Vec<(i64, i64, f64)>> {
    let (first, last) = axis.range();
    let end = |p: &Pt| p.t.saturating_add(i64::from(p.n).max(have.step));
    let mut out: Vec<Vec<(i64, i64, f64)>> = Vec::new();
    let mut data = have.pts.iter().filter(|p| p.n > 0).peekable();
    while let Some(p) = data.next() {
        // As on the graph: a value holds until the next, unless a gap comes first.
        let until = match data.peek() {
            Some(next) if next.t.saturating_sub(end(p)) <= have.step => next.t,
            _ => end(p),
        };
        let mut from = p.t.saturating_add(have.of.shift).max(first);
        let to = until.saturating_add(have.of.shift).min(last);
        // Cut out what the axis has no room for.
        let breaks = axis.breaks().chain([(to, to)]);
        for (a, b) in breaks {
            let stop = a.min(to);
            if stop > from {
                match out.last_mut() {
                    Some(run) if run.last().is_some_and(|s| s.1 >= from) => {
                        run.push((from, stop, p.avg));
                    }
                    _ => out.push(vec![(from, stop, p.avg)]),
                }
            }
            from = from.max(b);
        }
    }
    out
}

/// Net has two lines already, and this one would be the sum of both: there it is only told.
fn drawn(m: &Monitor) -> Option<&Have> {
    shown(m).filter(|have| have.of.measure != Measure::Net)
}

/// The scale that fits both lines.
pub fn scale(m: &Monitor, scale: Scale) -> Scale {
    let Some(have) = drawn(m) else {
        return scale;
    };
    let mut pts = m.points().to_vec();
    let before = runs(have, &m.axis()).into_iter().flatten();
    pts.extend(before.map(|(t, _, v)| Pt {
        t,
        avg: v,
        peak: v,
        n: 1,
    }));
    m.scale(&pts, have.of.measure)
}

/// Drawn before the graph, so that it lies behind it.
pub fn draw(m: &Monitor, g: &mut Gfx, r: Rect, scale: &Scale, t: &Theme) {
    let Some(have) = drawn(m) else {
        return;
    };
    let plot = graph::plot_rect(r);
    let axis = m.axis();
    let x = |t: i64| plot.x + (axis.x(t) as f32).clamp(0.0, plot.w);
    let contrast = high_contrast_theme(t);
    // Paler than the line of now. High contrast has no pale: dashes there, as its colors may be close.
    let color = if contrast {
        t.text
    } else {
        faded(t.text_secondary, 0.65)
    };
    g.push_clip(r);
    for run in runs(have, &axis) {
        let line: Vec<(f32, f32)> = run
            .iter()
            .flat_map(|&(a, b, v)| {
                let y = plot.y + plot.h - scale.y(v) * plot.h;
                [(x(a), y), (x(b), y)]
            })
            .collect();
        if contrast {
            for pair in line.windows(2) {
                for (from, to) in dashes(pair[0], pair[1]) {
                    g.line(from, to, color, 1.0, false);
                }
            }
        } else {
            let stops = [(0.0, color), (1.0, color)];
            g.gradient_line(&line, &stops, plot.y, plot.y + plot.h, 1.0);
        }
    }
    g.pop_clip();
}

/// The parts of a segment that are drawn. They go by the place across, not by the segment: most
/// segments are far shorter than a dash.
fn dashes(a: (f32, f32), b: (f32, f32)) -> Vec<((f32, f32), (f32, f32))> {
    let on = |x: f32| (x / DASH).floor() as i32 % 2 == 0;
    if b.0 - a.0 < 0.01 {
        return if on(a.0) { vec![(a, b)] } else { Vec::new() };
    }
    let at = |x: f32| (x, a.1 + (b.1 - a.1) * (x - a.0) / (b.0 - a.0));
    let mut out = Vec::new();
    let mut x = a.0;
    while x < b.0 {
        let next = (((x / DASH).floor() + 1.0) * DASH).min(b.0);
        if on(x) {
            out.push((at(x), at(next)));
        }
        x = next;
    }
    out
}

/// Seconds that both have, and the average of each over them; and the seconds of the graph.
fn both(now: &[Pt], step: i64, before: &[(i64, i64, f64)]) -> (i64, f64, f64, i64) {
    let (mut secs, mut a, mut b, mut all) = (0, 0.0, 0.0, 0);
    let mut data = now.iter().filter(|p| p.n > 0).peekable();
    while let Some(p) = data.next() {
        let mut end = p.t.saturating_add(i64::from(p.n).max(step));
        if let Some(next) = data.peek() {
            end = end.min(next.t);
        }
        all += (end - p.t).max(0);
        let at = before.partition_point(|s| s.1 <= p.t);
        for s in before[at..].iter().take_while(|s| s.0 < end) {
            let over = s.1.min(end) - s.0.max(p.t);
            if over > 0 {
                secs += over;
                a += p.avg * over as f64;
                b += s.2 * over as f64;
            }
        }
    }
    let n = secs.max(1) as f64;
    (secs, a / n, b / n, all)
}

fn period(len: i64) -> &'static str {
    match len {
        300 => t!("the 5 minutes before"),
        3600 => t!("the hour before"),
        10_800 => t!("the 3 hours before"),
        DAY => t!("the day before"),
        259_200 => t!("the 3 days before"),
        2_592_000 => t!("the 30 days before"),
        31_536_000 => t!("the year before"),
        _ => t!("the time before"),
    }
}

/// The graph now against the line, in words. `kb`: the installed memory, of which the memory is a
/// share.
fn words(measure: Measure, now: f64, before: f64, kb: Option<u64>) -> String {
    let same = t!("now about the same").to_string();
    let more = now > before;
    let diff = (now - before).abs();
    match measure {
        // A share of the memory, told as a size; under 0.05 GB is nothing.
        Measure::Mem => match kb {
            Some(kb) if diff / 10_000.0 * kb as f64 >= 52_429.0 => {
                let size = graph::size_text(diff, kb);
                match more {
                    true => tf!("now {size} more", size = size),
                    false => tf!("now {size} less", size = size),
                }
            }
            _ => same,
        },
        // A share of degrees says nothing.
        Measure::Temp => {
            let t = |v: f64| fmt::temp(v.round() as u64);
            tf!("then {then}, now {now}", then = t(before), now = t(now))
        }
        _ if before > 0.0 => match (diff / before * 100.0).round() {
            p if p < 1.0 => same,
            p => {
                let p = fmt::decimal(p, 0);
                match more {
                    true => tf!("now {p}% more", p = p),
                    false => tf!("now {p}% less", p = p),
                }
            }
        },
        _ if now > 0.0 => t!("now more").into(),
        _ => same,
    }
}

/// The fact: which line is the period before, and how now compares with it.
pub fn item(m: &Monitor, contrast: bool) -> Option<Item> {
    let have = shown(m)?;
    let (from, to) = m.visible();
    let before: Vec<_> = runs(have, &m.axis()).into_iter().flatten().collect();
    let (secs, now, then, all) = both(m.points(), m.step(), &before);
    let value = if secs == 0 || secs < all / 10 {
        t!("not enough recorded").into()
    } else {
        words(have.of.measure, now, then, m.sys.v[S_MEM_TOTAL])
    };
    // In high contrast the line is dashed and in the color of the text.
    let line = match contrast {
        _ if drawn(m).is_none() => t!("Compared with"),
        true => t!("Dashed line:"),
        false => t!("Gray line:"),
    };
    Some(Item {
        label: format!("{line} {}", period(to - from)).into(),
        value,
        room: "",
        tone: None,
    })
}

/// The line "Compare with the time before" of the menu "More".
pub fn menu_item(m: &Monitor) -> Option<MenuItem> {
    let item = MenuItem::new(t!("Compare with the time before"), MENU);
    offered(m).then(|| item.checked(m.compare.on))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recorder::{lock, Shared};
    use crate::ui::timebar::Range;

    const HOUR: i64 = 3600;
    const T0: i64 = 1_800_000_000;

    fn pt(t: i64, n: u32, avg: f64) -> Pt {
        Pt {
            t,
            avg,
            peak: avg,
            n,
        }
    }

    fn have(shift: i64, pts: Vec<Pt>) -> Have {
        Have {
            of: Of {
                measure: Measure::Cpu,
                device: None,
                shift,
            },
            from: 0,
            to: 0,
            pts,
            step: 60,
        }
    }

    #[test]
    fn the_time_before_is_moved_by_whole_days_from_a_day_on() {
        assert_eq!(move_by(300), 300);
        assert_eq!(move_by(DAY - 1), DAY - 1);
        assert_eq!(move_by(DAY), DAY);
        assert_eq!(move_by(DAY + 1), 2 * DAY);
        assert_eq!(move_by(365 * DAY), 365 * DAY);
    }

    #[test]
    fn what_lies_in_a_break_is_left_out_and_gaps_stay() {
        // Ten hours, of which the graph has the first and the last.
        let mut now: Vec<Pt> = (0..60).map(|i| pt(T0 + i * 60, 60, 1.0)).collect();
        now.extend((0..60).map(|i| pt(T0 + 9 * HOUR + i * 60, 60, 1.0)));
        let axis = Axis::of(&now, 60, 700.0).unwrap();
        let breaks: Vec<_> = axis.breaks().collect();
        assert_eq!(breaks, [(T0 + HOUR, T0 + 9 * HOUR)]);
        // The time before has a value all the way but for half an hour at its start.
        let day = 10 * HOUR;
        let before = (30..600).map(|i| pt(T0 - day + i * 60, 60, 2.0));
        let runs = runs(&have(day, before.collect()), &axis);
        let ends: Vec<_> = runs
            .iter()
            .map(|r| (r[0].0 - T0, r[r.len() - 1].1 - T0))
            .collect();
        assert_eq!(ends, [(HOUR / 2, HOUR), (9 * HOUR, 10 * HOUR)]);
        // A gap of the time before itself, and nothing outside of the axis.
        let before = [pt(T0 - day - HOUR, 60, 1.0), pt(T0 - day, 60, 1.0)];
        let mut all = before.to_vec();
        all.push(pt(T0 - day + 600, 60, 1.0));
        assert_eq!(super::runs(&have(day, all), &axis).len(), 2);
    }

    #[test]
    fn the_fact_compares_the_seconds_both_have() {
        let now = [pt(0, 0, 0.0), pt(0, 60, 10.0), pt(60, 60, 30.0)];
        // The first minute of now, and half of the second.
        let before = [(0, 60, 20.0), (90, 120, 50.0)];
        let (secs, a, b, all) = both(&now, 1, &before);
        assert_eq!((secs, all), (90, 120));
        assert!((a - (10.0 * 60.0 + 30.0 * 30.0) / 90.0).abs() < 1e-9);
        assert!((b - 30.0).abs() < 1e-9);
        let say = |m, a, b, kb| words(m, a, b, kb);
        assert_eq!(say(Measure::Cpu, 96.0, 100.0, None), "now 4% less");
        assert_eq!(say(Measure::Cpu, 150.0, 100.0, None), "now 50% more");
        assert_eq!(say(Measure::Net, 100.2, 100.0, None), "now about the same");
        assert_eq!(say(Measure::Disk, 5.0, 0.0, None), "now more");
        assert_eq!(say(Measure::Disk, 0.0, 0.0, None), "now about the same");
        // Memory in GB: 10 points of 32 GB.
        let kb = Some(32 << 20);
        assert_eq!(say(Measure::Mem, 6000.0, 5000.0, kb), "now 3.2 GB more");
        assert_eq!(say(Measure::Mem, 5001.0, 5000.0, kb), "now about the same");
        assert_eq!(
            say(Measure::Temp, 540.0, 510.0, None),
            "then 51 \u{b0}C, now 54 \u{b0}C"
        );
    }

    #[test]
    fn dashes_go_by_the_place_across() {
        // Many short segments make the same dashes as a long one.
        let drawn = |step: usize| {
            let at = |i: usize| (i as f32, 0.0);
            let all = (0..40)
                .step_by(step)
                .flat_map(|i| dashes(at(i), at(i + step)));
            all.map(|d| d.1 .0 - d.0 .0).sum::<f32>()
        };
        assert_eq!((drawn(1), drawn(40)), (20.0, 20.0));
        assert_eq!(dashes((1.0, 0.0), (1.0, 9.0)).len(), 1);
        assert_eq!(dashes((5.0, 0.0), (5.0, 9.0)).len(), 0);
    }

    #[test]
    fn the_line_is_asked_drawn_and_dropped() {
        let shared = Shared::new(None);
        let mut m = Monitor::new(shared.clone());
        let range = Range::Fixed(T0, T0 + HOUR);
        m.set_view(View { range, ..m.view });
        let off = menu_item(&m);
        assert!(off.is_some() && item(&m, false).is_none());
        assert!(on_event(&mut m, &Event::Action(MENU)));
        assert!(
            m.compare.on && m.compare.asked.is_none(),
            "no database here"
        );
        // As the database would answer.
        let (tx, rx) = channel();
        let (of, from, to) = wanted(&m).unwrap();
        assert_eq!((of.shift, from, to), (HOUR, T0 - HOUR, T0));
        let want = Have {
            of,
            from,
            to,
            pts: Vec::new(),
            step: 0,
        };
        m.compare.asked = Some((3, want, rx));
        tx.send(60).unwrap();
        let before = (0..60).map(|i| pt(from + i * 60, 60, 5000.0)).collect();
        assert!(on_reply(&mut m, 3, Reply::Graph(before)));
        let quiet = Scale {
            top: 1000.0,
            mid: None,
            kb: None,
        };
        assert_eq!(scale(&m, quiet).top, 5000.0, "both lines fit");
        assert_eq!(item(&m, false).unwrap().value, "not enough recorded");
        // Another length of time, and this line says nothing about it.
        let range = Range::Fixed(T0, T0 + 2 * HOUR);
        m.set_view(View { range, ..m.view });
        assert!(item(&m, false).is_none());
        on_event(&mut m, &Event::Action(MENU));
        assert!(!m.compare.on && m.compare.have.is_none());
        assert!(lock(&shared.replies).is_empty());
    }

    /// A made-up value of a PC that is on from 8 to 23 o'clock, with a busy hour now and then.
    fn made_up(t: i64, top: f64, shift: f64) -> Option<f64> {
        let hour = (t.rem_euclid(DAY)) as f64 / 3600.0;
        if !(8.0..23.0).contains(&hour) {
            return None;
        }
        let x = t as f64 / 1900.0 + shift;
        let busy = if (13.0..14.5).contains(&hour) {
            0.35
        } else {
            0.0
        };
        let v = 0.25 + 0.12 * x.sin() + 0.08 * (x * 3.7).sin() + busy - shift * 0.02;
        Some((v * top).max(0.0))
    }

    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn compare_visual() {
        use crate::model::{Row, S_CPU, S_MEM, S_NET_RX, S_NET_TX};
        use crate::pack;
        use crate::ui::monitor::tests::{contrast, picture, DEFAULT, SMALLEST};
        use crate::ui::theme::{resolve, Accent, Mode};

        // Noon of a day in local terms is near enough.
        let now = T0 - T0.rem_euclid(DAY) + 17 * HOUR;
        let scene = |measure: Measure, len: i64| {
            let top = match measure {
                Measure::Net => 4_000_000.0,
                _ => 10_000.0,
            };
            let row = |t: i64| {
                let mut row = Row {
                    t,
                    apps: pack::encode(&[], true),
                    dev: pack::encode(&[], true),
                    ..Row::default()
                };
                row.sys.n = 1;
                let v = made_up(t, top, 0.0).unwrap_or(0.0) as u64;
                row.sys.v[S_CPU] = Some(v);
                row.sys.v[S_MEM] = Some((32 << 20) * (v + 2000) / 10_000);
                row.sys.v[S_MEM_TOTAL] = Some(32 << 20);
                row.sys.v[S_NET_RX] = Some(v);
                row.sys.v[S_NET_TX] = Some(v / 8);
                row
            };
            let shared = Shared::new(None);
            lock(&shared.live).ring = (now - 300..now).map(row).collect();
            let mut m = Monitor::new(shared);
            m.set_view(View {
                measure,
                range: Range::Live(len),
                ..m.view
            });
            let step = if len > 3 * HOUR { 60 } else { 1 };
            let bucket = (len / 700).max(step);
            let points = |from: i64, shift: f64| -> Vec<Pt> {
                let all = (0..len / bucket).map(|i| from + i * bucket);
                all.filter_map(|t| {
                    let mut v = made_up(t, top, shift)?;
                    if measure == Measure::Mem {
                        v = (v + 2000.0) * f64::from(32 << 20) / 10_000.0;
                    }
                    Some(pt(t, bucket as u32, v))
                })
                .collect()
            };
            if len > 300 {
                m.set_points(points(now - len, 0.0), step);
            }
            m.compare.on = true;
            let (of, from, to) = wanted(&m).unwrap();
            let pts = m.in_unit(points(from, 1.3));
            m.compare.have = Some(Have {
                of,
                from,
                to: to + AHEAD,
                pts,
                step,
            });
            m
        };
        let themes = [
            ("light", resolve(Mode::Light, Accent::Teal)),
            ("dark", resolve(Mode::Dark, Accent::Teal)),
            ("contrast", contrast()),
        ];
        let all = [
            ("day", Measure::Cpu, DAY),
            ("memory", Measure::Mem, HOUR),
            ("net", Measure::Net, 300),
            ("month", Measure::Cpu, 3 * DAY),
        ];
        for (name, t) in &themes {
            for (what, measure, len) in all {
                let mut m = scene(measure, len);
                picture(&format!("compare-{what}-{name}"), &mut m, DEFAULT, 100, t);
            }
            let mut m = scene(Measure::Cpu, DAY);
            picture(&format!("compare-small-{name}"), &mut m, SMALLEST, 100, t);
            picture(&format!("compare-150-{name}"), &mut m, DEFAULT, 150, t);
            let mut m = scene(Measure::Mem, HOUR);
            picture(
                &format!("compare-small-memory-{name}"),
                &mut m,
                SMALLEST,
                100,
                t,
            );
            let mut m = scene(Measure::Cpu, DAY);
            picture(&format!("compare-menu-{name}"), &mut m, DEFAULT, 100, t);
            m.on_event(&Event::Action(crate::ui::monitor::TIMEBAR_IDS.start + 1));
            picture(&format!("compare-menu-{name}"), &mut m, DEFAULT, 100, t);
        }
    }
}
