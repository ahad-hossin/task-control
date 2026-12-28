//! The two lines of the Net tab: what was sent and what was received. P5.
//!
//! A part of the Monitor screen: how the parts work together is in `monitor.rs`. The points of the
//! graph are the sum of both, and stay what the time bar and the axis are about. Here is only which
//! part of each was sent: from the live ring where that is enough, and else from the database.

use std::mem::take;

use crate::lang;
use crate::model::{Level, Measure, Row, S_NET_RX, S_NET_TX};
use crate::recorder::Reply;
use crate::ui::fmt;
use crate::ui::gfx::{Gfx, Rect};
use crate::ui::graph::{self, plot_rect, Pt};
use crate::ui::kit::rect;
use crate::ui::monitor::{Monitor, Part, View};
use crate::ui::strip::Track;
use crate::ui::theme::{Color, Theme};
use crate::ui::timebar::{point_at, Range};

/// In the order of `split`.
pub const NAMES: [&str; 2] = [n!("Sent"), n!("Received")];

#[derive(Default)]
pub struct State {
    /// Bytes per second that were sent and received.
    track: Track<2>,
    /// What the headline said last. It stays while an answer is on its way.
    said: Option<[u64; 2]>,
}

fn values(row: &Row) -> [Option<f64>; 2] {
    [S_NET_TX, S_NET_RX].map(|i| row.sys.v[i].map(|v| v as f64))
}

fn restart(m: &mut Monitor) {
    let mut track = take(&mut m.ways.track);
    track.restart(m, values);
    m.ways.track = track;
}

/// `m.view` has changed from `old`.
pub fn view_changed(m: &mut Monitor, old: &View) {
    if m.view.measure != Measure::Net {
        // The picture before stays on the graph for as long as the next one is on its way.
        if !m.timebar.waiting() {
            m.ways = State::default();
        }
        return;
    }
    let same = old.measure == Measure::Net;
    if same && m.view.range == old.range {
        return;
    }
    if same && m.timebar.waiting() {
        (m.ways.track.asked, m.ways.track.old) = (None, true);
    } else {
        restart(m);
    }
}

/// The graph has got new points from the database.
pub fn points_changed(m: &mut Monitor, level: Level) {
    if m.view.measure != Measure::Net {
        return;
    }
    let parts = m.db_parts(level);
    let job =
        Box::new(move |db: &mut crate::db::Db| Ok(Reply::Ways(db.graph_ways(level, &parts)?)));
    match m.ask_db(Part::Ways, job) {
        Some(id) => m.ways.track.asked = Some((id, level)),
        None => restart(m),
    }
}

/// A new row. True when the screen must be redrawn.
pub fn tick(m: &mut Monitor) -> bool {
    if m.view.measure != Measure::Net {
        return false;
    }
    let mut track = take(&mut m.ways.track);
    let redraw = track.tick(m, values);
    m.ways.track = track;
    redraw
}

/// The answer to a request of this file. True when the screen must be redrawn.
pub fn on_reply(m: &mut Monitor, id: u64, reply: Reply) -> bool {
    let Some((_, level)) = m.ways.track.asked.filter(|q| q.0 == id) else {
        return false; // a later question has taken its place
    };
    let Reply::Ways(pts) = reply else {
        restart(m);
        return true;
    };
    let mut track = take(&mut m.ways.track);
    track.answer(m, pts, level, values);
    m.ways.track = track;
    true
}

/// The points `all` of the graph as two lists for the same times: sent, and received.
pub fn split(m: &Monitor, all: &[Pt]) -> [Vec<Pt>; 2] {
    let track = &m.ways.track;
    let sum = |pts: &[Pt]| pts.iter().map(|p| p.avg * f64::from(p.n)).sum::<f64>();
    let whole = [0, 1].map(|i| sum(&track.pts[i]));
    // For a moment, until the answer is there: nothing would jump by more than this is wrong.
    let guess = (track.asked.is_some() || track.old || m.timebar.waiting())
        .then(|| whole[0] / (whole[0] + whole[1]))
        .filter(|share| share.is_finite());
    let mut out = [Vec::with_capacity(all.len()), Vec::with_capacity(all.len())];
    for p in all {
        let own = [0, 1].map(|i| point_at(&track.pts[i], track.step, p.t));
        let (share, peaks) = match own {
            [Some(a), Some(b)] if a.avg + b.avg > 0.0 => {
                (Some(a.avg / (a.avg + b.avg)), [a.peak, b.peak])
            }
            [Some(_), Some(_)] => (Some(0.0), [0.0; 2]),
            _ => (guess, [0.0; 2]),
        };
        for (i, pts) in out.iter_mut().enumerate() {
            let part = share.map(|s| if i == 0 { s } else { 1.0 - s });
            let avg = p.avg * part.unwrap_or(0.0);
            pts.push(Pt {
                t: p.t,
                avg,
                peak: avg.max(peaks[i]),
                // Unknown is not zero.
                n: if part.is_some() { p.n } else { 0 },
            });
        }
    }
    out
}

/// What was sent and received at the moment or in the range of the headline, per second. `None`
/// where that is not known.
pub fn headline(m: &mut Monitor) -> Option<[u64; 2]> {
    if m.view.measure != Measure::Net {
        return None;
    }
    let round = |v: f64| v.round() as u64;
    let now = match (m.view.pinned, m.view.range) {
        (None, Range::Live(_)) => match values_now(m) {
            [Some(sent), Some(got)] => Some([sent, got]),
            _ => return None,
        },
        (pinned, _) => {
            let both = split(m, m.own_points());
            let each = both.map(|pts| match pinned {
                Some(t) => point_at(&pts, m.own_step(), t).map(|p| round(p.avg)),
                None => {
                    let n: u64 = pts.iter().map(|p| u64::from(p.n)).sum();
                    let sum: f64 = pts.iter().map(|p| p.avg * f64::from(p.n)).sum();
                    (n > 0).then(|| round(sum / n as f64))
                }
            });
            each[0].zip(each[1]).map(|(a, b)| [a, b])
        }
    };
    let waiting = m.timebar.waiting() || m.ways.track.asked.is_some();
    if now.is_some() || !waiting {
        m.ways.said = now;
    }
    m.ways.said
}

fn values_now(m: &Monitor) -> [Option<u64>; 2] {
    [S_NET_TX, S_NET_RX].map(|i| m.sys_now().v[i])
}

/// For the tooltip and the screen reader: both at a time on the graph.
pub fn lines(m: &Monitor, t: i64) -> Vec<(&'static str, String)> {
    if m.view.measure != Measure::Net || m.timebar.waiting() {
        return Vec::new();
    }
    let track = &m.ways.track;
    let at = |i: usize| point_at(&track.pts[i], track.step, t);
    let all = NAMES.into_iter().enumerate();
    all.filter_map(|(i, name)| Some((lang::get(name), fmt::rate(at(i)?.avg.round() as u64))))
        .collect()
}

/// The most lines that `lines` can give for this view.
pub fn lines_max(m: &Monitor) -> usize {
    match m.view.measure {
        Measure::Net => NAMES.len(),
        _ => 0,
    }
}

/// Color of one of `NAMES`: of its line, its arrow and its key.
pub fn tone(i: usize, t: &Theme) -> Color {
    match i {
        0 => graph::other(t),
        _ => t.accent,
    }
}

/// Draws both on one scale: what was received with a fill, and the line of what was sent over it.
/// `live`: a dot where each is now.
pub fn draw(m: &Monitor, g: &mut Gfx, r: Rect, all: &[Pt], step: i64, live: bool, t: &Theme) {
    let both = split(m, all);
    let scale = graph::scale(&both.concat(), Measure::Net);
    let [sent, got] = &both;
    graph::draw_plain(g, r, got, &scale, Measure::Net, step, t);
    graph::draw_second(g, r, sent, &scale, step, tone(0, t), t);
    let plot = plot_rect(r);
    for (i, pts) in both.iter().enumerate().rev() {
        let last = pts.iter().rev().find(|p| p.n > 0);
        if let Some(p) = last.filter(|_| live) {
            let y = plot.y + plot.h - scale.y(p.avg) * plot.h;
            let dot = rect(plot.x + plot.w - 2.5, y - 2.5, 5.0, 5.0);
            g.rrect(dot, 2.5, Some(tone(i, t)), None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::monitor::tests::*;

    /// A second in which `sent` and `got` bytes went out and came in.
    fn sent(t: i64, sent: Option<u64>, got: Option<u64>) -> Row {
        let mut r = row(t, 1000);
        (r.sys.v[S_NET_TX], r.sys.v[S_NET_RX]) = (sent, got);
        r
    }

    /// Three times as much goes out as comes in, and twice as much of both at `T0 + 50`.
    fn busy() -> Monitor {
        let much = |i: i64| if i == 50 { 2000 } else { 1000 };
        let rows = (0..100).map(|i| sent(T0 + i, Some(3 * much(i)), Some(much(i))));
        let mut m = Monitor::new(shared(rows));
        open(&mut m, Measure::Net);
        m
    }

    #[test]
    fn both_add_up_to_the_graph() {
        let m = busy();
        let all = m.points();
        let [up, down] = split(&m, all);
        assert_eq!((up.len(), down.len()), (all.len(), all.len()));
        for ((a, b), p) in up.iter().zip(&down).zip(all) {
            assert_eq!((a.t, a.n, b.t, b.n), (p.t, p.n, p.t, p.n), "the same axis");
            assert!((a.avg + b.avg - p.avg).abs() < 0.01);
            assert!(p.n == 0 || (a.avg - 3.0 * b.avg).abs() < 0.01);
            assert!(a.peak >= a.avg && b.peak >= b.avg);
        }
    }

    #[test]
    fn unknown_is_not_zero() {
        let rows = (0..20).map(|i| match i {
            0..10 => sent(T0 + i, None, Some(500)),
            10 => sent(T0 + i, Some(0), Some(0)),
            _ => sent(T0 + i, Some(100), Some(0)),
        });
        let mut m = Monitor::new(shared(rows));
        open(&mut m, Measure::Net);
        let [up, down] = split(&m, m.points());
        let at = |pts: &[Pt], t: i64| point_at(pts, 1, T0 + t).map(|p| p.avg);
        assert_eq!((at(&up, 5), at(&down, 5)), (None, None));
        assert_eq!((at(&up, 10), at(&down, 10)), (Some(0.0), Some(0.0)));
        assert_eq!((at(&up, 15), at(&down, 15)), (Some(100.0), Some(0.0)));
    }

    #[test]
    fn the_headline_tells_both_for_now_then_and_a_range() {
        let mut m = busy();
        assert_eq!(headline(&mut m), Some([3000, 1000]));
        m.set_view(View {
            pinned: Some(T0 + 50),
            ..m.view
        });
        assert_eq!(headline(&mut m), Some([6000, 2000]));
        assert_eq!(
            lines(&m, T0 + 50),
            [("Sent", fmt::rate(6000)), ("Received", fmt::rate(2000))]
        );
        assert!(lines(&m, T0 + 50).len() <= lines_max(&m));
        m.set_view(View {
            pinned: None,
            range: Range::Fixed(T0 + 60, T0 + 90),
            ..m.view
        });
        assert_eq!(headline(&mut m), Some([3000, 1000]));
        open(&mut m, Measure::Disk);
        assert_eq!(headline(&mut m), None);
        assert!(lines(&m, T0 + 50).is_empty() && lines_max(&m) == 0);
    }

    #[test]
    fn history_comes_from_the_database() {
        let mut m = busy();
        let old = |avg: f64| Pt {
            t: T0 - 120,
            avg,
            peak: 2.0 * avg,
            n: 60,
        };
        m.ways.track.asked = Some((5, Level::M1));
        assert!(on_reply(
            &mut m,
            5,
            Reply::Ways([vec![old(900.0)], vec![old(100.0)]])
        ));
        let sum = Pt {
            peak: 1500.0,
            ..old(1000.0)
        };
        let [up, down] = split(&m, &[sum]);
        assert_eq!((up[0].avg, up[0].peak), (900.0, 1800.0));
        assert_eq!((down[0].avg.round(), down[0].peak), (100.0, 200.0));
        // An answer that comes too late is not used. The database fails: what the ring has.
        assert!(!on_reply(&mut m, 5, Reply::Failed));
        m.ways.track.asked = Some((6, Level::M1));
        // Until then the graph is not empty.
        let before = Pt {
            t: T0 - 5000,
            ..sum
        };
        assert!(split(&m, &[before]).iter().all(|pts| pts[0].n > 0));
        assert!(on_reply(&mut m, 6, Reply::Failed));
        assert!(m.ways.track.pts.iter().flatten().all(|p| p.t >= T0));
        assert!(split(&m, &[before]).iter().all(|pts| pts[0].n == 0));
    }

    #[test]
    fn the_lines_differ_with_every_accent() {
        use crate::ui::graph::tests::contrast as contrast_ratio;
        use crate::ui::theme::{resolve, Accent, Mode};
        for accent in [
            Accent::Teal,
            Accent::Purple,
            Accent::Blue,
            Accent::Green,
            Accent::Orange,
            Accent::Pink,
        ] {
            for mode in [Mode::Light, Mode::Dark] {
                let t = resolve(mode, accent);
                let part = |c: Color, at: u32| (c.0 >> at & 0xFF) as i32;
                let far: i32 = [16, 8, 0]
                    .map(|at| (part(tone(0, &t), at) - part(tone(1, &t), at)).abs())
                    .iter()
                    .sum();
                assert!(far > 150, "{accent:?} {mode:?}: {far}");
                for back in [t.bg_top, t.bg_bottom] {
                    assert!(
                        contrast_ratio(tone(0, &t), back) >= 3.0,
                        "{accent:?} {mode:?}"
                    );
                }
            }
        }
    }

    /// As with a torrent: much goes out, little comes in, and once it is the other way round.
    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn ways_visual() {
        use crate::ui::gallery::{DEFAULT, SMALLEST};
        use crate::ui::theme::{resolve, Accent, Mode};
        let rows = (0..300u64).map(|i| {
            let up = 900_000 + (i % 60) * 14_000 + (i * 7919 % 13) * 16_000;
            let down = match i {
                170..200 => 2_600_000 - (i * 104_729 % 11) * 40_000,
                _ => 60_000 + (i * 7919 % 7) * 9_000,
            };
            sent(T0 + i as i64, Some(up), Some(down))
        });
        let shared = shared(rows);
        let (dark, light) = [Mode::Dark, Mode::Light]
            .map(|mode| resolve(mode, Accent::Teal))
            .into();
        let orange = resolve(Mode::Dark, Accent::Orange);
        for (name, size, zoom, t) in [
            ("dark", DEFAULT, 100, &dark),
            ("light", DEFAULT, 100, &light),
            ("orange", DEFAULT, 100, &orange),
            ("contrast", DEFAULT, 100, &contrast()),
            ("small", SMALLEST, 150, &dark),
        ] {
            let mut m = Monitor::new(shared.clone());
            open(&mut m, Measure::Net);
            picture(&format!("ways-{name}"), &mut m, size, zoom, t);
        }
    }
}
