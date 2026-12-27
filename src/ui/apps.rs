//! Apps page: every app that was ever seen. A8. Stub: there is no such page.
//!
//! Widget IDs and actions from `0x1000_0000`, requests with owner 1: see `screens.rs`.

use std::sync::Arc;

use crate::recorder::Shared;
use crate::ui::screens::Screen;

/// True once `open` gives a page. Then it has an item in the navigation bar.
pub const READY: bool = false;

pub fn open(_shared: &Arc<Shared>) -> Option<Box<dyn Screen>> {
    None
}
