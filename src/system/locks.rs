//! What has a file or folder open. S7.
//!
//! Stub: it cannot be asked.

use std::path::{Path, PathBuf};

use crate::model::ProcKey;

#[derive(Clone, PartialEq, Debug)]
pub struct Holder {
    pub key: ProcKey,
    pub name: String,
    pub service: Option<String>,
    /// Windows needs it to run.
    pub critical: bool,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Found {
    pub holders: Vec<Holder>,
    /// How many files were checked, and whether those were all.
    pub files: u32,
    pub complete: bool,
}

impl Found {
    /// The result in words.
    pub fn words(&self) -> String {
        format!("{} programs have it open.", self.holders.len())
    }
}

pub fn find(_path: &Path) -> Result<Found, String> {
    Err("This is not available yet".into())
}

/// Lets the user choose a file or a folder, in a process of its own.
pub fn pick(_folder: bool) -> Option<PathBuf> {
    None
}

/// That process: `--pick`. Returns its exit code.
pub fn pick_child(_folder: bool) -> i32 {
    1
}
