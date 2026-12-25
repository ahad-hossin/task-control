//! Screen reader provider over the widget list. T19.

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};

use crate::ui::widgets::Ui;

/// Answers `WM_GETOBJECT`. `None` means the caller passes the message to `DefWindowProcW`.
pub fn handle_getobject(
    _hwnd: HWND,
    _wparam: WPARAM,
    _lparam: LPARAM,
    _ui: &Ui,
) -> Option<LRESULT> {
    todo!()
}

/// Releases every provider of the window. Called from `WM_NCDESTROY`.
pub fn disconnect(_hwnd: HWND) {
    todo!()
}
