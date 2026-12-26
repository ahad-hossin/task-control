//! Services and drivers. S5.
//!
//! Stub: the list is not available.

use windows::core::Result;

const NOT_YET: &str = "This is not available yet";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Run {
    Stopped,
    Starting,
    Running,
    Stopping,
    Paused,
}

/// How careful to be with stopping it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Care {
    Free,
    /// Ask first; the reason.
    Warn(&'static str),
    /// Refused; the reason.
    Never(&'static str),
}

#[derive(Clone, PartialEq, Debug)]
pub struct Service {
    pub id: String,
    pub name: String,
    pub about: String,
    pub path: String,
    pub pid: u32,
    pub run: Run,
    /// `SERVICE_*_START`.
    pub start: u32,
    pub driver: bool,
    pub can_stop: bool,
    pub care: Care,
}

/// Services and drivers.
pub fn list() -> Result<Vec<Service>> {
    Err(super::not_yet())
}

/// ID and name of the running services that need this one, in the order to stop them.
pub fn dependents(_id: &str) -> Result<Vec<(String, String)>> {
    Err(super::not_yet())
}

pub fn start(_id: &str) -> std::result::Result<(), String> {
    Err(NOT_YET.into())
}

pub fn stop(_id: &str, _with_dependents: bool) -> std::result::Result<(), String> {
    Err(NOT_YET.into())
}
