//! Temp and Power tabs. P6. Stub: they have the ordinary graph and no details.
//!
//! A part of the Monitor screen: how the parts work together is in `monitor.rs`. Widget IDs and
//! actions from `monitor::POWER_IDS`. Ask with `Monitor::ask` or `ask_db` and `Part::Power`.

use crate::recorder::Reply;
use crate::ui::gfx::{Gfx, Rect};
use crate::ui::monitor::{Item, Monitor, View};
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

/// Draws the graph of the Power tab into `r`. False when the ordinary one shall be drawn.
pub fn draw_graph(_m: &mut Monitor, _g: &mut Gfx, _ui: &mut Ui, _r: Rect, _t: &Theme) -> bool {
    false
}

/// The details line of the Temp and Power tabs.
pub fn items(_m: &Monitor) -> Vec<Item> {
    Vec::new()
}

/// ID, which is the action too, and text of the button before that line.
pub fn button(_m: &Monitor) -> Option<(u32, &'static str)> {
    None
}
