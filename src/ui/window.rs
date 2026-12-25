//! Main window lifetime, title bar, hit test, scaling, input routing. T14.

use std::sync::Arc;

use windows::core::Result;
use windows::Win32::Foundation::HWND;

use crate::recorder::Shared;

/// All per-window state, boxed in `GWLP_USERDATA` and dropped in `WM_NCDESTROY`.
pub struct Window {}

impl Window {
    /// Creates and shows the main window. `dpi_override` forces a scale for screenshots.
    pub fn open(_shared: Arc<Shared>, _dpi_override: Option<u32>) -> Result<HWND> {
        todo!()
    }

    /// Destroys the window, which frees every graphics object.
    pub fn close(_hwnd: HWND) {
        todo!()
    }
}

/// `WM_NCHITTEST` result (an `HT*` value) for a point in window pixels.
pub fn hit_test_frame(_x: i32, _y: i32, _w: i32, _h: i32, _dpi: u32, _maximized: bool) -> u32 {
    todo!()
}
