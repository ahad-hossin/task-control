//! The period before, as a thin line behind the graph. A part of Monitor.

use crate::recorder::Reply;
use crate::ui::gfx::{Gfx, Rect};
use crate::ui::graph::Scale;
use crate::ui::monitor::{Item, Monitor, View};
use crate::ui::theme::Theme;
use crate::ui::widgets::{Event, MenuItem};

#[derive(Default)]
pub struct State;

pub fn view_changed(_m: &mut Monitor, _old: &View) {}

pub fn on_event(_m: &mut Monitor, _ev: &Event) -> bool {
    false
}

pub fn on_reply(_m: &mut Monitor, _id: u64, _reply: Reply) -> bool {
    false
}

/// The scale that fits both lines.
pub fn scale(_m: &Monitor, scale: Scale) -> Scale {
    scale
}

/// Drawn before the graph, so that it lies behind it.
pub fn draw(_m: &Monitor, _g: &mut Gfx, _r: Rect, _scale: &Scale, _t: &Theme) {}

/// The fact: how much more or less than the period before.
pub fn item(_m: &Monitor) -> Option<Item> {
    None
}

/// The line "Compare with the time before" of the menu "More".
pub fn menu_item(_m: &Monitor) -> Option<MenuItem> {
    None
}
