//! The apps that are installed.

use super::App;
use crate::uninstall::run::Desk;

/// Those with an uninstall entry of the PC or of the desktop user.
pub fn registry(desk: &Desk) -> Result<Vec<App>, String> {
    todo!("{desk:?}")
}

/// Those from the Store. Slow, so shown later than the others.
pub fn store(desk: &Desk) -> Result<Vec<App>, String> {
    todo!("{desk:?}")
}
