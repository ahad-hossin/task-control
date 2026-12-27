//! Side panel with one event. Stub: there is no such panel.
//!
//! Widget IDs and actions from `0x5000_0000`, requests with owner 5: see `screens.rs`.

use std::sync::Arc;

use crate::recorder::Shared;
use crate::ui::screens::Screen;

pub fn open(_shared: &Arc<Shared>, _event: i64) -> Option<Box<dyn Screen>> {
    None
}
