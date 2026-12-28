//! The time axis of a graph: which time is at which place.
//!
//! Time with values is to scale. A stretch without any is never wider than `BREAK`: a longer one
//! becomes a narrow break, which the graph draws with a mark. Up to that width it is to scale too,
//! so nothing jumps when a break shrinks at the edge of a live range.
//!
//! An axis is made from the points on the graph and says the same to everybody who asks: the
//! graph, the lines over it, the time labels, the pointer and the marks of events.

use crate::ui::graph::{time_range, Pt};

/// Width of a break in DIPs.
pub const BREAK: f32 = 28.0;
/// Ranges shorter than this, in seconds, have no breaks.
const SHORTEST: i64 = 3600;
/// Fewer seconds than this never fill the whole width. A graph that has just begun then grows as
/// the view of the last 5 minutes does, and is not squeezed anew each second.
const FEWEST: f64 = 300.0;

/// From one place to another, evenly.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Part {
    pub from: i64,
    pub to: i64,
    /// Left and right edge in DIPs from the left end of the axis.
    pub left: f64,
    pub right: f64,
    /// Nothing was recorded in all of it, and it is not to scale.
    pub empty: bool,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Axis {
    /// Without a hole between them; at least one.
    parts: Vec<Part>,
    /// Seconds per DIP outside of the breaks.
    pub per_px: f64,
}

/// Stretches of more than `step` seconds without data between `from` and `to`.
fn gaps(pts: &[Pt], step: i64, (from, to): (i64, i64)) -> Vec<(i64, i64)> {
    let data = pts.iter().filter(|p| p.n > 0 && p.avg.is_finite());
    let mut data: Vec<_> = data
        .map(|p| (p.t, p.t.saturating_add(i64::from(p.n).max(step))))
        .collect();
    if !data.is_sorted() {
        data.sort_unstable();
    }
    let mut out = Vec::new();
    let mut covered = from;
    for (t, end) in data.into_iter().chain([(to, to)]) {
        if t.saturating_sub(covered) > step {
            out.push((covered, t));
        }
        covered = covered.max(end);
    }
    out
}

impl Axis {
    /// All of it to scale.
    pub fn plain((from, to): (i64, i64), w: f32) -> Axis {
        let from = from.min(i64::MAX - 1);
        let to = to.max(from + 1);
        let w = f64::from(w.max(1.0));
        Axis {
            parts: vec![Part {
                from,
                to,
                left: 0.0,
                right: w,
                empty: false,
            }],
            per_px: (to as f64 - from as f64) / w,
        }
    }

    /// For a graph of `pts`, `w` wide, with `step` seconds per row: see `graph::time_range`.
    /// `None` for an empty list.
    pub fn of(pts: &[Pt], step: i64, w: f32) -> Option<Axis> {
        let step = step.max(1);
        let range = time_range(pts, step)?;
        let mut plain = Axis::plain(range, w);
        let whole = range.1 as f64 - range.0 as f64;
        if whole < SHORTEST as f64 {
            return Some(plain);
        }
        let secs = |g: &(i64, i64)| g.1 as f64 - g.0 as f64;
        let mut gaps = gaps(pts, step, range);
        if gaps == [range] {
            return Some(plain); // nothing at all
        }
        // The longest first: each that becomes a break leaves more room for all others.
        gaps.sort_by(|a, b| secs(b).total_cmp(&secs(a)));
        let w = plain.parts[0].right;
        let wide = f64::from(BREAK).min(w / 8.0);
        let (mut breaks, mut room, mut rest) = (0, w, whole);
        for g in &gaps {
            if secs(g) * room / rest <= wide {
                break;
            }
            (breaks, room, rest) = (breaks + 1, room - wide, rest - secs(g));
        }
        if breaks == 0 {
            return Some(plain);
        }
        plain.per_px = (rest / room).max(FEWEST / w);
        let more = room - rest / plain.per_px;
        let longest = gaps[0];
        gaps.truncate(breaks);
        gaps.sort_unstable();
        plain.parts.clear();
        let (mut at, mut x) = (range.0, 0.0);
        let mut put = |from: i64, to: i64, width: f64, empty| {
            if to > from {
                plain.parts.push(Part {
                    from,
                    to,
                    left: x,
                    right: x + width,
                    empty,
                });
                x += width;
            }
        };
        for g in gaps.into_iter().chain([(range.1, range.1)]) {
            put(at, g.0, secs(&(at, g.0)) / plain.per_px, false);
            put(g.0, g.1, wide + if g == longest { more } else { 0.0 }, true);
            at = g.1;
        }
        if let Some(last) = plain.parts.last_mut() {
            last.right = w; // not off by a rounding
        }
        Some(plain)
    }

    pub fn range(&self) -> (i64, i64) {
        (self.parts[0].from, self.parts[self.parts.len() - 1].to)
    }

    pub fn width(&self) -> f64 {
        self.parts[self.parts.len() - 1].right
    }

    pub fn parts(&self) -> &[Part] {
        &self.parts
    }

    /// From and to of each break.
    pub fn breaks(&self) -> impl Iterator<Item = (i64, i64)> + '_ {
        let empty = self.parts.iter().filter(|p| p.empty);
        empty.map(|p| (p.from, p.to))
    }

    /// Where `t` is. Outside of the axis it goes on to scale.
    pub fn x(&self, t: i64) -> f64 {
        let (from, to) = self.range();
        if t < from {
            return (t as f64 - from as f64) / self.per_px;
        }
        if t > to {
            return self.width() + (t as f64 - to as f64) / self.per_px;
        }
        let at = self.parts.partition_point(|p| p.to < t);
        let p = &self.parts[at.min(self.parts.len() - 1)];
        // Times so large that a second is lost in them could be the same.
        let part = (t as f64 - p.from as f64) / (p.to as f64 - p.from as f64).max(1.0);
        p.left + part * (p.right - p.left)
    }

    /// The place for a mark of `t`: that of the break when it lies in one.
    pub fn mark(&self, t: i64) -> f64 {
        let hole = self
            .parts
            .iter()
            .find(|p| p.empty && (p.from..p.to).contains(&t));
        hole.map_or_else(|| self.x(t), |p| (p.left + p.right) / 2.0)
    }

    /// The time at `x`, the reverse of `x`.
    pub fn time(&self, x: f64) -> f64 {
        let (from, to) = self.range();
        if x < 0.0 {
            return from as f64 + x * self.per_px;
        }
        if x > self.width() {
            return to as f64 + (x - self.width()) * self.per_px;
        }
        let at = self.parts.partition_point(|p| p.right < x);
        let p = &self.parts[at.min(self.parts.len() - 1)];
        let part = (x - p.left) / (p.right - p.left);
        p.from as f64 + part * (p.to as f64 - p.from as f64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_800_000_000;
    const HOUR: i64 = 3600;

    fn pt(t: i64, n: u32) -> Pt {
        Pt {
            t,
            avg: 1.0,
            peak: 1.0,
            n,
        }
    }

    /// Data in minutes from `a` to `b`, in hours, for each of `with`, on an axis of `hours`.
    fn axis(hours: i64, with: &[(f64, f64)], w: f32) -> Axis {
        let mut pts = vec![pt(T0, 0)];
        for (a, b) in with {
            let secs = |h: f64| (h * 3600.0) as i64;
            pts.extend((secs(*a)..secs(*b)).step_by(60).map(|t| pt(T0 + t, 60)));
        }
        pts.push(pt(T0 + hours * HOUR, 0));
        Axis::of(&pts, 60, w).unwrap()
    }

    fn breaks(a: &Axis) -> Vec<(i64, i64)> {
        a.breaks().map(|b| (b.0 - T0, b.1 - T0)).collect()
    }

    /// There and back for each pixel, and never backwards.
    fn check(a: &Axis) {
        let (from, to) = a.range();
        assert_eq!((a.x(from), a.x(to)), (0.0, a.width()));
        assert!(a.parts().windows(2).all(|p| p[0].to == p[1].from));
        let mut last = f64::MIN;
        for px in 0..=a.width() as i32 {
            let x = f64::from(px);
            let t = a.time(x);
            assert!(t > last, "{x}");
            last = t;
            // A time is a whole second, which may be wide.
            let p = a.parts().iter().find(|p| p.right >= x).unwrap();
            let second = (p.right - p.left) / (p.to - p.from) as f64;
            let back = a.x(t.round() as i64);
            assert!((back - x).abs() <= second * 0.51 + 1e-3, "{x}: {back}");
        }
        for t in (from..=to).step_by(((to - from) / 5000).max(1) as usize) {
            assert_eq!(a.time(a.x(t)).round() as i64, t);
        }
    }

    #[test]
    fn a_night_and_a_long_absence_are_narrow() {
        // Some minutes, 34 hours of nothing, 20 minutes.
        let a = axis(35, &[(0.0, 0.1), (34.6, 35.0)], 700.0);
        assert_eq!(breaks(&a), [(360, 124_560)]);
        let p = a.parts();
        assert_eq!(p[1].right - p[1].left, f64::from(BREAK));
        let scale = |p: &Part| (p.right - p.left) / (p.to - p.from) as f64;
        assert!((scale(&p[0]) - scale(&p[2])).abs() < 1e-9, "to scale");
        check(&a);
        // At the start, twice, and at the end.
        let a = axis(24, &[(20.0, 24.0)], 700.0);
        assert_eq!(breaks(&a), [(0, 20 * HOUR)]);
        check(&a);
        let a = axis(72, &[(8.0, 20.0), (32.0, 44.0), (56.0, 60.0)], 700.0);
        assert_eq!(a.breaks().count(), 4);
        assert_eq!(breaks(&a)[3], (60 * HOUR, 72 * HOUR));
        check(&a);
    }

    #[test]
    fn short_gaps_and_short_ranges_are_to_scale() {
        // The nights of a month are narrower than a break anyway.
        let days = (0..30).map(|d| (24.0 * f64::from(d), 24.0 * f64::from(d) + 14.0));
        let a = axis(720, &days.collect::<Vec<_>>(), 700.0);
        assert_eq!(a, Axis::plain((T0, T0 + 720 * HOUR), 700.0));
        check(&a);
        // Below an hour nothing is squeezed.
        let pts = [pt(T0, 0), pt(T0 + 3000, 60), pt(T0 + 3599, 0)];
        let a = Axis::of(&pts, 1, 700.0).unwrap();
        assert_eq!(a.breaks().count(), 0);
        check(&a);
        // Nothing at all, and no list.
        let a = axis(35, &[], 700.0);
        assert_eq!(a.breaks().count(), 0);
        assert_eq!(Axis::of(&[], 1, 700.0), None);
    }

    #[test]
    fn a_single_row_does_not_fill_the_width() {
        let pts = [pt(T0, 0), pt(T0 + 9 * HOUR, 1), pt(T0 + 24 * HOUR, 0)];
        let a = Axis::of(&pts, 1, 600.0).unwrap();
        assert_eq!(a.breaks().count(), 2);
        assert!((a.x(T0 + 9 * HOUR + 1) - a.x(T0 + 9 * HOUR) - 2.0).abs() < 1e-6);
        check(&a);
    }

    #[test]
    fn a_clock_set_back_leaves_points_out_of_order() {
        let mut pts = vec![pt(T0, 0), pt(T0 + 50 * HOUR, 600), pt(T0 + 2 * HOUR, 600)];
        pts.push(pt(T0 + 51 * HOUR, 0));
        let a = Axis::of(&pts, 1, 600.0).unwrap();
        assert_eq!(a.breaks().count(), 3);
        check(&a);
    }

    #[test]
    fn a_live_range_moves_without_a_jump() {
        // A day in which the PC was off for 8 hours, until long after that has left the range.
        let row = |t: i64| !(20 * HOUR..28 * HOUR).contains(&t);
        let at = |now: i64| {
            let mut pts = vec![pt(T0 + now - 24 * HOUR, 0)];
            let times = (now - 24 * HOUR..now).step_by(60);
            pts.extend(times.filter(|t| row(*t)).map(|t| pt(T0 + t, 60)));
            pts.push(pt(T0 + now, 0));
            Axis::of(&pts, 60, 700.0).unwrap()
        };
        let (mut last, mut most) = (at(30 * HOUR), 0f64);
        for now in (30 * HOUR..56 * HOUR).step_by(60) {
            let next = at(now);
            // Each moment that both show.
            for t in (now - 23 * HOUR..now - 60)
                .step_by(1800)
                .filter(|t| row(*t))
            {
                most = most.max((next.x(T0 + t) - last.x(T0 + t)).abs());
            }
            last = next;
        }
        assert!(most < 2.0, "{most} DIPs in a minute");
        // The first minutes: never faster than the view of the last 5 minutes moves.
        let first = |secs: i64| {
            let mut pts = vec![pt(T0 - 24 * HOUR, 0)];
            pts.extend((0..secs).map(|t| pt(T0 + t, 1)));
            pts.push(pt(T0 + secs, 0));
            Axis::of(&pts, 1, 700.0).unwrap()
        };
        for secs in 2..1000 {
            let (a, b) = (first(secs), first(secs + 1));
            for t in [0, secs / 2, secs - 1] {
                let by = b.x(T0 + t) - a.x(T0 + t);
                assert!(by.abs() <= 700.0 / 300.0 + 0.01, "{secs}: {by}");
            }
        }
    }
}
