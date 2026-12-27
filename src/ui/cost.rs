//! Side panel with energy and cost. Stub: there is no such panel.
//!
//! Widget IDs and actions from `0x9000_0000`, requests with owner 9: see `screens.rs`.

use std::sync::Arc;

use crate::recorder::Shared;
use crate::ui::screens::Screen;

pub fn open(_shared: &Arc<Shared>) -> Option<Box<dyn Screen>> {
    None
}
