//! Controller window: tray, hotkey, power, clock, Explorer restart, show/hide. T13.

pub mod fmt;
pub mod gfx;
pub mod graph;
pub mod icons;
pub mod list;
pub mod monitor;
pub mod theme;
pub mod timebar;
pub mod uia;
pub mod widgets;
pub mod window;

use std::sync::Arc;

use windows::Win32::UI::WindowsAndMessaging::WM_APP;

use crate::recorder::Shared;
use crate::single::Guard;

/// Posted to `Shared::ui_hwnd` by the sampler after each row.
pub const WM_TICK: u32 = WM_APP + 1;
/// Posted when `Shared::notices` has a new entry.
pub const WM_NOTICE: u32 = WM_APP + 2;
/// Posted by the writer when `Shared::replies` has a new entry.
pub const WM_QUERY_DONE: u32 = WM_APP + 3;

/// Runs the controller window until Exit and returns the exit code. `dpi_override` comes from `--dpi`.
pub fn run_message_loop(_shared: Arc<Shared>, _guard: &Guard, _dpi_override: Option<u32>) -> i32 {
    todo!()
}
