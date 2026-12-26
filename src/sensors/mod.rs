//! Temperatures and watts: the sensor thread. P4.
//!
//! Stub: there is no thread and every value is unknown.

pub mod driver;
pub mod meters;
pub mod pawnio;
pub mod split;
pub mod temps;

use std::sync::Arc;

use crate::recorder::Shared;

/// One reading of everything. `None` is unknown.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Out {
    /// 0.1 °C.
    pub cpu_temp: Option<u32>,
    /// Kind and key of the device as in `recorder::DeviceInfo`, and 0.1 °C.
    pub temps: Vec<(u8, String, u32)>,
    /// 0.1 J in the last second.
    pub e_cpu: Option<u64>,
    pub e_gpu: Option<u64>,
    /// 0.1 % of the power limit of the GPU.
    pub gpu_pct: Option<u32>,
    /// Watts of CPU and GPU when idle, 0.1 W.
    pub idle: (u32, u32),
    /// Settings and parts for the estimates.
    pub set: split::Set,
}

impl Out {
    /// Temperature of one device, 0.1 °C.
    pub fn temp(&self, kind: u8, key: &str) -> Option<u32> {
        let mine = |t: &&(u8, String, u32)| t.0 == kind && t.1 == key;
        self.temps.iter().find(mine).map(|t| t.2)
    }
}

/// The sampler's side of the thread. Nothing here waits, but for `stop`.
pub struct Sensors {}

/// Starts the sensor thread, which works only when it is asked to.
pub fn start(_shared: &Arc<Shared>) -> Sensors {
    Sensors {}
}

impl Sensors {
    /// Asks for the next reading, once a second.
    pub fn request(&mut self) {}

    /// The newest reading that has not been taken. `None` is unknown.
    pub fn take(&mut self) -> Option<Out> {
        None
    }

    /// Ends the thread and waits for it, at most 500 ms.
    pub fn stop(self) {}
}

/// The switch in Settings. Blocks, so run it through `Shared::work`.
pub fn set_cpu_temp(_shared: &Arc<Shared>, _on: bool) -> Result<(), String> {
    Err("CPU temperature is not available yet".into())
}

/// Works out and stores the watts of motherboard and fans from a wall meter reading.
pub fn calibrate(_shared: &Arc<Shared>, _wall_w: Option<u32>) -> Result<u32, String> {
    Err("Watts are not available yet".into())
}
