//! Runs an uninstaller as the desktop user, and tells when and how it ended.

use std::sync::atomic::AtomicBool;

use super::App;

/// The user whose desktop this is. We may run as another account.
#[derive(Clone, PartialEq, Debug)]
pub struct Desk {
    pub sid: String,
    /// Processes to borrow the user's rights from, best first.
    pub donors: Vec<u32>,
}

impl Desk {
    /// The user of the shell, and our own if no shell runs.
    pub fn read() -> Result<Desk, String> {
        todo!()
    }
}

/// How waiting for an uninstaller ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Ended {
    /// Only for words on the screen: another program of the user could have made it up.
    pub code: Option<u32>,
    /// The user did not want to wait any longer.
    pub stopped: bool,
}

/// What the registry and the disk say afterwards.
#[derive(Clone, PartialEq, Debug)]
pub enum Verdict {
    Gone { restart: bool },
    Still { why: String, cancelled: bool },
}

/// Runs the uninstaller of `app` and waits until it is through or `stop` is set.
pub fn uninstall(desk: &Desk, app: &App, stop: &AtomicBool) -> Result<Ended, String> {
    todo!("{desk:?} {app:?} {stop:?}")
}

/// Whether the app is gone, whatever its uninstaller said.
pub fn verdict(desk: &Desk, app: &App, ended: Ended) -> Result<Verdict, String> {
    todo!("{desk:?} {app:?} {ended:?}")
}
