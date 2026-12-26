//! Disk temperatures and types. P3.
//!
//! Stub: no disk reports anything.

use super::split::Part;

#[derive(Default)]
pub struct Disks {}

impl Disks {
    /// Finds new drives.
    pub fn refresh(&mut self) {}

    /// Key as `sample::disk::DiskRaw::key`, and 0.1 °C. Never wakes a sleeping disk.
    pub fn read(&mut self) -> Vec<(String, u32)> {
        Vec::new()
    }

    pub fn parts(&self) -> Vec<(String, Part)> {
        Vec::new()
    }
}
