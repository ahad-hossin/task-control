//! Downsampling, scale and graph drawing. T15.

use crate::model::Measure;
use crate::ui::gfx::{Gfx, Rect};
use crate::ui::theme::Theme;

/// One graph point. `avg` and `peak` are in the column's unit; `n` is the seconds of recording covered.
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
}

impl Scale {
    /// Height of `v` as a fraction: 0 is the bottom of the graph, 1 the top.
    pub fn y(&self, _v: f64) -> f32 {
        todo!()
    }
}

/// At most `n` points, merged by equal time buckets.
pub fn downsample(_pts: &[Pt], _n: usize) -> Vec<Pt> {
    todo!()
}

pub fn scale(_pts: &[Pt], _measure: Measure) -> Scale {
    todo!()
}

/// `step` is the level's seconds per row, used to find gaps.
pub fn draw(
    _g: &mut Gfx,
    _r: Rect,
    _pts: &[Pt],
    _scale: &Scale,
    _measure: Measure,
    _step: i64,
    _theme: &Theme,
) {
    todo!()
}
