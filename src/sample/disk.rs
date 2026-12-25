//! Per-disk counters. T5.

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DiskRaw {
    /// Stable key: model plus serial.
    pub key: String,
    pub name: String,
    /// Bytes since the previous read.
    pub read: u64,
    pub write: u64,
    /// Active time, 0.01%.
    pub active: Option<u64>,
    pub response_us: Option<u64>,
}

#[derive(Default)]
pub struct Disks {}

impl Disks {
    /// Finds new drives. Called at start and every 60 s.
    pub fn refresh(&mut self) {
        todo!()
    }

    pub fn read(&mut self) -> Vec<DiskRaw> {
        todo!()
    }
}
