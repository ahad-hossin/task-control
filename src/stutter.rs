//! Which driver makes the PC stutter.

use std::sync::Arc;

use crate::recorder::Shared;

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub enum State {
    #[default]
    Idle,
    Running {
        since: i64,
    },
    Done(Box<Found>),
    Failed(String),
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Driver {
    pub file: String,
    pub path: String,
    pub maker: String,
    pub longest_us: u32,
    pub total_us: u64,
    /// How often it held a processor for 1 ms or longer.
    pub long: u32,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Found {
    pub t: i64,
    pub secs: u32,
    pub drivers: Vec<Driver>,
    pub lost: u32,
}

/// Starts a check. False when none was started.
pub fn start(_s: &Arc<Shared>) -> bool {
    false
}

pub fn cancel(_s: &Shared) {}

/// Stops a trace session that a crash left behind.
pub fn clean_up() {}
