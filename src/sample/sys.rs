//! CPU, memory and network totals. T5.

/// One reading. `None` is unknown.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct SysRaw {
    /// 0.01% of the whole machine since the previous read.
    pub cpu: Option<u64>,
    pub mem_kb: Option<u64>,
    pub mem_total_kb: Option<u64>,
    pub commit_kb: Option<u64>,
    /// Bytes since the previous read.
    pub net_rx: Option<u64>,
    pub net_tx: Option<u64>,
    pub uptime_s: Option<u64>,
    pub mem_reserved_kb: Option<u64>,
    pub mem_cached_kb: Option<u64>,
}

#[derive(Default)]
pub struct SysProbe {}

impl SysProbe {
    pub fn new() -> Self {
        todo!()
    }

    pub fn read(&mut self) -> SysRaw {
        todo!()
    }

    /// Use per logical processor, 0.01%. Called only while the per-core view is open.
    pub fn read_cores(&mut self) -> Option<Vec<u16>> {
        todo!()
    }
}
