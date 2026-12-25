//! Kernel trace session, network bytes per process ID. T7.

use windows::core::Result;

pub struct NetTrace {}

impl NetTrace {
    /// Stops any orphaned session, then starts the session and its consumer thread.
    pub fn start() -> Result<NetTrace> {
        todo!()
    }

    /// (process ID, bytes received, bytes sent) since the last call.
    pub fn drain(&self) -> Vec<(u32, u64, u64)> {
        todo!()
    }

    pub fn stop(self) {
        todo!()
    }

    /// Stops a session left by an earlier run. A missing session is success.
    pub fn stop_orphan() -> Result<()> {
        todo!()
    }
}
