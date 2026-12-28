//! The frame rate of a game.

use std::collections::HashMap;

use rusqlite::{Connection, Result};

use crate::model::ProcKey;
use crate::recorder::Shared;

/// The frames of one second of one app.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Sec {
    pub app: u32,
    pub frames: u32,
    /// Time these frames took, in us.
    pub us: u32,
    /// Mean frame time of the slowest 1%, in us.
    pub slow_us: u32,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub enum Live {
    #[default]
    Off,
    Waiting(u32),
    Now(Sec),
    NoFrames(u32),
    Failed(String),
}

/// Looks for a game and reads its frames. Run by the sampler.
#[derive(Default)]
pub struct Watch;

impl Watch {
    pub fn tick(&mut self, _s: &Shared, _procs: &HashMap<ProcKey, u32>) -> Option<Sec> {
        None
    }

    pub fn stop(&mut self) {}
}

/// One point of the history of an app.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Pt {
    pub t: i64,
    pub n: u32,
    pub fps: f64,
    /// The slowest 1%.
    pub slow_ms: f64,
}

pub fn history(_c: &Connection, _app: u32, _from: i64, _to: i64, _buckets: u32) -> Result<Vec<Pt>> {
    Ok(Vec::new())
}

/// Stops a trace session that a crash left behind: it outlives its process and goes on costing.
pub fn clean_up() {}
