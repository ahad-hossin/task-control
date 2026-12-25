//! Single copy, show event, elevation, privilege. T10.

use std::path::Path;

use windows::core::Result;
use windows::Win32::Foundation::HANDLE;

/// Held by the one running copy: the lock file and the show event.
pub struct Guard {}

pub enum Start {
    /// This is the running copy.
    Run(Guard),
    /// Another copy was running and has been asked to show its window.
    Signalled,
    /// Started an elevated copy of ourselves.
    Relaunched,
}

pub fn start() -> Start {
    todo!()
}

impl Guard {
    /// The checked data folder, or `None` if it was refused (see `Notice::FolderRefused`).
    pub fn data_dir(&self) -> Option<&Path> {
        todo!()
    }

    /// Auto-reset event that another copy sets to ask for the window.
    pub fn show_event(&self) -> HANDLE {
        todo!()
    }
}

pub fn enable_debug_privilege() -> Result<()> {
    todo!()
}
