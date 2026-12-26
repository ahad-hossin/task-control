//! Slowdowns, and in phase 4 critical temperatures. E6, P7.
//!
//! Stub: nothing is detected.

use std::sync::Arc;

use crate::model::{Entry, SysVals};
use crate::recorder::Shared;

#[derive(Default)]
pub struct Slow {}

impl Slow {
    /// Called by the sampler for each row: its time, system values and packed device list.
    /// `cur` is every running app with its values, empty when they are not known.
    pub fn tick(
        &mut self,
        _shared: &Arc<Shared>,
        _t: i64,
        _sys: &SysVals,
        _dev: &[u8],
        _cur: &[Entry],
    ) {
    }
}

/// Says when a value has been high for long enough, and when it is over.
pub struct Held {}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    Idle,
    /// Now long enough; since when.
    Began(i64),
    Going,
    /// From and to.
    Ended(i64, i64),
}

impl Held {
    /// High from `on` up for `secs` seconds, and over below `off`.
    pub fn new(_on: u64, _off: u64, _secs: i64) -> Held {
        Held {}
    }

    /// The next value; `None` is unknown.
    pub fn push(&mut self, _t: i64, _v: Option<u64>) -> Step {
        Step::Idle
    }
}
