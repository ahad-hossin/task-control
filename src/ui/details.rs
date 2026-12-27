//! Side panel with the details of an app. A9. Stub: there is no such panel.
//!
//! Widget IDs and actions from `0x4000_0000`, requests with owner 4: see `screens.rs`.

use std::sync::Arc;

use crate::recorder::Shared;
use crate::ui::screens::Screen;

pub fn open(_shared: &Arc<Shared>, _app: u32) -> Option<Box<dyn Screen>> {
    None
}
