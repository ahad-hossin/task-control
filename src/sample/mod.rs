//! Sampler thread loop and tick timing. T9.

pub mod delta;
pub mod disk;
pub mod gpu;
pub mod nt;
pub mod sys;

use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::thread::JoinHandle;

use crate::recorder::Shared;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SamplerCmd {
    Suspend,
    Resume,
    ClockChanged,
    Stop,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TickTime {
    Normal(i64),
    /// The clock moved back to this time.
    Back(i64),
}

pub struct Ctx {
    pub shared: Arc<Shared>,
    pub cmds: Receiver<SamplerCmd>,
}

/// Starts the sampler thread. Rows go to `shared.writer`.
pub fn spawn(_ctx: Ctx) -> JoinHandle<()> {
    todo!()
}

/// `wall` is Unix seconds; `last_t` is the `t` of the previous tick.
pub fn tick_time(_wall: f64, _last_t: i64) -> TickTime {
    todo!()
}

/// True when the counters must be read again as a baseline. Both arguments are seconds since the last tick.
pub fn needs_reset(_mono_gap: f64, _wall_delta: f64) -> bool {
    todo!()
}
