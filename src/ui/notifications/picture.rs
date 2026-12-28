//! The small picture of a value over time in an open alert, with what is usual for it.

use crate::alerts::{Alert, Cause};
use crate::db::Db;
use crate::model::{Level, Measure, A_CPU, A_DISK_W, A_MEM, A_NET_TX};
use crate::pack;
use crate::recorder::{DeviceInfo, DEV_DISK, DEV_GPU};
use crate::ui::fmt;
use crate::ui::gfx::{Align, Gfx, Rect};
use crate::ui::graph::{self, Pt, Scale};
use crate::ui::kit::{faded, font, rect};
use crate::ui::parts::{NAME, SMALL};
use crate::ui::theme::Theme;
use crate::ui::widgets::{Role, Ui, Widget};

pub(super) const H: f32 = 124.0;
/// Between the caption and the times.
const PLOT_H: f32 = 72.0;
/// For the names of the two values, at the right.
const NAMES_W: f32 = 116.0;
/// Most points, and seconds of one row of the history they come from.
const POINTS: u32 = 96;
const STEP: i64 = 60;

/// What the value of an alert is measured in, if it has a picture.
pub(super) fn measure(cause: Cause) -> Option<Measure> {
    match cause {
        Cause::Cpu => Some(Measure::Cpu),
        Cause::Memory => Some(Measure::Mem),
        Cause::Disk => Some(Measure::Disk),
        Cause::Upload => Some(Measure::Net),
        Cause::Hot => Some(Measure::Temp),
        _ => None,
    }
}

/// A value in the unit of its cause, as text.
fn text(measure: Measure, v: u64) -> String {
    match measure {
        Measure::Mem => fmt::bytes(v.saturating_mul(1024)),
        Measure::Disk | Measure::Net => fmt::rate(v.saturating_mul(1024)),
        Measure::Temp => fmt::temp(v),
        _ => fmt::pct(v),
    }
}

#[derive(Clone, PartialEq, Debug)]
pub(in crate::ui) struct Picture {
    measure: Measure,
    /// In the unit of the cause, like `usual`. `None` until the history has answered.
    pts: Option<Vec<Pt>>,
    /// Seconds from one point to the next.
    step: i64,
    value: Option<u64>,
    usual: Option<u64>,
    live: bool,
    /// Of the first point and of the last.
    times: (String, String),
}

/// From when to when: from well before it began until a while after it was seen last.
fn range(a: &Alert, now: i64) -> (i64, i64) {
    let before = (a.last - a.first).clamp(3 * 3600, 3 * 86_400);
    let to = if a.live { now } else { a.last + 1800 };
    (a.first - before, to.min(now).max(a.first + STEP))
}

/// The points for `alert` from the history. Runs on the writer thread.
pub(super) fn read(
    db: &Db,
    a: &Alert,
    now: i64,
    devices: &[DeviceInfo],
) -> rusqlite::Result<Vec<Pt>> {
    let (from, to) = range(a, now);
    if a.cause == Cause::Hot {
        let device = devices.iter().find(|d| a.name.contains(&d.name));
        // The name of a disk or card, else it is the CPU.
        let device = device
            .filter(|d| [DEV_DISK, DEV_GPU].contains(&d.kind))
            .map(|d| d.id);
        return db.graph(Level::M1, from, to, POINTS, Measure::Temp, device);
    }
    let Some(app) = a.app else {
        return Ok(Vec::new());
    };
    let rows = db.rows(Level::M1, from, to, POINTS)?;
    let point = |row: crate::model::Row| {
        let (_, apps) = pack::decode(&row.apps).ok()?;
        // An app that is not in a row did not run.
        let e = apps.iter().find(|e| e.id == app);
        let v = |field: usize| e.map_or(0, |e| e.v[field]);
        let each = |sum: u64| sum / u64::from(row.sys.n.max(1)) / 1024;
        let v = match a.cause {
            Cause::Memory => v(A_MEM),
            Cause::Disk => each(v(A_DISK_W)),
            Cause::Upload => each(v(A_NET_TX)),
            _ => v(A_CPU),
        } as f64;
        Some(Pt {
            t: row.t,
            avg: v,
            peak: v,
            n: row.sys.n,
        })
    };
    Ok(rows.into_iter().filter_map(point).collect())
}

impl Picture {
    /// `pts`: `None` while they are being read. There is no picture without points.
    pub fn of(a: &Alert, pts: Option<&[Pt]>, now: i64) -> Option<Picture> {
        let measure = measure(a.cause)?;
        if pts.is_some_and(|p| p.iter().filter(|p| p.n > 0).count() < 3) {
            return None;
        }
        let (from, to) = pts
            .and_then(|p| graph::time_range(p, STEP))
            .unwrap_or(range(a, now));
        let end = match a.live {
            true => t!("Now").into(),
            false => fmt::axis_time(to, to - from),
        };
        Some(Picture {
            measure,
            pts: pts.map(<[Pt]>::to_vec),
            step: ((to - from) / i64::from(POINTS)).max(STEP),
            value: a.value,
            usual: a.usual,
            live: a.live,
            times: (fmt::axis_time(from, to - from), end),
        })
    }

    fn caption(&self) -> &'static str {
        match self.measure {
            Measure::Mem => t!("Memory"),
            Measure::Disk => t!("Written to disk"),
            Measure::Net => t!("Sent to the network"),
            Measure::Temp => t!("Temperature"),
            _ => t!("Processor"),
        }
    }

    /// The words at the line of `usual`.
    fn usually(&self, v: u64) -> String {
        let v = text(self.measure, v);
        match self.measure {
            // What it is compared with is no habit.
            Measure::Temp => tf!("Limit {value}", value = v),
            // As it was before it began to grow.
            Measure::Mem => tf!("Before {value}", value = v),
            // The most there was in 14 days.
            _ => tf!("Usually up to {value}", value = v),
        }
    }

    fn spoken(&self) -> String {
        let name = self.caption();
        let mut all = match self.value.map(|v| text(self.measure, v)) {
            Some(v) if self.live => tf!("{name}, now {value}", name = name, value = v),
            Some(v) => tf!("{name}, at most {value}", name = name, value = v),
            None => name.into(),
        };
        if let Some(v) = self.usual {
            all = format!("{all}. {}", self.usually(v));
        }
        let times = tf!(
            "From {start} to {end}",
            start = self.times.0,
            end = super::alert::lower(&self.times.1)
        );
        format!("{all}. {times}")
    }

    pub fn draw(&self, g: &mut Gfx, ui: &mut Ui, id: u32, r: Rect, t: &Theme) {
        ui.add(Widget::new(id, Role::Text, r, self.spoken()));
        let line = rect(r.x, r.y, r.w, 20.0);
        g.text(self.caption(), line, SMALL, t.text_secondary, Align::Left);
        let usually = self.usual.map(|v| self.usually(v));
        let usually_w = usually.map_or(0.0, |s| g.text_width(&s, font(12, 400)).ceil() + 13.0);
        let names_w = NAMES_W.max(usually_w).min(r.w / 2.0);
        let plot = rect(r.x, r.y + 24.0, (r.w - names_w).max(40.0), PLOT_H);
        let Some(pts) = &self.pts else {
            let at = rect(plot.x, plot.y, plot.w, plot.h);
            g.text(
                t!("Reading\u{2026}"),
                at,
                SMALL,
                t.text_secondary,
                Align::Center,
            );
            return;
        };
        let most = pts.iter().map(|p| p.avg).fold(0.0, f64::max);
        let usual = self.usual.map(|v| v as f64);
        let scale = Scale {
            kb: None,
            top: (most.max(usual.unwrap_or(0.0)) * 1.1).max(1.0),
            mid: None,
        };
        let y = |v: f64| plot.y + plot.h - scale.y(v) * plot.h;
        if let Some(v) = usual {
            // What is usual is a ground of its own, so that all above it stands out.
            let band = rect(plot.x, y(v), plot.w, plot.y + plot.h - y(v));
            g.rrect(band, 0.0, Some(faded(t.text, 0.07)), None);
            g.line(
                (plot.x, y(v)),
                (plot.x + plot.w, y(v)),
                t.text_secondary,
                1.0,
                true,
            );
        }
        let critical = usual.filter(|_| self.measure == Measure::Temp);
        graph::draw_small(g, plot, pts, &scale, critical, self.step, t);

        // Both values are named where their line ends, and never one over the other.
        let last = pts.iter().rev().find(|p| p.n > 0).map_or(0.0, |p| p.avg);
        let value = self.value.map(|v| (v, if self.live { last } else { most }));
        let mut top =
            value.map(|(_, at)| (y(at) - 10.0).clamp(plot.y - 6.0, plot.y + plot.h - 14.0));
        let mut low = usual.map(|v| (y(v) - 10.0).clamp(plot.y - 6.0, plot.y + plot.h - 14.0));
        if let (Some(a), Some(b)) = (&mut top, &mut low) {
            if (*a - *b).abs() < 18.0 {
                let mid = ((*a + *b) / 2.0).clamp(plot.y + 3.0, plot.y + plot.h - 23.0);
                (*a, *b) = (mid - 9.0, mid + 9.0);
            }
        }
        let x = plot.x + plot.w + 12.0;
        let w = (r.x + r.w - x).max(0.0);
        if let (Some((v, _)), Some(y)) = (value, top) {
            let v = text(self.measure, v);
            g.text(&v, rect(x, y, w, 20.0), NAME, t.text, Align::Left);
        }
        if let (Some(v), Some(y)) = (self.usual, low) {
            let v = self.usually(v);
            g.text(
                &v,
                rect(x, y, w, 20.0),
                font(12, 400),
                t.text_secondary,
                Align::Left,
            );
        }
        let line = rect(plot.x, plot.y + plot.h + 4.0, plot.w, 18.0);
        let small = font(12, 400);
        g.text(&self.times.0, line, small, t.text_secondary, Align::Left);
        g.text(&self.times.1, line, small, t.text_secondary, Align::Right);
    }
}
