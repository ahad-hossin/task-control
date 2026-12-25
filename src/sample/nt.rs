//! Raw process snapshot. T4.

use windows::core::Result;

use crate::model::ProcKey;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ProcRaw {
    pub key: ProcKey,
    pub image: String,
    pub cpu_100ns: u64,
    pub mem_kb: u64,
    /// Disk bytes read since the process started. `None` without admin rights.
    pub read: Option<u64>,
    pub write: Option<u64>,
    pub threads: u32,
    pub handles: u32,
}

/// Reusable snapshot buffer.
#[derive(Default)]
pub struct Snapshot {}

impl Snapshot {
    /// Reads every process. On `Err` the previous snapshot is kept.
    pub fn take(&mut self) -> Result<&[ProcRaw]> {
        todo!()
    }
}
