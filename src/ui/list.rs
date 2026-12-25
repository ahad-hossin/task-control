//! App list, search, sort, pause, mini graphs. T18.

use crate::apps::AppKind;
use crate::ui::gfx::{Gfx, Rect};
use crate::ui::monitor::Monitor;
use crate::ui::theme::Theme;
use crate::ui::widgets::{Event, Ui};

/// One list row.
#[derive(Clone, PartialEq, Debug)]
pub struct RowVm {
    pub app: u32,
    pub name: String,
    pub publisher: String,
    pub path: String,
    pub kind: AppKind,
    /// Value for the current tab, in that measure's unit.
    pub value: u64,
    pub procs: u32,
    pub running: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortBy {
    /// Current measure, descending.
    Measure,
    Publisher,
    AppType,
}

pub fn sort_rows(_rows: &mut [RowVm], _by: SortBy) {
    todo!()
}

/// Rows whose name, publisher or path contains `query`, without case.
pub fn filter<'a>(_rows: &'a [RowVm], _query: &str) -> Vec<&'a RowVm> {
    todo!()
}

pub fn draw(_m: &Monitor, _g: &mut Gfx, _ui: &mut Ui, _r: Rect, _theme: &Theme) {
    todo!()
}

/// True when the screen must be redrawn.
pub fn on_event(_m: &mut Monitor, _ev: &Event) -> bool {
    todo!()
}
