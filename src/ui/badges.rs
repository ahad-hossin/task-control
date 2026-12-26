//! Badges of events above the graph. E7. Stub: there is no such row.
//!
//! A part of the Monitor screen: how the parts work together is in `monitor.rs`. Widget IDs and
//! actions from `monitor::BADGE_IDS`. Ask with `Monitor::ask` or `ask_db` and `Part::Badges`.

use crate::recorder::Reply;
use crate::ui::gfx::{Gfx, Rect};
use crate::ui::monitor::{Monitor, View};
use crate::ui::theme::Theme;
use crate::ui::widgets::{Event, Ui};

/// `m.view` has changed from `old`.
pub fn view_changed(_m: &mut Monitor, _old: &View) {}

/// True when the screen must be redrawn. For a `Key`, also that nobody else shall use it.
pub fn on_event(_m: &mut Monitor, _ev: &Event) -> bool {
    false
}

/// The answer to a request of this file. True when the screen must be redrawn.
pub fn on_reply(_m: &mut Monitor, _id: u64, _reply: Reply) -> bool {
    false
}

/// Whether the row has a place on the screen.
pub fn shown(_m: &Monitor) -> bool {
    false
}

/// Draws into `Layout::badges`, after the graph and not in the per-core view.
pub fn draw(_m: &mut Monitor, _g: &mut Gfx, _ui: &mut Ui, _r: Rect, _t: &Theme) {}
