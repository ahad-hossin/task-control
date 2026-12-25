//! Pure counter delta rules. T4.

use std::collections::HashMap;

use crate::model::ProcKey;
use crate::sample::nt::ProcRaw;

/// Counter growth since `prev`. Never negative or wrapped.
pub fn delta(_prev: Option<u64>, _cur: u64, _started_in_interval: bool) -> u64 {
    todo!()
}

/// Counters of one process at the previous snapshot.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct ProcState {
    pub cpu_100ns: u64,
    pub read: Option<u64>,
    pub write: Option<u64>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ProcDelta {
    pub key: ProcKey,
    /// The process left the snapshot; its deltas are 0.
    pub exited: bool,
    pub cpu_100ns: u64,
    pub mem_kb: u64,
    pub read: Option<u64>,
    pub write: Option<u64>,
}

/// Compares two snapshots and updates `prev`. `prev_time` is the previous snapshot's time, 100 ns, UTC.
pub fn diff(
    _prev: &mut HashMap<ProcKey, ProcState>,
    _cur: &[ProcRaw],
    _prev_time: i64,
) -> Vec<ProcDelta> {
    todo!()
}

/// Limits a CPU delta to `elapsed × cores × 1.05`.
pub fn clamp_cpu(_delta_100ns: u64, _elapsed_100ns: u64, _cores: u32) -> u64 {
    todo!()
}
