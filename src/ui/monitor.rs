//! Monitor screen layout, tabs, details line, view state. T16.

use std::sync::Arc;

use crate::model::{Measure, SysVals};
use crate::recorder::Shared;
use crate::ui::gfx::{Gfx, Rect};
use crate::ui::theme::Theme;
use crate::ui::timebar::Range;
use crate::ui::widgets::{Event, Ui};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct View {
    pub measure: Measure,
    pub range: Range,
    /// Pinned moment, Unix seconds.
    pub pinned: Option<i64>,
    /// Selected device ID; `None` is all devices.
    pub device: Option<u32>,
}

/// Screen rectangles in DIPs.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Layout {
    pub banner: Rect,
    pub tabs: Rect,
    pub graph: Rect,
    pub time_labels: Rect,
    pub time_controls: Rect,
    pub search: Rect,
    pub list: Rect,
}

pub struct Monitor {
    pub shared: Arc<Shared>,
    pub view: View,
}

impl Monitor {
    pub fn new(_shared: Arc<Shared>) -> Monitor {
        todo!()
    }

    /// Draws the screen into `r` and adds its widgets to `ui`.
    pub fn draw(&mut self, _g: &mut Gfx, _ui: &mut Ui, _r: Rect, _theme: &Theme) {
        todo!()
    }

    /// True when the screen must be redrawn.
    pub fn on_event(&mut self, _ev: &Event) -> bool {
        todo!()
    }
}

/// `w` and `h` are the content area in DIPs.
pub fn layout(_w: f32, _h: f32) -> Layout {
    todo!()
}

/// Text on a tab. `None` when the source is off, which hides the tab.
pub fn tab_value(_measure: Measure, _sys: &SysVals) -> Option<String> {
    todo!()
}
