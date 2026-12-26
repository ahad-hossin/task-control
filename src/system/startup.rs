//! Programs that start with Windows. S4.
//!
//! Stub: the list is not available.

use std::path::PathBuf;

use windows::core::Result;

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Source {
    RunUser,
    RunMachine,
    RunMachine32,
    FolderUser,
    FolderCommon,
    Task,
    Store,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Item {
    pub source: Source,
    pub id: String,
    pub name: String,
    pub command: String,
    pub file: Option<PathBuf>,
    pub publisher: String,
    pub enabled: bool,
    /// Why it cannot be switched.
    pub locked: Option<&'static str>,
}

pub fn list() -> Result<Vec<Item>> {
    Err(super::not_yet())
}

pub fn set(_source: &Source, _id: &str, _on: bool) -> Result<()> {
    Err(super::not_yet())
}
