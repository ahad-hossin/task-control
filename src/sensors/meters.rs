//! Energy of the CPU and of NVIDIA graphics cards. P3.
//!
//! Stub: there is no meter.

/// Windows' energy meter device.
pub struct Cpu {}

impl Cpu {
    pub fn open() -> Option<Cpu> {
        None
    }

    /// 0.1 J since the start, all processors together.
    pub fn read(&mut self) -> Option<u64> {
        None
    }
}

/// NVIDIA's own library, which comes with the graphics driver.
pub struct Nvml {}

impl Nvml {
    pub fn open() -> Option<Nvml> {
        None
    }

    /// 0.1 J since the start, all cards together.
    pub fn read(&mut self) -> Option<u64> {
        None
    }
}
