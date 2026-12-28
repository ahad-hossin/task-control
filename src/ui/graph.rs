//! Downsampling, scale and graph drawing. T15.
//!
//! Input comes from the database and may be odd. Points with a value that is not a finite
//! number are dropped, negative values count as zero, points out of time order are sorted,
//! and every coordinate handed to the drawing layer is finite and inside the graph.

use crate::model::Measure;
use crate::ui::axis::{Axis, BREAK};
use crate::ui::fmt;
use crate::ui::gfx::{Align, Font, Gfx, Rect};
use crate::ui::kit::mix;
use crate::ui::theme::{Color, Theme};
use crate::ui::widgets::high_contrast_theme;

/// Width of the label column at the right of a full graph.
const GUTTER: f32 = 68.0;
/// Space above and below the plot, so the labels can be centered on its edges.
const PAD: f32 = 8.0;
/// A graph smaller than this in either direction is drawn as a mini graph.
const MINI_W: f32 = 160.0;
const MINI_H: f32 = 48.0;
/// Fixed-range measures keep the accent up to 60% and blend into red from there to 100%.
const BLEND_FROM: f64 = 6000.0;
const BLEND_TO: f64 = 10000.0;
pub const RED_LIGHT: Color = Color(0xFFD9_3A3F);
pub const RED_DARK: Color = Color(0xFFFF_6B6B);
/// Up to this temperature, in 0.1 °C, a line has the cool color.
const COOL: f64 = 400.0;
/// Cool, half way and critical. Each can be read as text on the ground of its theme.
const HEAT_LIGHT: [Color; 3] = [Color(0xFF1B_66C9), Color(0xFF8A_6100), Color(0xFFC4_2B31)];
const HEAT_DARK: [Color; 3] = [Color(0xFF6C_B2FF), Color(0xFFF0_C452), RED_DARK];
/// A longer list is merged before drawing, so a paint stays short whatever the caller sends.
const MAX_POINTS: usize = 4096;
const CORNER: f32 = 3.0;
/// 60, 80, 100 and 120 °C.
const TEMP_TOPS: [f64; 4] = [600.0, 800.0, 1000.0, 1200.0];
const PCT_TOPS: [f64; 7] = [1000.0, 2000.0, 3000.0, 5000.0, 6500.0, 8000.0, 10000.0];

/// One graph point. `avg` and `peak` are in the column's unit; `n` is the seconds of recording covered.
///
/// A point with `n == 0` holds no data. It only marks a time, so a list can start or end
/// at the edge of the visible range when nothing was recorded there.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Pt {
    pub t: i64,
    pub avg: f64,
    pub peak: f64,
    pub n: u32,
}

/// Vertical scale. Two linear halves when `mid` is set.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Scale {
    pub top: f64,
    /// Value drawn at half height.
    pub mid: Option<f64>,
    /// What 100% is, for a share that is told as a size: the installed memory in KB.
    pub kb: Option<u64>,
}

impl Scale {
    /// Height of `v` as a fraction: 0 is the bottom of the graph, 1 the top.
    ///
    /// Always from 0 to 1: values outside the scale, and values that are not numbers, are clamped.
    pub fn y(&self, v: f64) -> f32 {
        let part = |v: f64, from: f64, to: f64| {
            let f = (v - from) / (to - from);
            if f.is_finite() {
                f.clamp(0.0, 1.0)
            } else {
                0.0
            }
        };
        let f = match self.mid {
            Some(mid) if mid > 0.0 && mid < self.top => {
                if v <= mid {
                    0.5 * part(v, 0.0, mid)
                } else {
                    0.5 + 0.5 * part(v, mid, self.top)
                }
            }
            _ => part(v, 0.0, self.top),
        };
        f as f32
    }
}

/// At most `n` points, merged by equal time buckets.
///
/// A merged point has the first time of its bucket, the average weighted by `n`, the highest
/// peak and the sum of `n`. Buckets with no point give no point.
pub fn downsample(pts: &[Pt], n: usize) -> Vec<Pt> {
    if pts.len() <= n {
        return pts.to_vec();
    }
    if n == 0 {
        return Vec::new();
    }
    let (Some(t0), Some(t1)) = (pts.iter().map(|p| p.t).min(), pts.iter().map(|p| p.t).max())
    else {
        return Vec::new();
    };
    let span = i128::from(t1) - i128::from(t0) + 1;
    // Per bucket: the merged point, the weighted sum, and the plain sum and count for
    // buckets whose points all have `n == 0`.
    let mut buckets: Vec<Option<(Pt, f64, f64, u32)>> = vec![None; n];
    for p in pts {
        if !p.avg.is_finite() || !p.peak.is_finite() {
            continue;
        }
        let index = ((i128::from(p.t) - i128::from(t0)) * n as i128 / span) as usize;
        let Some(slot) = buckets.get_mut(index) else {
            continue;
        };
        let (merged, weighted, plain, count) = slot.get_or_insert((
            Pt {
                t: p.t,
                avg: 0.0,
                peak: p.peak,
                n: 0,
            },
            0.0,
            0.0,
            0,
        ));
        merged.t = merged.t.min(p.t);
        merged.peak = merged.peak.max(p.peak);
        merged.n = merged.n.saturating_add(p.n);
        *weighted += p.avg * f64::from(p.n);
        *plain += p.avg;
        *count += 1;
    }
    buckets
        .into_iter()
        .flatten()
        .map(|(mut merged, weighted, plain, count)| {
            merged.avg = if merged.n > 0 {
                weighted / f64::from(merged.n)
            } else {
                plain / f64::from(count.max(1))
            };
            merged
        })
        .collect()
}

/// `pts` in time order with neighbors joined as long as they have no gap between them and begin
/// within `secs` of each other. `step` is the seconds per row.
pub fn thin(pts: &[Pt], secs: i64, step: i64) -> Vec<Pt> {
    let mut out: Vec<Pt> = Vec::with_capacity(pts.len());
    for p in pts {
        match out.last_mut() {
            Some(q) if q.n > 0 && p.n > 0 && p.t - q.t < secs && p.t <= end_of(q, step) => {
                let (a, b) = (f64::from(q.n), f64::from(p.n));
                q.avg = (q.avg * a + p.avg * b) / (a + b);
                q.peak = q.peak.max(p.peak);
                q.n = q.n.saturating_add(p.n);
            }
            _ => out.push(*p),
        }
    }
    out
}

/// The smallest of `first * base^k * mults[i]` that is at least `v`.
fn nice(v: f64, first: f64, base: f64, mults: &[f64]) -> f64 {
    let mut unit = first;
    for _ in 0..24 {
        for m in mults {
            if m * unit >= v {
                return m * unit;
            }
        }
        unit *= base;
    }
    v
}

/// 1-2-5 steps of B, KB, MB and so on, in 1024 steps like `fmt::bytes`. At least 1 KB.
fn nice_bytes(v: f64) -> f64 {
    const MULTS: [f64; 9] = [1.0, 2.0, 5.0, 10.0, 20.0, 50.0, 100.0, 200.0, 500.0];
    nice(v, 1024.0, 1024.0, &MULTS)
}

/// The scale of the memory in use, where `kb` are installed: the values are shares, but the top is
/// a round number of GB, or all of it.
pub fn scale_memory(pts: &[Pt], kb: Option<u64>) -> Scale {
    let plain = scale(pts, Measure::Mem);
    let Some(all) = kb.filter(|kb| *kb > 0) else {
        return plain;
    };
    let gb = all as f64 / f64::from(1 << 20);
    let peak = peak(pts) / 10_000.0 * gb;
    // 1, 1.5, 2, 3, 4, 6, 8, 12, 16 and so on.
    let top = nice(peak, 1.0, 2.0, &[1.0, 1.5]);
    let top = if top < gb * 0.95 {
        top / gb * 10_000.0
    } else {
        10_000.0
    };
    Scale { top, kb, ..plain }
}

/// The highest value on a graph of `pts`.
fn peak(pts: &[Pt]) -> f64 {
    let known = pts.iter().filter(|p| p.n > 0).map(|p| p.avg.max(p.peak));
    known.filter(|v| v.is_finite()).fold(0.0, f64::max)
}

/// The size that is `share`, in 0.01%, of `kb`.
pub fn size_text(share: f64, kb: u64) -> String {
    fmt::bytes((share.max(0.0) / 10_000.0 * kb as f64 * 1024.0).round() as u64)
}

/// Scale for the visible points.
///
/// CPU, memory and GPU are in 0.01% and get the smallest of 10, 20, 30, 50, 65, 80 and 100%
/// that holds the highest value, and a temperature the smallest of 60, 80, 100 and 120 °C.
/// Processes and watts get the next 1-2-5 step. Disk and network get the
/// next 1-2-5 step too, and two halves when that is more than 4 times the 95th percentile
/// of the values above zero, so one spike does not flatten the rest.
pub fn scale(pts: &[Pt], measure: Measure) -> Scale {
    let mut values: Vec<f64> = pts
        .iter()
        .filter(|p| p.n > 0)
        .map(|p| p.avg.max(p.peak))
        .filter(|v| v.is_finite() && *v > 0.0)
        .collect();
    values.sort_by(f64::total_cmp);
    let peak = values.last().copied().unwrap_or(0.0);
    match measure {
        Measure::Cpu | Measure::Mem | Measure::Gpu => Scale {
            kb: None,
            top: PCT_TOPS
                .into_iter()
                .find(|top| *top >= peak)
                .unwrap_or(10000.0),
            mid: None,
        },
        Measure::Temp => Scale {
            kb: None,
            top: TEMP_TOPS
                .into_iter()
                .find(|top| *top >= peak)
                .unwrap_or(1200.0),
            mid: None,
        },
        Measure::Procs | Measure::Power => Scale {
            kb: None,
            top: nice(peak, 10.0, 10.0, &[1.0, 2.0, 5.0]),
            mid: None,
        },
        Measure::Disk | Measure::Net => {
            let top = nice_bytes(peak);
            let at = ((values.len() as f64 * 0.95).ceil() as usize).saturating_sub(1);
            let p95 = values.get(at).copied().unwrap_or(0.0);
            let mid = (p95 > 0.0 && top > 4.0 * p95)
                .then(|| nice_bytes(p95))
                .filter(|mid| *mid < top);
            Scale { kb: None, top, mid }
        }
    }
}

/// Values, in 0.1 °C, at which the colors of a temperature begin to change.
fn heat_knots(critical: f64) -> [f64; 3] {
    let cool = COOL.min(critical - 100.0);
    [cool, (cool + critical) / 2.0, critical]
}

/// The color of the temperature `v`: cool up to 40 °C, and red from `critical` on. Both in 0.1 °C.
pub fn heat(v: f64, critical: f64, t: &Theme) -> Color {
    if high_contrast_theme(t) {
        return t.text;
    }
    let [cool, half, _] = heat_knots(critical);
    let tones = if t.dark { HEAT_DARK } else { HEAT_LIGHT };
    let part = (v - cool) / (half - cool);
    if part <= 1.0 {
        mix(tones[0], tones[1], part.max(0.0) as f32)
    } else {
        mix(tones[1], tones[2], (part - 1.0).min(1.0) as f32)
    }
}

/// `heat` from the top of a plot, where the value is `top`, to its bottom with the value `low`.
fn heat_hues(low: f64, top: f64, critical: f64, t: &Theme) -> Vec<(f32, Color)> {
    let mut at = vec![top];
    let knots = heat_knots(critical).into_iter().rev();
    at.extend(knots.filter(|v| low < *v && *v < top));
    at.push(low);
    let place = |v: f64| ((top - v) / (top - low)) as f32;
    at.iter()
        .map(|&v| (place(v), heat(v, critical, t)))
        .collect()
}

fn is_mini(r: Rect) -> bool {
    r.w < MINI_W || r.h < MINI_H
}

/// The part of `r` that `draw` plots in: `r` without the label column and the padding.
/// A mini graph has neither.
pub fn plot_rect(r: Rect) -> Rect {
    plot_in(r, is_mini(r))
}

fn plot_in(r: Rect, mini: bool) -> Rect {
    if mini {
        Rect {
            x: r.x + 1.0,
            y: r.y + 1.0,
            w: (r.w - 2.0).max(1.0),
            h: (r.h - 2.0).max(1.0),
        }
    } else {
        Rect {
            x: r.x,
            y: r.y + PAD,
            w: (r.w - GUTTER).max(1.0),
            h: (r.h - 2.0 * PAD).max(1.0),
        }
    }
}

/// The times at the left and right edge of the plot, or `None` for an empty list.
///
/// The left edge is the earliest point. The right edge is where the latest point ends:
/// its time plus its `n` seconds, or plus `step` when `n` is smaller.
pub fn time_range(pts: &[Pt], step: i64) -> Option<(i64, i64)> {
    let step = step.max(1);
    let t0 = pts.iter().map(|p| p.t).min()?;
    let t1 = pts.iter().map(|p| end_of(p, step)).max()?;
    Some((t0, if t1 > t0 { t1 } else { t0.saturating_add(step) }))
}

/// Where the recording covered by `p` ends. A marker ends where it starts.
fn end_of(p: &Pt, step: i64) -> i64 {
    if p.n == 0 {
        p.t
    } else {
        p.t.saturating_add(i64::from(p.n).max(step))
    }
}

/// Usable points in time order: see the module text.
fn clean(pts: &[Pt]) -> Vec<Pt> {
    let mut out: Vec<Pt> = pts
        .iter()
        .filter_map(|p| {
            if p.n == 0 {
                return Some(Pt {
                    t: p.t,
                    ..Pt::default()
                });
            }
            if !p.avg.is_finite() || !p.peak.is_finite() {
                return None;
            }
            let avg = p.avg.max(0.0);
            Some(Pt {
                avg,
                peak: p.peak.max(avg),
                ..*p
            })
        })
        .collect();
    if !out.is_sorted_by_key(|p| p.t) {
        out.sort_by_key(|p| p.t);
    }
    out
}

/// A stretch of recording with no gap in it, as stepped lines.
#[derive(Default, Debug)]
struct Run {
    avg: Vec<(f32, f32)>,
    peak: Vec<(f32, f32)>,
}

#[derive(Default, Debug)]
struct Layout {
    runs: Vec<Run>,
    /// Left and right edge of each stretch with no recording.
    gaps: Vec<(f32, f32)>,
    /// Some point covers more than one row, so the peaks say something.
    merged: bool,
}

/// Where everything goes inside `plot`, with the times of `axis`. Every coordinate is finite and
/// inside `plot`.
fn layout(plot: Rect, pts: &[Pt], scale: &Scale, step: i64, axis: &Axis) -> Layout {
    let step = step.max(1);
    let pts = clean(pts);
    let (left, right, base) = (plot.x, plot.x + plot.w, plot.y + plot.h);
    let mut out = Layout::default();
    let Some((t0, t1)) = time_range(&pts, step) else {
        out.gaps.push((left, right));
        return out;
    };
    let x = |t: i64| left + (axis.x(t) as f32).clamp(0.0, plot.w);
    let y = |v: f64| base - scale.y(v) * plot.h;

    // Time up to which the plot is filled, by data or by a gap.
    let mut covered = t0;
    let mut data = pts.iter().filter(|p| p.n > 0).peekable();
    while let Some(p) = data.next() {
        // More than one step missing is a gap; less is rounding between levels.
        let missing = p.t.saturating_sub(covered) > step;
        if missing {
            out.gaps.push((x(covered), x(p.t)));
        }
        if missing || out.runs.is_empty() {
            out.runs.push(Run::default());
        }
        let own_end = end_of(p, step);
        // The step holds until the next point, unless a gap comes first.
        let seg_end = match data.peek() {
            Some(next) if next.t.saturating_sub(own_end) <= step => next.t,
            _ => own_end,
        };
        let (xa, xb) = (x(p.t), x(seg_end));
        if let Some(run) = out.runs.last_mut() {
            run.avg.extend([(xa, y(p.avg)), (xb, y(p.avg))]);
            run.peak.extend([(xa, y(p.peak)), (xb, y(p.peak))]);
        }
        covered = covered.max(seg_end);
        out.merged |= i64::from(p.n) > step;
    }
    if out.runs.is_empty() || t1.saturating_sub(covered) > step {
        out.gaps.push((x(covered), right));
    }
    out
}

/// Replaces each sharp corner with three points on a curve of `radius`, or less where
/// the lines are short. Corners with under a pixel of room stay sharp.
fn round_corners(pts: &[(f32, f32)], radius: f32) -> Vec<(f32, f32)> {
    let mut out = Vec::with_capacity(pts.len());
    for (i, &b) in pts.iter().enumerate() {
        let (Some(&a), Some(&c)) = (i.checked_sub(1).and_then(|j| pts.get(j)), pts.get(i + 1))
        else {
            out.push(b);
            continue;
        };
        let len = |p: (f32, f32), q: (f32, f32)| (q.0 - p.0).hypot(q.1 - p.1);
        let (la, lc) = (len(a, b), len(b, c));
        let r = radius.min(la / 2.0).min(lc / 2.0);
        if r.is_nan() || r < 0.75 {
            out.push(b);
            continue;
        }
        let toward = |p: (f32, f32), l: f32| (b.0 + (p.0 - b.0) * r / l, b.1 + (p.1 - b.1) * r / l);
        let (p, q) = (toward(a, la), toward(c, lc));
        out.push(p);
        out.push((
            0.25 * p.0 + 0.5 * b.0 + 0.25 * q.0,
            0.25 * p.1 + 0.5 * b.1 + 0.25 * q.1,
        ));
        out.push(q);
    }
    out
}

fn with_alpha(c: Color, alpha: u32) -> Color {
    Color((c.0 & 0x00FF_FFFF) | (alpha << 24))
}

/// Label for the scale value `v`.
fn label(measure: Measure, v: f64) -> String {
    let whole = v.max(0.0) as u64;
    match measure {
        // Every top is a whole percent, so no decimal as `fmt::pct` would add.
        Measure::Cpu | Measure::Mem | Measure::Gpu => format!("{}%", whole / 100),
        Measure::Disk | Measure::Net if whole > 0 => fmt::rate(whole),
        Measure::Temp => fmt::temp(whole),
        Measure::Power if whole > 0 => fmt::watts(whole),
        _ => whole.to_string(),
    }
}

/// Draws the graph of `pts` in `r`, clipped to `r`.
///
/// `step` is the level's seconds per row, used to find gaps: recording that stops for more
/// than one step is drawn as a dotted gray line with a plug icon, while zero use is a
/// solid line at the bottom. A point with `n == 0` marks the start or end of the range.
/// `pts` spans the whole width: see `time_range`. Long stretches without data are narrow: `Axis`.
///
/// A full graph keeps a label column at its right: see `plot_rect`. An `r` under 160 by 48
/// is drawn as a mini graph: line and fill only, edge to edge.
pub fn draw(
    g: &mut Gfx,
    r: Rect,
    pts: &[Pt],
    scale: &Scale,
    measure: Measure,
    step: i64,
    theme: &Theme,
) {
    let fixed_range = matches!(measure, Measure::Cpu | Measure::Mem | Measure::Gpu);
    let red = if theme.dark { RED_DARK } else { RED_LIGHT };
    let hues = hues(scale, fixed_range, theme.accent, red);
    draw_in(g, r, pts, scale, measure, step, &hues, theme);
}

/// `draw` in one color, for a graph with a line of temperatures over it: red is only for them.
pub fn draw_plain(
    g: &mut Gfx,
    r: Rect,
    pts: &[Pt],
    scale: &Scale,
    measure: Measure,
    step: i64,
    theme: &Theme,
) {
    let hues = hues(scale, false, theme.accent, theme.accent);
    draw_in(g, r, pts, scale, measure, step, &hues, theme);
}

/// `draw` for temperatures, each in its color: see `heat`.
pub fn draw_heat(
    g: &mut Gfx,
    r: Rect,
    pts: &[Pt],
    scale: &Scale,
    critical: f64,
    step: i64,
    theme: &Theme,
) {
    let hues = heat_hues(0.0, scale.top, critical, theme);
    draw_in(g, r, pts, scale, Measure::Temp, step, &hues, theme);
}

/// A second line on the graph that `draw_plain` has drawn, on the same scale: without a fill, so
/// that both can be seen, and without the labels, which are there.
pub fn draw_second(
    g: &mut Gfx,
    r: Rect,
    pts: &[Pt],
    scale: &Scale,
    step: i64,
    color: Color,
    theme: &Theme,
) {
    let hues = hues(scale, false, color, color);
    draw_as(
        g,
        r,
        (is_mini(r), true),
        pts,
        scale,
        Measure::Net,
        step,
        &hues,
        theme,
    );
}

/// A color that is far from the accent, for a second line.
pub fn other(t: &Theme) -> Color {
    if high_contrast_theme(t) {
        return t.text;
    }
    let [cold, warm, _] = if t.dark { HEAT_DARK } else { HEAT_LIGHT };
    let far = |c: &Color| -> i32 {
        let part = |c: Color, at: u32| (c.0 >> at & 0xFF) as i32;
        [16, 8, 0]
            .map(|at| (part(*c, at) - part(t.accent, at)).pow(2))
            .iter()
            .sum()
    };
    if far(&warm) >= far(&cold) {
        warm
    } else {
        cold
    }
}

/// Line and fill only, edge to edge, whatever the size of `r`. Temperatures have a `critical`.
pub fn draw_small(
    g: &mut Gfx,
    r: Rect,
    pts: &[Pt],
    scale: &Scale,
    critical: Option<f64>,
    step: i64,
    theme: &Theme,
) {
    let (measure, hues) = match critical {
        Some(c) => (Measure::Temp, heat_hues(0.0, scale.top, c, theme)),
        None => (Measure::Cpu, hues(scale, false, theme.accent, theme.accent)),
    };
    draw_as(g, r, (true, false), pts, scale, measure, step, &hues, theme);
}

#[allow(clippy::too_many_arguments)]
fn draw_in(
    g: &mut Gfx,
    r: Rect,
    pts: &[Pt],
    scale: &Scale,
    measure: Measure,
    step: i64,
    hues: &[(f32, Color)],
    theme: &Theme,
) {
    draw_as(
        g,
        r,
        (is_mini(r), false),
        pts,
        scale,
        measure,
        step,
        hues,
        theme,
    );
}

/// `hues` are the colors of the plot from its top (position 0) to its bottom (position 1).
/// `mini`: without labels, edge to edge. `second`: only the line, see `draw_second`.
#[allow(clippy::too_many_arguments)]
fn draw_as(
    g: &mut Gfx,
    r: Rect,
    (mini, second): (bool, bool),
    pts: &[Pt],
    scale: &Scale,
    measure: Measure,
    step: i64,
    hues: &[(f32, Color)],
    theme: &Theme,
) {
    let usable = [r.x, r.y, r.w, r.h].iter().all(|v| v.is_finite()) && r.w > 0.0 && r.h > 0.0;
    if !usable {
        return;
    }
    let plot = plot_in(r, mini);
    let axis = Axis::of(pts, step, plot.w).unwrap_or(Axis::plain((0, 1), plot.w));
    let mut merged;
    let mut pts = pts;
    if pts.len() > MAX_POINTS {
        let secs = axis.per_px * axis.width() / (MAX_POINTS / 2) as f64;
        merged = thin(pts, secs as i64 + 1, step);
        if merged.len() > MAX_POINTS {
            merged = downsample(pts, MAX_POINTS / 2);
        }
        pts = &merged;
    }
    let base = plot.y + plot.h;
    let lay = layout(plot, pts, scale, step, &axis);
    let gray = theme.text_secondary;

    g.push_clip(r);
    if !mini && !second {
        let font = Font {
            size: 12,
            weight: 400,
        };
        let level = |g: &mut Gfx, v: f64| {
            let y = base - scale.y(v) * plot.h;
            let at = Rect {
                x: plot.x + plot.w + 8.0,
                y: y - PAD,
                w: GUTTER - 8.0,
                h: 2.0 * PAD,
            };
            let text = match scale.kb {
                Some(_) if v <= 0.0 => "0 GB".into(), // lang: no
                Some(kb) => size_text(v, kb),
                None => label(measure, v),
            };
            g.text(&text, at, font, gray, Align::Right);
            y
        };
        level(g, scale.top);
        level(g, 0.0);
        if let Some(mid) = scale.mid {
            let y = level(g, mid);
            g.line((plot.x, y), (plot.x + plot.w, y), gray, 1.0, true);
        }
    }
    for &(xa, xb) in lay.gaps.iter().filter(|_| !second) {
        if !mini && xb - xa >= BREAK - 0.5 {
            let cx = (xa + xb) / 2.0;
            g.line((xa, base), (cx - 11.0, base), gray, 1.0, true);
            g.line((cx + 11.0, base), (xb, base), gray, 1.0, true);
            let at = Rect {
                x: cx - 7.0,
                y: base - 7.0,
                w: 14.0,
                h: 14.0,
            };
            g.icon("plug_circle", at, gray);
        } else {
            g.line((xa, base), (xb, base), gray, 1.0, true);
        }
    }

    // The line is a whole number of pixels wide and sits on the pixel grid, so its
    // level and upright parts are sharp at every scale.
    let px = g.scale();
    let width_px = px.round().max(1.0);
    let snap = |v: f32| {
        if width_px as i32 % 2 == 1 {
            ((v * px).floor() + 0.5) / px
        } else {
            (v * px).round() / px
        }
    };
    let base = snap(base);
    let shape = |line: &[(f32, f32)]| {
        let snapped: Vec<(f32, f32)> = line.iter().map(|p| (snap(p.0), snap(p.1))).collect();
        round_corners(&snapped, CORNER)
    };
    // One outline for a fill: up and along each run, and along the bottom between runs.
    let outline = |lines: &[Vec<(f32, f32)>]| {
        let mut out = Vec::new();
        for line in lines {
            if let (Some(first), Some(last)) = (line.first(), line.last()) {
                out.push((first.0, base));
                out.extend_from_slice(line);
                out.push((last.0, base));
            }
        }
        out
    };
    let lines: Vec<Vec<(f32, f32)>> = lay.runs.iter().map(|run| shape(&run.avg)).collect();
    let paint = |top: u32, bottom: u32| -> Vec<(f32, Color)> {
        hues.iter()
            .map(|&(at, color)| {
                let alpha = top as f32 + (bottom as f32 - top as f32) * at;
                (at, with_alpha(color, alpha.round() as u32))
            })
            .collect()
    };
    let (y0, y1) = (plot.y, plot.y + plot.h);
    if lay.merged && !mini {
        // How high it reached within each merged point: a soft band from the average up
        // to the peak. It stops at the average, so the fill below still fades out.
        let soft = paint(0x30, 0x30);
        for (run, line) in lay.runs.iter().zip(&lines) {
            let mut band = shape(&run.peak);
            band.extend(line.iter().rev());
            g.gradient_fill_between(&band, &soft, y0, y1);
        }
    }
    if !second {
        g.gradient_fill_between(&outline(&lines), &paint(0x58, 0x08), y0, y1);
    }
    let solid = paint(0xFF, 0xFF);
    for line in &lines {
        g.gradient_line(line, &solid, y0, y1, width_px / px);
    }
    g.pop_clip();
}

/// Bottom and top of the scale of a line of temperatures, in 0.1 °C. It is the same for all lines
/// with the same `critical`, unless one leaves it.
pub fn heat_scale(steps: &[(f32, f32, &Pt)], critical: f64) -> (f64, f64) {
    let ten = |v: f64| (v / 100.0).ceil() * 100.0;
    let (mut low, mut high) = (200.0, ten(critical + 10.0));
    for (_, _, p) in steps {
        if p.avg < low {
            low = 0.0;
        }
        high = high.max(ten(p.peak.max(p.avg)));
    }
    (low, if high.is_finite() { high } else { 1200.0 })
}

/// Height on a plot of the temperature `v`, on the scale `heat_scale` gives.
pub fn heat_y(plot: Rect, (low, high): (f64, f64), v: f64) -> f32 {
    let part = ((v - low) / (high - low)).clamp(0.0, 1.0);
    plot.y + plot.h - if part.is_finite() { part as f32 } else { 0.0 } * plot.h
}

/// Lines through the middle of the points, one for each stretch without a gap: through their
/// averages, or their peaks. `steps` has the left and right edge of each point.
///
/// Points closer than the line with its rim is thick become one, which keeps a full graph fast.
fn heat_runs(
    steps: &[(f32, f32, &Pt)],
    y: impl Fn(f64) -> f32,
    peaks: bool,
) -> Vec<Vec<(f32, f32)>> {
    const NEAR: f32 = 2.5;
    let mut out: Vec<Vec<(f32, f32)>> = Vec::new();
    for run in steps.chunk_by(|a, b| b.0 <= a.1) {
        let mut line = Vec::with_capacity(run.len() + 2);
        let mut rest = run;
        while let Some(&(a, _, _)) = rest.first() {
            let more = rest[1..].iter().take_while(|s| s.1 - a <= NEAR).count();
            let (these, next) = rest.split_at(1 + more);
            let v = if peaks {
                these
                    .iter()
                    .fold(0.0, |v: f64, s| v.max(s.2.peak).max(s.2.avg))
            } else {
                these.iter().map(|s| s.2.avg).sum::<f64>() / these.len() as f64
            };
            let b = these[more].1;
            line.push(((a + b) / 2.0, y(v)));
            rest = next;
        }
        // Up to where the points begin and end.
        if let (Some(&first), Some(&last)) = (line.first(), line.last()) {
            line.insert(0, (run[0].0, first.1));
            line.push((run[run.len() - 1].1, last.1));
        }
        out.push(straightened(&line));
    }
    out
}

/// `line` without the points it passes within a third of a pixel anyway. Its x never goes back.
fn straightened(line: &[(f32, f32)]) -> Vec<(f32, f32)> {
    const OFF: f32 = 0.33;
    let mut out: Vec<(f32, f32)> = line.first().copied().into_iter().collect();
    // Slopes from the last point kept that come near enough to all points since.
    let all = (f32::NEG_INFINITY, f32::INFINITY);
    let mut may = all;
    for two in line.windows(2) {
        let (before, p) = (two[0], two[1]);
        let slope = |from: (f32, f32), y: f32| (y - from.1) / (p.0 - from.0).max(0.01);
        let from = out[out.len() - 1];
        if !(may.0..=may.1).contains(&slope(from, p.1)) {
            out.push(before);
            may = all;
        }
        let from = out[out.len() - 1];
        may.0 = may.0.max(slope(from, p.1 - OFF));
        may.1 = may.1.min(slope(from, p.1 + OFF));
    }
    out.extend(line.last());
    out
}

/// Draws a line of temperatures over the graph in `r`, on the scale of `heat_scale`.
///
/// It can be told from the use below it without its color: it goes straight from point to point
/// instead of in steps, has no fill, and a rim of the ground's color keeps it
/// apart where the two cross. `merged` is whether the points say more with their peaks.
pub fn draw_temp(
    g: &mut Gfx,
    r: Rect,
    steps: &[(f32, f32, &Pt)],
    scale: (f64, f64),
    critical: f64,
    merged: bool,
    t: &Theme,
) {
    let plot = plot_rect(r);
    let (y0, y1) = (plot.y, plot.y + plot.h);
    let hues = heat_hues(scale.0, scale.1, critical, t);
    let y = |v| heat_y(plot, scale, v);
    let lines = heat_runs(steps, y, false);
    // A little thicker than the line of the use, which its fill makes the stronger one.
    const WIDTH: f32 = 1.5;
    // Room for half of the line where it is at the very top.
    g.push_clip(r);
    if merged {
        // How hot it got within each point: a line too, for areas belong to the use.
        let soft: Vec<_> = hues.iter().map(|h| (h.0, with_alpha(h.1, 0x80))).collect();
        for peaks in heat_runs(steps, y, true) {
            g.gradient_line(&peaks, &soft, y0, y1, 1.0);
        }
    }
    for line in &lines {
        g.polyline(line, t.bg_bottom, WIDTH + 2.0);
        g.gradient_line(line, &hues, y0, y1, WIDTH);
    }
    g.pop_clip();
}

/// The colors of the plot from its top (position 0) to its bottom (position 1).
///
/// The color belongs to the value, not to the shape drawn: a fixed-range measure is the
/// accent up to 60% and blends into `red` from there to 100%, wherever the scale's top is.
fn hues(scale: &Scale, fixed_range: bool, accent: Color, red: Color) -> Vec<(f32, Color)> {
    let top = if scale.top.is_finite() {
        scale.top
    } else {
        BLEND_TO
    };
    if !fixed_range || top <= BLEND_FROM {
        return vec![(0.0, accent), (1.0, accent)];
    }
    let redness = ((top - BLEND_FROM) / (BLEND_TO - BLEND_FROM)).clamp(0.0, 1.0);
    let channel = |shift: u32| {
        let (a, b) = ((accent.0 >> shift) & 0xFF, (red.0 >> shift) & 0xFF);
        ((a as f64 + (b as f64 - a as f64) * redness).round() as u32) << shift
    };
    let at_top = Color(0xFF00_0000 | channel(16) | channel(8) | channel(0));
    vec![
        (0.0, at_top),
        (1.0 - scale.y(BLEND_FROM), accent),
        (1.0, accent),
    ]
}

#[cfg(test)]
pub(crate) mod tests {
    use std::time::Instant;

    use super::*;
    use crate::ui::gfx::testutil::*;
    use crate::ui::theme::{resolve, Accent, Mode};

    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;

    fn lay_out(plot: Rect, pts: &[Pt], scale: &Scale, step: i64) -> Layout {
        let axis = Axis::of(pts, step, plot.w).unwrap_or(Axis::plain((0, 1), plot.w));
        layout(plot, pts, scale, step, &axis)
    }

    fn pt(t: i64, avg: f64) -> Pt {
        Pt {
            t,
            avg,
            peak: avg,
            n: 1,
        }
    }

    fn marker(t: i64) -> Pt {
        Pt { t, ..Pt::default() }
    }

    // The plan's six tests.

    #[test]
    fn memory_is_told_as_a_size_with_round_tops() {
        const GB: u64 = 1 << 20; // in KB
        let top = |share: f64, kb: u64| {
            let s = scale_memory(&[pt(0, share)], Some(kb));
            assert!(s.top >= share && s.top <= 10_000.0, "{s:?}");
            size_text(s.top, kb)
        };
        // 14 of 32 GB, and nearly nothing, more than half and nearly all of it.
        assert_eq!(top(4330.0, 32 * GB), "16 GB");
        assert_eq!(top(100.0, 32 * GB), "1.0 GB");
        assert_eq!(top(5100.0, 32 * GB), "24 GB");
        assert_eq!(top(9900.0, 32 * GB), "32 GB");
        // What Windows can use is a little less than what is built in.
        assert_eq!(top(9900.0, 33_300_000), "32 GB");
        assert_eq!(size_text(4330.0, 32 * GB), "14 GB");
        // Nobody knows how much there is: a share, as before.
        let s = scale_memory(&[pt(0, 4330.0)], None);
        assert_eq!((s, s.kb), (scale(&[pt(0, 4330.0)], Measure::Mem), None));
    }

    #[test]
    fn downsample_merges_by_bucket() {
        let mut pts: Vec<Pt> = (0..10).map(|i| pt(i, (i + 1) as f64)).collect();
        pts[3].peak = 99.0;
        let out = downsample(&pts, 5);
        assert_eq!(out.len(), 5);
        assert_eq!(out[1].peak, 99.0);
        assert_eq!(out[0].avg, 1.5);
        assert!(out.iter().all(|p| p.n == 2));
        assert_eq!(out.iter().map(|p| p.t).collect::<Vec<_>>(), [0, 2, 4, 6, 8]);
    }

    #[test]
    fn downsample_keeps_a_short_list() {
        let pts = [pt(0, 1.0), pt(1, 2.0), pt(2, 3.0)];
        assert_eq!(downsample(&pts, 5), pts);
    }

    #[test]
    fn downsample_skips_empty_buckets() {
        // 10 buckets of 10 s over 0..100, with nothing recorded from 20 to 39.
        let pts: Vec<Pt> = (0..100)
            .filter(|t| !(20..40).contains(t))
            .map(|t| pt(t, 1.0))
            .collect();
        let out = downsample(&pts, 10);
        assert_eq!(
            out.iter().map(|p| p.t).collect::<Vec<_>>(),
            [0, 10, 40, 50, 60, 70, 80, 90]
        );
    }

    #[test]
    fn scale_for_percent() {
        assert_eq!(scale(&[pt(0, 6200.0)], Measure::Cpu).top, 6500.0);
        assert_eq!(scale(&[pt(0, 100.0)], Measure::Cpu).top, 1000.0);
        assert_eq!(scale(&[pt(0, 100.0)], Measure::Cpu).mid, None);
        assert_eq!(scale(&[pt(0, 20000.0)], Measure::Gpu).top, 10000.0);
    }

    #[test]
    fn scale_for_a_network_spike_has_two_halves() {
        let mut pts: Vec<Pt> = (0..99).map(|i| pt(i, 60.0 * KB)).collect();
        pts.push(pt(99, 19.0 * MB));
        let s = scale(&pts, Measure::Net);
        assert_eq!(s.mid, Some(100.0 * KB));
        assert_eq!(s.top, 20.0 * MB);
        assert_eq!(s.y(100.0 * KB), 0.5);
        assert_eq!(s.y(20.0 * MB), 1.0);
        assert_eq!(s.y(50.0 * KB), 0.25);
        assert_eq!(s.y(0.0), 0.0);
    }

    #[test]
    fn scale_for_equal_values_is_linear() {
        let pts: Vec<Pt> = (0..100).map(|i| pt(i, 60.0 * KB)).collect();
        let s = scale(&pts, Measure::Net);
        assert_eq!(s.mid, None);
        assert_eq!(s.top, 100.0 * KB);
        assert_eq!(s.y(50.0 * KB), 0.5);
    }

    // Odd input.

    #[test]
    fn scale_survives_odd_input() {
        for measure in [Measure::Cpu, Measure::Procs, Measure::Disk, Measure::Net] {
            for pts in [
                vec![],
                vec![pt(0, 0.0)],
                vec![pt(0, f64::NAN), pt(1, f64::INFINITY), pt(2, -5.0)],
                vec![marker(0), marker(9)],
                vec![pt(0, 1.0e300)],
            ] {
                let s = scale(&pts, measure);
                assert!(s.top.is_finite() && s.top > 0.0, "{measure:?} {pts:?}");
                assert!(s.mid.is_none_or(|m| m > 0.0 && m < s.top));
            }
        }
        assert_eq!(scale(&[], Measure::Net).top, KB);
        assert_eq!(scale(&[pt(0, 37.0)], Measure::Procs).top, 50.0);
        assert_eq!(scale(&[pt(0, 500.0 * KB + 1.0)], Measure::Disk).top, MB);
        // 0.1 °C and 0.1 W.
        assert_eq!(scale(&[], Measure::Temp).top, 600.0);
        assert_eq!(scale(&[pt(0, 601.0)], Measure::Temp).top, 800.0);
        assert_eq!(scale(&[pt(0, 1300.0)], Measure::Temp).top, 1200.0);
        assert_eq!(scale(&[pt(0, 1850.0)], Measure::Power).top, 2000.0);
        // Mostly idle with one spike: the idle seconds do not set the middle line.
        let mut pts: Vec<Pt> = (0..300).map(|i| pt(i, 0.0)).collect();
        pts[7] = pt(7, 3.0 * KB);
        pts[9] = pt(9, 80.0 * MB);
        assert_eq!(scale(&pts, Measure::Net).mid, None);
    }

    #[test]
    fn scale_height_is_always_a_fraction() {
        let scales = [
            Scale {
                kb: None,
                top: 100.0,
                mid: None,
            },
            Scale {
                kb: None,
                top: 100.0,
                mid: Some(10.0),
            },
            Scale {
                kb: None,
                top: 0.0,
                mid: None,
            },
            Scale {
                kb: None,
                top: f64::NAN,
                mid: Some(f64::NAN),
            },
            Scale {
                kb: None,
                top: -5.0,
                mid: Some(7.0),
            },
            Scale {
                kb: None,
                top: f64::INFINITY,
                mid: Some(0.0),
            },
        ];
        for s in scales {
            for v in [
                0.0,
                5.0,
                10.0,
                99.0,
                1e30,
                -1.0,
                f64::NAN,
                f64::INFINITY,
                f64::NEG_INFINITY,
            ] {
                let y = s.y(v);
                assert!((0.0..=1.0).contains(&y), "{s:?} at {v} gives {y}");
            }
        }
    }

    #[test]
    fn downsample_survives_odd_input() {
        assert!(downsample(&[pt(0, 1.0)], 0).is_empty());
        let wide = [pt(i64::MIN, 1.0), pt(0, 2.0), pt(i64::MAX, 3.0)];
        assert_eq!(downsample(&wide, 2).len(), 2);
        let same = [pt(5, 1.0), pt(5, 3.0), pt(5, 5.0)];
        assert_eq!(
            downsample(&same, 2),
            [Pt {
                t: 5,
                avg: 3.0,
                peak: 5.0,
                n: 3
            }]
        );
        let bad = [pt(0, f64::NAN), pt(1, 4.0), pt(2, f64::INFINITY)];
        assert_eq!(
            downsample(&bad, 1),
            [Pt {
                t: 1,
                avg: 4.0,
                peak: 4.0,
                n: 1
            }]
        );
        let markers = [marker(0), marker(1), marker(2)];
        assert_eq!(downsample(&markers, 1), [marker(0)]);
    }

    const PLOT: Rect = Rect {
        x: 20.0,
        y: 10.0,
        w: 800.0,
        h: 200.0,
    };
    const PCT: Scale = Scale {
        kb: None,
        top: 10000.0,
        mid: None,
    };

    /// Every coordinate of a layout, checked to be finite and inside the plot.
    fn check(lay: &Layout) {
        let xs = lay.gaps.iter().flat_map(|g| [g.0, g.1]);
        let pts = lay.runs.iter().flat_map(|r| r.avg.iter().chain(&r.peak));
        for x in xs.chain(pts.clone().map(|p| p.0)) {
            assert!(
                x.is_finite() && (PLOT.x..=PLOT.x + PLOT.w).contains(&x),
                "x {x}"
            );
        }
        for y in pts.map(|p| p.1) {
            assert!(
                y.is_finite() && (PLOT.y..=PLOT.y + PLOT.h).contains(&y),
                "y {y}"
            );
        }
    }

    fn odd_lists() -> Vec<Vec<Pt>> {
        let bad = [
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            -1.0,
            1.0e300,
            -0.0,
        ];
        vec![
            vec![],
            vec![pt(100, 5000.0)],
            vec![pt(100, 0.0)],
            vec![marker(100)],
            vec![marker(100), marker(100)],
            (0..50).map(|i| pt(i, 0.0)).collect(),
            (0..50).map(|_| pt(7, 2500.0)).collect(),
            bad.iter()
                .enumerate()
                .map(|(i, v)| pt(i as i64, *v))
                .collect(),
            bad.iter()
                .enumerate()
                .map(|(i, v)| Pt {
                    t: i as i64,
                    avg: 100.0,
                    peak: *v,
                    n: 1,
                })
                .collect(),
            vec![pt(i64::MIN, 1.0), pt(0, 2.0), pt(i64::MAX, 3.0)],
            vec![pt(i64::MAX, 1.0), pt(i64::MAX, 2.0)],
            vec![pt(9, 1.0), pt(3, 2.0), pt(6, 3.0), pt(3, 4.0)],
            vec![
                Pt {
                    t: 0,
                    avg: 1.0,
                    peak: 1.0,
                    n: u32::MAX,
                },
                pt(5, 2.0),
            ],
        ]
    }

    #[test]
    fn layout_is_finite_and_inside_for_odd_input() {
        let scales = [
            PCT,
            Scale {
                kb: None,
                top: 0.0,
                mid: None,
            },
            Scale {
                kb: None,
                top: f64::NAN,
                mid: Some(f64::INFINITY),
            },
            Scale {
                kb: None,
                top: 20.0 * MB,
                mid: Some(100.0 * KB),
            },
        ];
        for pts in odd_lists() {
            for s in scales {
                for step in [1, 60, 0, -5, i64::MAX, i64::MIN] {
                    check(&lay_out(PLOT, &pts, &s, step));
                }
            }
        }
    }

    #[test]
    fn empty_list_is_one_gap() {
        let lay = lay_out(PLOT, &[], &PCT, 1);
        assert!(lay.runs.is_empty());
        assert_eq!(lay.gaps, [(20.0, 820.0)]);
        // Markers alone say the same over their range.
        let lay = lay_out(PLOT, &[marker(0), marker(100)], &PCT, 1);
        assert!(lay.runs.is_empty());
        assert_eq!(lay.gaps, [(20.0, 820.0)]);
    }

    #[test]
    fn single_point_fills_the_width() {
        let lay = lay_out(PLOT, &[pt(100, 5000.0)], &PCT, 1);
        assert!(lay.gaps.is_empty());
        assert_eq!(lay.runs.len(), 1);
        assert_eq!(lay.runs[0].avg, [(20.0, 110.0), (820.0, 110.0)]);
    }

    #[test]
    fn zero_use_is_a_line_at_the_bottom_and_not_a_gap() {
        let pts: Vec<Pt> = (0..10).map(|i| pt(i, 0.0)).collect();
        let lay = lay_out(PLOT, &pts, &PCT, 1);
        assert!(lay.gaps.is_empty());
        assert_eq!(lay.runs.len(), 1);
        assert!(lay.runs[0].avg.iter().all(|p| p.1 == 210.0));
        assert_eq!(lay.runs[0].avg.first().map(|p| p.0), Some(20.0));
        assert_eq!(lay.runs[0].avg.last().map(|p| p.0), Some(820.0));
    }

    #[test]
    fn equal_timestamps_draw_one_step() {
        let pts = [pt(7, 2500.0), pt(7, 5000.0), pt(7, 7500.0)];
        let lay = lay_out(PLOT, &pts, &PCT, 1);
        check(&lay);
        assert_eq!(lay.runs.len(), 1);
        assert_eq!(lay.runs[0].avg.last(), Some(&(820.0, 60.0)));
    }

    #[test]
    fn a_hole_longer_than_a_step_is_a_gap() {
        // Recorded 0..=9 and 50..=99 at one row per second.
        let pts: Vec<Pt> = (0..100)
            .filter(|t| !(10..50).contains(t))
            .map(|t| pt(t, 1000.0))
            .collect();
        let lay = lay_out(PLOT, &pts, &PCT, 1);
        assert_eq!(lay.runs.len(), 2);
        assert_eq!(lay.gaps, [(100.0, 420.0)]);
        assert_eq!(lay.runs[0].avg.last().map(|p| p.0), Some(100.0));
        assert_eq!(lay.runs[1].avg.first().map(|p| p.0), Some(420.0));
        // One missed second is not a gap.
        let pts: Vec<Pt> = (0..100)
            .filter(|t| *t != 40)
            .map(|t| pt(t, 1000.0))
            .collect();
        let lay = lay_out(PLOT, &pts, &PCT, 1);
        assert!(lay.gaps.is_empty());
        assert_eq!(lay.runs.len(), 1);
    }

    #[test]
    fn markers_set_the_range() {
        // 3 hours shown, recorded only in the last 10 minutes.
        let mut pts = vec![marker(0)];
        pts.extend((10200..10800).map(|t| pt(t, 1000.0)));
        assert_eq!(time_range(&pts, 1), Some((0, 10800)));
        let lay = lay_out(PLOT, &pts, &PCT, 1);
        assert_eq!(lay.gaps.len(), 1);
        assert_eq!(lay.gaps[0].0, 20.0);
        // Not to scale: a narrow break, and the rest is for what was recorded.
        assert_eq!(lay.gaps[0].1, 20.0 + BREAK);
        // Recording stopped before the end of the range.
        let pts = [pt(0, 1.0), pt(1, 1.0), marker(10)];
        let lay = lay_out(PLOT, &pts, &PCT, 1);
        assert_eq!(lay.gaps, [(180.0, 820.0)]);
    }

    #[test]
    fn thin_joins_neighbors_but_no_gap() {
        let mut pts = vec![marker(0)];
        pts.extend((10..20).chain(25..30).map(|t| pt(t, t as f64)));
        let out = thin(&pts, 5, 1);
        let all: Vec<_> = out.iter().map(|p| (p.t, p.avg, p.peak, p.n)).collect();
        let expect = [
            (0, 0.0, 0.0, 0),
            (10, 12.0, 14.0, 5),
            (15, 17.0, 19.0, 5),
            (25, 27.0, 29.0, 5),
        ];
        assert_eq!(all, expect);
    }

    #[test]
    fn merged_points_have_no_false_gaps() {
        // 3 hours of one row per second, merged to 800 buckets of 13.5 s.
        let rows: Vec<Pt> = (0..10800).map(|t| pt(t, 1000.0)).collect();
        let pts = downsample(&rows, 800);
        let lay = lay_out(PLOT, &pts, &PCT, 1);
        assert!(lay.gaps.is_empty(), "{:?}", lay.gaps);
        assert_eq!(lay.runs.len(), 1);
        assert!(lay.merged);
        // The same with 20 minutes missing: one gap, a narrow one, in the right place.
        let rows: Vec<Pt> = (0..10800)
            .filter(|t| !(3600..4800).contains(t))
            .map(|t| pt(t, 1000.0))
            .collect();
        let lay = lay_out(PLOT, &downsample(&rows, 800), &PCT, 1);
        assert_eq!(lay.gaps.len(), 1);
        let (xa, xb) = lay.gaps[0];
        assert!(
            (xa - (20.0 + (800.0 - BREAK) * 3600.0 / 9600.0)).abs() < 1.5,
            "{xa}"
        );
        assert!((xb - xa - BREAK).abs() < 0.01, "{xb}");
        // Unmerged rows are not marked merged, at any level.
        let minutes: Vec<Pt> = (0..60)
            .map(|i| Pt {
                t: i * 60,
                avg: 1.0,
                peak: 2.0,
                n: 60,
            })
            .collect();
        assert!(!lay_out(PLOT, &minutes, &PCT, 60).merged);
    }

    #[test]
    fn peaks_are_a_second_stepped_line() {
        let row = |t, peak| Pt {
            t,
            avg: 1000.0,
            peak,
            n: 10,
        };
        let pts = [row(0, 5000.0), row(10, 5000.0), row(20, 1000.0)];
        let lay = lay_out(PLOT, &pts, &PCT, 1);
        assert!(lay.merged);
        let run = &lay.runs[0];
        assert_eq!(run.peak.len(), run.avg.len());
        assert_eq!(run.peak[0], (20.0, 110.0));
        assert_eq!(run.peak[5].1, run.avg[5].1);
        assert!(run.avg.iter().all(|p| p.1 == 190.0));
    }

    #[test]
    fn color_follows_the_value_not_the_shape() {
        let (accent, red) = (Color(0xFF00_8080), Color(0xFFFF_0000));
        let full = hues(&PCT, true, accent, red);
        assert_eq!(full[0], (0.0, red));
        assert!((full[1].0 - 0.4).abs() < 1e-6 && full[1].1 == accent);
        assert_eq!(full[2], (1.0, accent));
        // A scale that tops out at 80% reaches half way to red at its top, at 60% as before.
        let s80 = Scale {
            kb: None,
            top: 8000.0,
            mid: None,
        };
        let part = hues(&s80, true, accent, red);
        assert_eq!(part[0], (0.0, Color(0xFF80_4040)));
        assert!((part[1].0 - 0.25).abs() < 1e-6);
        // Below 60% there is no red, and never for measures without a fixed range.
        let s50 = Scale {
            kb: None,
            top: 5000.0,
            mid: None,
        };
        assert!(hues(&s50, true, accent, red).iter().all(|s| s.1 == accent));
        assert!(hues(&PCT, false, accent, red).iter().all(|s| s.1 == accent));
        for top in [f64::NAN, f64::INFINITY, -1.0, 0.0] {
            let odd = hues(
                &Scale {
                    kb: None,
                    top,
                    mid: None,
                },
                true,
                accent,
                red,
            );
            assert!(odd.iter().all(|s| (0.0..=1.0).contains(&s.0)), "{top}");
            assert!(odd.windows(2).all(|w| w[0].0 <= w[1].0), "{top}");
        }
    }

    /// Contrast of two colors, from 1 to 21.
    pub(crate) fn contrast(a: Color, b: Color) -> f64 {
        let light = |c: Color| {
            let of = |shift: u32, part: f64| {
                let v = f64::from(c.0 >> shift & 0xFF) / 255.0;
                let v = if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                };
                v * part
            };
            of(16, 0.2126) + of(8, 0.7152) + of(0, 0.0722) + 0.05
        };
        let (a, b) = (light(a), light(b));
        a.max(b) / a.min(b)
    }

    #[test]
    fn a_temperature_has_one_color_on_every_scale() {
        for mode in [Mode::Light, Mode::Dark] {
            let t = resolve(mode, Accent::Teal);
            let tones = if t.dark { HEAT_DARK } else { HEAT_LIGHT };
            let at = |v| heat(v, 950.0, &t);
            assert_eq!([at(0.0), at(400.0)], [tones[0]; 2]);
            assert_eq!(at(675.0), tones[1]);
            assert_eq!([at(950.0), at(1300.0)], [tones[2]; 2]);
            for v in (0..130).map(|v| f64::from(v) * 10.0) {
                for ground in [t.bg_top, t.bg_bottom] {
                    let seen = contrast(at(v), ground);
                    assert!(seen >= 4.5, "{v} has {seen}");
                }
            }
            // What the brush has at the height of a value is the color of that value.
            for (low, top) in [(200.0, 1000.0), (0.0, 600.0), (0.0, 1200.0)] {
                let hues = heat_hues(low, top, 950.0, &t);
                assert!(hues.is_sorted_by(|a, b| a.0 < b.0));
                assert_eq!((hues[0].0, hues[hues.len() - 1].0), (0.0, 1.0));
                for v in [250.0, 390.0, 520.0, 590.0] {
                    let place = ((top - v) / (top - low)) as f32;
                    let next = hues.iter().position(|h| h.0 >= place).unwrap();
                    let (a, b) = (hues[next - 1], hues[next]);
                    let got = mix(a.1, b.1, (place - a.0) / (b.0 - a.0));
                    for shift in [0, 8, 16] {
                        let of = |c: Color| (c.0 >> shift & 0xFF) as i32;
                        assert!((of(got) - of(at(v))).abs() <= 2, "{v} of {low} to {top}");
                    }
                }
            }
            // The lowest limit there can be still leaves room for the way to it.
            assert_eq!(heat(400.0, 400.0, &t), tones[2]);
            assert_eq!(heat(300.0, 400.0, &t), tones[0]);
        }
    }

    #[test]
    fn a_line_of_temperatures_has_its_own_scale_and_gaps() {
        let p = [pt(0, 450.0), pt(1, 500.0), pt(5, 600.0)];
        let steps = [
            (10.0, 20.0, &p[0]),
            (20.0, 30.0, &p[1]),
            (50.0, 60.0, &p[2]),
        ];
        assert_eq!(heat_scale(&steps, 950.0), (200.0, 1000.0));
        assert_eq!(heat_scale(&[], 700.0), (200.0, 800.0));
        let odd = [pt(0, 150.0), pt(1, 1010.0), pt(2, f64::INFINITY)];
        let all: Vec<_> = odd.iter().map(|p| (0.0, 1.0, p)).collect();
        assert_eq!(heat_scale(&all[..2], 950.0), (0.0, 1100.0));
        assert_eq!(heat_scale(&all, 950.0), (0.0, 1200.0));

        let plot = Rect {
            x: 0.0,
            y: 100.0,
            w: 100.0,
            h: 80.0,
        };
        let y = |v| heat_y(plot, (200.0, 1000.0), v);
        assert_eq!([y(200.0), y(600.0), y(1000.0)], [180.0, 140.0, 100.0]);
        assert_eq!([y(0.0), y(2000.0), y(f64::NAN)], [180.0, 100.0, 180.0]);
        let runs = heat_runs(&steps, |v| v as f32, false);
        assert_eq!(
            runs,
            [
                vec![(10.0, 450.0), (15.0, 450.0), (25.0, 500.0), (30.0, 500.0)],
                vec![(50.0, 600.0), (60.0, 600.0)],
            ]
        );
        // Close together: one point with the average, or with the highest peak.
        let high = Pt {
            peak: 700.0,
            ..p[1]
        };
        let near = [(0.0, 0.5, &p[0]), (0.5, 1.0, &high), (1.0, 5.0, &p[2])];
        let of = |peaks| heat_runs(&near, |v| v as f32, peaks);
        let ends = |a, b| vec![vec![(0.0, a), (0.5, a), (3.0, b), (5.0, b)]];
        assert_eq!(of(false), ends(475.0, 600.0));
        assert_eq!(of(true), ends(700.0, 600.0));

        // A slow wave needs few points, and is still where it was.
        let wave: Vec<_> = (0..700)
            .map(|i| (i as f32, 50.0 + 40.0 * (i as f32 / 60.0).sin()))
            .collect();
        let few = straightened(&wave);
        assert!(few.len() < 120, "{}", few.len());
        for (x, y) in wave {
            let i = few.partition_point(|p| p.0 < x).max(1);
            let (a, b) = (few[i - 1], few[i]);
            let at = a.1 + (b.1 - a.1) * (x - a.0) / (b.0 - a.0);
            assert!((at - y).abs() < 0.4, "{x}: {at} for {y}");
        }
    }

    #[test]
    fn corners_are_rounded_only_where_there_is_room() {
        let step = [(0.0, 10.0), (20.0, 10.0), (20.0, 30.0), (40.0, 30.0)];
        let out = round_corners(&step, 3.0);
        assert_eq!(out.len(), 8);
        assert_eq!(out[0], (0.0, 10.0));
        assert_eq!(out[1], (17.0, 10.0));
        assert_eq!(out[3], (20.0, 13.0));
        assert_eq!(out[7], (40.0, 30.0));
        // Steps under a pixel wide, as in a graph of 1200 points, are left alone.
        let fine = [(0.0, 10.0), (0.6, 10.0), (0.6, 30.0), (1.2, 30.0)];
        assert_eq!(round_corners(&fine, 3.0), fine);
        // A doubled point has no room either.
        let doubled = [(0.0, 0.0), (0.0, 0.0), (9.0, 0.0), (9.0, 9.0)];
        assert_eq!(round_corners(&doubled, 3.0).len(), 6);
        assert!(round_corners(&[], 3.0).is_empty());
    }

    #[test]
    fn plot_leaves_room_for_labels_unless_mini() {
        let full = plot_rect(Rect {
            x: 20.0,
            y: 105.0,
            w: 813.0,
            h: 300.0,
        });
        assert_eq!(
            full,
            Rect {
                x: 20.0,
                y: 113.0,
                w: 745.0,
                h: 284.0
            }
        );
        let mini = plot_rect(Rect {
            x: 0.0,
            y: 0.0,
            w: 60.0,
            h: 20.0,
        });
        assert_eq!(
            mini,
            Rect {
                x: 1.0,
                y: 1.0,
                w: 58.0,
                h: 18.0
            }
        );
        assert_eq!(label(Measure::Cpu, 6500.0), "65%");
        assert_eq!(label(Measure::Cpu, 0.0), "0%");
        assert_eq!(label(Measure::Net, 20.0 * MB), "20 MB/s");
        assert_eq!(label(Measure::Net, 0.0), "0");
        assert_eq!(label(Measure::Procs, 500.0), "500");
        assert_eq!(label(Measure::Procs, f64::NAN), "0");
    }

    // Pictures, speed and paints with a real target.

    /// Repeatable noise from 0 to 1.
    struct Noise(u64);

    impl Noise {
        fn next(&mut self) -> f64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 40) as f64 / (1u64 << 24) as f64
        }
    }

    /// `n` seconds of CPU use: idle, then a busy stretch that reaches the red part.
    fn cpu_points(n: i64) -> Vec<Pt> {
        let mut noise = Noise(7);
        (0..n)
            .map(|i| {
                let f = i as f64 / n as f64;
                let busy = (0.55..0.9).contains(&f);
                let v = if busy {
                    if noise.next() < 0.3 {
                        4500.0 + 1500.0 * noise.next()
                    } else {
                        8800.0 + 1100.0 * noise.next()
                    }
                } else {
                    300.0 + 900.0 * noise.next()
                };
                pt(1_800_000_000 + i, v)
            })
            .collect()
    }

    fn net_points(n: i64) -> Vec<Pt> {
        let mut noise = Noise(11);
        (0..n)
            .map(|i| {
                let v = if i == n * 3 / 5 {
                    19.0 * MB
                } else if noise.next() < 0.15 {
                    (40.0 + 60.0 * noise.next()) * KB
                } else {
                    (8.0 + 30.0 * noise.next()) * KB
                };
                pt(1_800_000_000 + i, v)
            })
            .collect()
    }

    /// 3 hours at one row per second: nothing for the first 100 minutes, then recording
    /// with a 15 minute hole, with zero use on both sides of the hole.
    fn gap_points() -> Vec<Pt> {
        let mut noise = Noise(3);
        let mut pts = vec![marker(1_800_000_000)];
        for i in 6000..10800i64 {
            if (8000..8900).contains(&i) {
                continue;
            }
            let quiet = (7400..8000).contains(&i) || (8900..9300).contains(&i);
            let v = if quiet {
                0.0
            } else {
                1500.0 + 2500.0 * noise.next()
            };
            pts.push(pt(1_800_000_000 + i, v));
        }
        pts
    }

    /// 30 days of 5-minute rows with a daily rhythm and short peaks.
    fn month_points() -> Vec<Pt> {
        let mut noise = Noise(5);
        (0..8640i64)
            .map(|i| {
                let day = ((i % 288) as f64 / 288.0 * std::f64::consts::TAU)
                    .sin()
                    .max(0.0);
                let avg = 600.0 + 3800.0 * day * (0.6 + 0.4 * noise.next());
                let peak = if noise.next() < 0.03 {
                    9000.0 + 900.0 * noise.next()
                } else {
                    avg * 1.3
                };
                Pt {
                    t: 1_800_000_000 + i * 300,
                    avg,
                    peak,
                    n: 300,
                }
            })
            .collect()
    }

    const PANEL: (u32, u32) = (853, 340);
    const GRAPH: Rect = Rect {
        x: 20.0,
        y: 30.0,
        w: 813.0,
        h: 300.0,
    };

    fn title(g: &mut Gfx, t: &Theme, text: &str) {
        let (w, h) = (PANEL.0 as f32, PANEL.1 as f32);
        g.begin(t.bg_bottom);
        g.gradient_fill(
            &[(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)],
            t.bg_top,
            t.bg_bottom,
        );
        let at = Rect {
            x: 20.0,
            y: 6.0,
            w: w - 40.0,
            h: 20.0,
        };
        g.text(
            text,
            at,
            Font {
                size: 13,
                weight: 500,
            },
            t.text,
            Align::Left,
        );
    }

    /// One panel per case, for light and dark at 100% and 150%.
    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn graph_visual() {
        let cpu = cpu_points(300);
        let net = net_points(300);
        let gap = downsample(&gap_points(), 745);
        let month = downsample(&month_points(), 745);
        let idle: Vec<Pt> = (0..300).map(|i| pt(i, 0.0)).collect();
        for (mode, name) in [(Mode::Light, "light"), (Mode::Dark, "dark")] {
            for zoom in [100u32, 150] {
                let t = resolve(mode, Accent::Teal);
                let shot = |case: &str, text: &str, paint: &dyn Fn(&mut Gfx)| {
                    let (w, h) = (PANEL.0 * zoom / 100, PANEL.1 * zoom / 100);
                    let mut g = Gfx::offscreen(w, h, 96.0 * zoom as f32 / 100.0).expect("gfx");
                    title(&mut g, &t, text);
                    paint(&mut g);
                    assert!(!g.end(), "{case}: lost target");
                    let path = out_dir().join(format!("graph-{name}-{zoom}-{case}.bmp"));
                    g.save_bmp(&path);
                    println!("{}", path.display());
                };
                shot(
                    "cpu",
                    "CPU, live 5 minutes, 300 points, blending to red above 60%",
                    &|g| {
                        draw(
                            g,
                            GRAPH,
                            &cpu,
                            &scale(&cpu, Measure::Cpu),
                            Measure::Cpu,
                            1,
                            &t,
                        );
                    },
                );
                shot(
                    "net",
                    "Net, 300 points, one 19 MB/s spike: two-part scale",
                    &|g| {
                        draw(
                            g,
                            GRAPH,
                            &net,
                            &scale(&net, Measure::Net),
                            Measure::Net,
                            1,
                            &t,
                        );
                    },
                );
                shot(
                    "gap",
                    "CPU, 3 hours: not recording, use, zero use, a 15 minute gap, zero use, use",
                    &|g| {
                        draw(
                            g,
                            GRAPH,
                            &gap,
                            &scale(&gap, Measure::Cpu),
                            Measure::Cpu,
                            1,
                            &t,
                        );
                    },
                );
                shot(
                    "month",
                    "CPU, 30 days of 5-minute rows merged to 745 points, with a peak area",
                    &|g| {
                        draw(
                            g,
                            GRAPH,
                            &month,
                            &scale(&month, Measure::Cpu),
                            Measure::Cpu,
                            300,
                            &t,
                        );
                    },
                );
                shot(
                    "small",
                    "Empty, single point, all zero, equal timestamps, zoomed steps, mini graphs",
                    &|g| {
                        let cell = |i: usize| Rect {
                            x: 20.0 + 272.0 * (i % 3) as f32,
                            y: 30.0 + 150.0 * (i / 3) as f32,
                            w: 262.0,
                            h: 110.0,
                        };
                        let cases: [(&[Pt], Measure); 5] = [
                            (&[], Measure::Cpu),
                            (&[pt(5, 4200.0)], Measure::Cpu),
                            (&idle, Measure::Net),
                            (&[pt(7, 2500.0), pt(7, 5000.0), pt(7, 7500.0)], Measure::Mem),
                            (&cpu[150..180], Measure::Cpu),
                        ];
                        for (i, (pts, measure)) in cases.into_iter().enumerate() {
                            g.rrect(cell(i), 6.0, Some(t.card), None);
                            draw(g, cell(i), pts, &scale(pts, measure), measure, 1, &t);
                        }
                        // List rows: 40 px high with a mini graph and a value pill.
                        let minis: [&[Pt]; 4] = [&cpu, &net, &gap, &[]];
                        for (i, pts) in minis.into_iter().enumerate() {
                            let y = 180.0 + 40.0 * i as f32;
                            let measure = if i == 1 { Measure::Net } else { Measure::Cpu };
                            let at = Rect {
                                x: 564.0 + 100.0,
                                y: y + 10.0,
                                w: 70.0,
                                h: 20.0,
                            };
                            draw(g, at, pts, &scale(pts, measure), measure, 1, &t);
                            g.rrect(
                                Rect {
                                    x: 744.0,
                                    y: y + 6.0,
                                    w: 60.0,
                                    h: 28.0,
                                },
                                14.0,
                                Some(t.value_pill),
                                None,
                            );
                        }
                    },
                );
            }
        }
    }

    /// Paints every odd list with every measure. Nothing may panic or lose the target.
    #[test]
    #[ignore = "needs Direct2D"]
    fn graph_paints_odd_input() {
        let t = resolve(Mode::Dark, Accent::Teal);
        let mut g = Gfx::offscreen(PANEL.0, PANEL.1, 96.0).expect("gfx");
        let rects = [
            GRAPH,
            Rect {
                x: 0.0,
                y: 0.0,
                w: 60.0,
                h: 20.0,
            },
            Rect {
                x: 0.0,
                y: 0.0,
                w: 0.0,
                h: 300.0,
            },
            Rect {
                x: -5000.0,
                y: -5000.0,
                w: 1.0e9,
                h: 1.0e9,
            },
            Rect {
                x: f32::NAN,
                y: 0.0,
                w: 813.0,
                h: 300.0,
            },
            Rect {
                x: 0.0,
                y: 0.0,
                w: f32::INFINITY,
                h: 300.0,
            },
            Rect {
                x: 0.0,
                y: 0.0,
                w: 813.0,
                h: -300.0,
            },
            Rect {
                x: 0.0,
                y: 0.0,
                w: 0.4,
                h: 0.4,
            },
        ];
        let scales = [
            PCT,
            Scale {
                kb: None,
                top: f64::NAN,
                mid: Some(-1.0),
            },
            Scale {
                kb: None,
                top: 0.0,
                mid: None,
            },
        ];
        let mut lists = odd_lists();
        lists.push((0..100_000).map(|i| pt(i, (i % 9000) as f64)).collect());
        let mut paints = 0;
        for pts in &lists {
            for measure in [
                Measure::Cpu,
                Measure::Mem,
                Measure::Disk,
                Measure::Gpu,
                Measure::Net,
                Measure::Procs,
            ] {
                g.begin(t.bg_top);
                for r in rects {
                    for s in scales.into_iter().chain([scale(pts, measure)]) {
                        for step in [1, 300, 0, i64::MIN] {
                            draw(&mut g, r, pts, &s, measure, step, &t);
                            paints += 1;
                        }
                    }
                }
                assert!(
                    !g.end(),
                    "target lost with {measure:?} and {} points",
                    pts.len()
                );
            }
        }
        // Outside a frame it draws nothing.
        draw(&mut g, GRAPH, &lists[1], &PCT, Measure::Cpu, 1, &t);
        assert!(!g.end());
        println!("{paints} paints, none lost the target");
    }

    /// Median time of a whole frame with a full-width graph, in a real window.
    #[test]
    #[ignore = "opens a window and measures speed: run with --release"]
    fn graph_speed() {
        let t = resolve(Mode::Light, Accent::Teal);
        let window = TestWindow::new(853, 959);
        let mut g = Gfx::new(window.0, 96.0).expect("gfx");
        let graph = Rect {
            x: 20.0,
            y: 105.0,
            w: 813.0,
            h: 300.0,
        };
        let month = month_points();
        let lists = [
            (
                "300 points, live CPU reaching the red part",
                cpu_points(300),
                1,
            ),
            (
                "1200 points, live CPU reaching the red part",
                cpu_points(1200),
                1,
            ),
            (
                "300 points, merged with a peak area",
                downsample(&month, 300),
                300,
            ),
            (
                "1200 points, merged with a peak area",
                downsample(&month, 1200),
                300,
            ),
        ];
        let mut empty = Vec::new();
        for _ in 0..200 {
            let start = Instant::now();
            g.begin(t.bg_top);
            assert!(!g.end());
            empty.push(start.elapsed().as_secs_f64() * 1e3);
            pump();
        }
        println!("frame with nothing drawn: median {:.2} ms", median(empty));
        for (name, pts, step) in &lists {
            let s = scale(pts, Measure::Cpu);
            let (mut whole, mut graph_only) = (Vec::new(), Vec::new());
            let plot = plot_rect(graph);
            let wide = plot.w / pts.len() as f32;
            let warm: Vec<Pt> = (0..pts.len() as i64)
                .map(|i| Pt {
                    peak: 800.0,
                    // Up and down eight times: heat does not jump.
                    ..pt(
                        i,
                        600.0 + 200.0 * (i as f64 / pts.len() as f64 * 50.0).sin(),
                    )
                })
                .collect();
            let steps: Vec<_> = (warm.iter().enumerate())
                .map(|(i, p)| (plot.x + i as f32 * wide, plot.x + (i + 1) as f32 * wide, p))
                .collect();
            let mut line_only = Vec::new();
            for frame in 0..440 {
                // Every other frame has the line, so both see the same load of the PC.
                let line = frame % 2 == 1;
                let start = Instant::now();
                g.begin(t.bg_top);
                let drawing = Instant::now();
                draw(&mut g, graph, pts, &s, Measure::Cpu, *step, &t);
                let drawn = drawing.elapsed();
                if line {
                    let scale = heat_scale(&steps, 950.0);
                    draw_temp(&mut g, graph, &steps, scale, 950.0, *step > 1, &t);
                }
                assert!(!g.end());
                // The first frames build caches.
                if frame >= 40 && line {
                    line_only.push(start.elapsed().as_secs_f64() * 1e3);
                } else if frame >= 40 {
                    whole.push(start.elapsed().as_secs_f64() * 1e3);
                    graph_only.push(drawn.as_secs_f64() * 1e3);
                }
                pump();
            }
            whole.sort_by(f64::total_cmp);
            println!(
                "{name}: frame median {:.2} ms, 95th percentile {:.2} ms; graph calls alone {:.2} ms",
                whole[whole.len() / 2],
                whole[whole.len() * 95 / 100],
                median(graph_only)
            );
            // The quarter that other programs disturbed least.
            line_only.sort_by(f64::total_cmp);
            let more = line_only[line_only.len() / 4] - whole[whole.len() / 4];
            println!("    with a line of temperatures: {more:.2} ms more");
        }
    }
}
