//! Adapter and per-process GPU and VRAM. T6.

use windows::Win32::Foundation::HANDLE;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GpuRaw {
    /// Stable key: adapter LUID.
    pub key: String,
    pub name: String,
    pub driver: String,
    /// Busiest node, 0.01%, since the previous read.
    pub gpu: Option<u64>,
    pub vram_kb: Option<u64>,
    pub vram_total_kb: Option<u64>,
}

#[derive(Default)]
pub struct Gpus {}

impl Gpus {
    /// Lists adapters. Called at start, on display change and every 60 s.
    pub fn refresh(&mut self) {
        todo!()
    }

    pub fn read_total(&mut self) -> Vec<GpuRaw> {
        todo!()
    }

    /// Running time of the busiest node in 100 ns, and VRAM bytes, for one process.
    pub fn read_process(&self, _process: HANDLE) -> Option<(u64, u64)> {
        todo!()
    }
}
