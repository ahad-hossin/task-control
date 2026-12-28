//! What is never offered and never removed.

use std::path::{Path, PathBuf};

use super::run::Desk;
use super::{App, Hive, What};

/// A folder in which leftovers are looked for. It is never one itself.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Place {
    ProgramFiles,
    ProgramFiles32,
    ProgramData,
    Local,
    /// `Local\Programs`.
    LocalPrograms,
    /// `Local\Packages`: only the family of the removed package.
    Packages,
    Roaming,
    LocalLow,
    /// `Local\Temp`.
    Temp,
    /// `Local\CrashDumps`.
    CrashDumps,
    /// Start menus and desktops: only `.lnk`.
    CommonMenu,
    CommonDesktop,
    Menu,
    Desktop,
}

/// What has to be known to tell whether something may go. A part that could not be read forbids
/// everything.
#[derive(Clone, Default, Debug)]
pub struct World {
    /// The places that are there, by their real paths.
    pub places: Vec<(Place, PathBuf)>,
    /// Names of all other apps that are installed, as their entries give them.
    pub names: Vec<String>,
}

impl World {
    /// Reads this PC. `app`: the one that goes, which alone does not protect its own folder.
    pub fn read(desk: &Desk, app: &App) -> World {
        todo!("{desk:?} {app:?}")
    }

    /// Whether this file or folder may be offered and removed. Else why not.
    pub fn may_offer(&self, path: &Path) -> Result<(), &'static str> {
        todo!("{self:?} {path:?}")
    }

    /// The same for a registry key.
    pub fn may_offer_key(&self, hive: &Hive, key: &str) -> Result<(), &'static str> {
        todo!("{self:?} {hive:?} {key}")
    }

    /// The same for everything a find can be.
    pub fn may_remove(&self, what: &What) -> Result<(), &'static str> {
        todo!("{self:?} {what:?}")
    }
}
