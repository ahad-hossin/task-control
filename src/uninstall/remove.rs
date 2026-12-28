//! Moves finds to the Recycle Bin, removes registry entries after saving them, and puts them back.

use super::run::Desk;
use super::{App, Outcome, What};

/// Registry entries that were removed, in a folder that only administrators can change.
#[derive(Clone, PartialEq, Debug)]
pub struct Backup {
    /// Name of the file in that folder.
    pub file: String,
    pub app: String,
    pub time: i64,
}

/// Removes `ticked`, each after another look at whether it may go. `progress` gets how many are
/// through and of how many; false stops before the next one.
pub fn remove(
    desk: &Desk,
    app: &App,
    ticked: &[What],
    progress: &mut dyn FnMut(u32, u32) -> bool,
) -> Outcome {
    let _ = progress;
    todo!("{desk:?} {app:?} {ticked:?}")
}

/// Newest first.
pub fn backups() -> Vec<Backup> {
    todo!()
}

/// Imports the entries again. A service works after the next restart.
pub fn put_back(b: &Backup) -> Result<(), String> {
    todo!("{b:?}")
}
