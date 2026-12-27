//! The side panel "Your AI". Not built yet.

use std::sync::Arc;

use crate::recorder::Shared;
use crate::ui::screens::Screen;

pub const READY: bool = false;

pub fn open(_shared: &Arc<Shared>) -> Option<Box<dyn Screen>> {
    None
}
