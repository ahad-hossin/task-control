//! System page: startup apps, services, disks, file locks. S8. Stub: there is no such page.
//!
//! Widget IDs and actions from `0x2000_0000`, requests with owner 2: see `screens.rs`.

use std::sync::Arc;

use crate::recorder::Shared;
use crate::ui::screens::Screen;

/// True once `open` gives a page. Then it has an item in the navigation bar.
pub const READY: bool = false;

pub fn open(_shared: &Arc<Shared>) -> Option<Box<dyn Screen>> {
    None
}
