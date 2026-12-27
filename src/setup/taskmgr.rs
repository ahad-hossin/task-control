//! Stand-in for Windows Task Manager. S3 fills this in; until then nothing is redirected.

use std::sync::Arc;

use windows::Win32::Foundation::E_NOTIMPL;

use crate::recorder::Shared;

/// The running copy is ready.
pub fn started(_shared: &Arc<Shared>) {}

/// Before every orderly end.
pub fn ended() {}

/// Who stands in for Task Manager.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Redirect {
    Off,
    On,
    /// Only the installed copy can.
    NotInstalled,
    /// Another program does, and is left alone.
    Other,
}

pub fn state() -> Redirect {
    Redirect::Off
}

pub fn set(_on: bool) -> Result<(), String> {
    Err("This is not available yet".into())
}

/// Opens Windows' own Task Manager, whoever stands in for it.
pub fn open_original() -> windows::core::Result<()> {
    Err(E_NOTIMPL.into())
}
