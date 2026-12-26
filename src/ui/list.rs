//! App list, search, sort, pause, mini graphs. T18.
//!
//! The functions below are called by `Monitor`; when and in which order is in `monitor.rs`.

use crate::apps::AppKind;
use crate::recorder::Reply;
use crate::ui::gfx::{Gfx, Rect};
use crate::ui::monitor::{Monitor, View};
use crate::ui::theme::Theme;
use crate::ui::widgets::{Event, Ui};

/// Height of a row at every window size.
pub const ROW_H: f32 = 40.0;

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

/// What the list keeps between frames: `Monitor::list`.
#[derive(Default)]
pub struct State {}

/// Ties are broken by name. Rows without a publisher go last.
pub fn sort_rows(rows: &mut [RowVm], by: SortBy) {
    rows.sort_by_cached_key(|r| {
        let (group, text) = match by {
            SortBy::Measure => (u64::MAX - r.value, String::new()),
            SortBy::Publisher => (
                u64::from(r.publisher.is_empty()),
                r.publisher.to_lowercase(),
            ),
            SortBy::AppType => (r.kind as u64, String::new()),
        };
        (group, text, r.name.to_lowercase())
    });
}

/// Rows whose name, publisher or path contains `query`, without case.
pub fn filter<'a>(rows: &'a [RowVm], query: &str) -> Vec<&'a RowVm> {
    let query = query.to_lowercase();
    let has = |s: &str| s.to_lowercase().contains(&query);
    rows.iter()
        .filter(|r| has(&r.name) || has(&r.publisher) || has(&r.path))
        .collect()
}

/// The rows, in `r`. The search and sort line above them is `Monitor::layout.search`.
pub fn draw(_m: &mut Monitor, _g: &mut Gfx, _ui: &mut Ui, _r: Rect, _theme: &Theme) {}

/// True when the screen must be redrawn. For a `Key`, also that nobody else shall use it.
pub fn on_event(_m: &mut Monitor, _ev: &Event) -> bool {
    false
}

/// The answer to a query asked with `Part::List`. True when the screen must be redrawn.
pub fn on_reply(_m: &mut Monitor, _id: u64, _reply: Reply) -> bool {
    false
}

/// `m.view` has changed from `old`, whoever changed it.
pub fn view_changed(_m: &mut Monitor, _old: &View) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, publisher: &str, kind: AppKind, value: u64) -> RowVm {
        RowVm {
            app: 0,
            name: name.into(),
            publisher: publisher.into(),
            path: format!(r"C:\Apps\{name}.exe"),
            kind,
            value,
            procs: 1,
            running: true,
        }
    }

    #[test]
    fn rows_sort_and_filter() {
        let mut rows = [
            row("b", "", AppKind::Windows, 5),
            row("Chrome", "Google LLC", AppKind::Background, 50),
            row("MicroCalc", "acme", AppKind::App, 5),
        ];
        let names = |rows: &[RowVm]| rows.iter().map(|r| r.name.clone()).collect::<Vec<_>>();
        sort_rows(&mut rows, SortBy::Measure);
        assert_eq!(names(&rows), ["Chrome", "b", "MicroCalc"]);
        sort_rows(&mut rows, SortBy::Publisher);
        assert_eq!(names(&rows), ["MicroCalc", "Chrome", "b"]);
        sort_rows(&mut rows, SortBy::AppType);
        assert_eq!(names(&rows), ["MicroCalc", "Chrome", "b"]);
        assert_eq!(filter(&rows, "MICRO").len(), 1);
        assert_eq!(filter(&rows, "google")[0].name, "Chrome");
        assert_eq!(filter(&rows, "").len(), 3);
    }
}
