//! The Notifications page: what waits for a decision of the user. Not built yet.

use std::sync::Arc;

use crate::recorder::Shared;
use crate::ui::screens::Screen;

pub const READY: bool = false;

pub fn open(_shared: &Arc<Shared>) -> Option<Box<dyn Screen>> {
    None
}
