//! Parts of Windows that the System screen shows and changes. Phase 5.
//!
//! Every function here blocks: run it through `Shared::work` or a thread of its own, never on the
//! window or the sampler thread.

pub mod disks;
pub mod locks;
pub mod services;
pub mod startup;

use std::path::PathBuf;

/// Answers for the System screen, in `Reply::System`.
#[derive(Clone, PartialEq, Debug)]
pub enum Answer {
    Startup(Result<Vec<startup::Item>, String>),
    Services(Result<Vec<services::Service>, String>),
    /// ID and name, as `services::dependents` gives them.
    Dependents(Result<Vec<(String, String)>, String>),
    Locks(Result<locks::Found, String>),
    Picked(Option<PathBuf>),
    Done(Result<(), String>),
    Disks(Vec<disks::Stored>),
    /// Time, free and total bytes.
    Space(Vec<(i64, u64, u64)>),
}

/// For the stubs: an error, because an empty list would say that there is nothing, and the event
/// detectors would take the first real one for news.
fn not_yet() -> windows::core::Error {
    windows::core::Error::from_hresult(windows::Win32::Foundation::E_NOTIMPL)
}
