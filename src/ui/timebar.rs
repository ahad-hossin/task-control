//! Period button, time menu, range slider, zoom, pin, tooltip. T17.
//!
//! The functions below are called by `Monitor`; when and in which order is in `monitor.rs`.

use crate::recorder::Reply;
use crate::ui::gfx::{Gfx, Rect};
use crate::ui::monitor::{Monitor, View};
use crate::ui::theme::Theme;
use crate::ui::widgets::{Event, Ui};

/// Visible time range. Times are Unix seconds UTC.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Range {
    /// The last `secs` seconds, following the clock.
    Live(i64),
    /// From and to.
    Fixed(i64, i64),
}

/// What the time bar keeps between frames: `Monitor::timebar`.
#[derive(Default)]
pub struct State {}

/// The controls, in `r`. `Monitor::layout` has the other rectangles of the screen.
pub fn draw(_m: &mut Monitor, _g: &mut Gfx, _ui: &mut Ui, _r: Rect, _theme: &Theme) {}

/// What lies over the rest of the screen `r`, such as the tooltip. Drawn last.
pub fn draw_over(_m: &mut Monitor, _g: &mut Gfx, _ui: &mut Ui, _r: Rect, _theme: &Theme) {}

/// True when the screen must be redrawn. For a `Key`, also that nobody else shall use it.
pub fn on_event(_m: &mut Monitor, _ev: &Event) -> bool {
    false
}

/// The answer to a query asked with `Part::Timebar`. True when the screen must be redrawn.
pub fn on_reply(_m: &mut Monitor, _id: u64, _reply: Reply) -> bool {
    false
}

/// `m.view` has changed from `old`, whoever changed it.
pub fn view_changed(_m: &mut Monitor, _old: &View) {}
