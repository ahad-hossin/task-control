//! Period button, time menu, range slider, zoom, pin, tooltip. T17.

use crate::ui::gfx::{Gfx, Rect};
use crate::ui::monitor::Monitor;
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

pub fn draw(_m: &Monitor, _g: &mut Gfx, _ui: &mut Ui, _r: Rect, _theme: &Theme) {
    todo!()
}

/// True when the screen must be redrawn.
pub fn on_event(_m: &mut Monitor, _ev: &Event) -> bool {
    todo!()
}
