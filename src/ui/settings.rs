//! Side panel with the settings. S9. Stub: there is no such panel.
//!
//! Widget IDs and actions from `0x6000_0000`, requests with owner 6: see `screens.rs`.

use std::sync::Arc;

use crate::recorder::Shared;
use crate::ui::screens::Screen;

pub fn open(_shared: &Arc<Shared>) -> Option<Box<dyn Screen>> {
    None
}
