//! Splits watts between apps, estimates the parts nobody measures, and works out the cost. P4.
//! No system call here, and only `graph` and `costs` read the database.
//!
//! Stub: every value is unknown or nothing.

use rusqlite::{Connection, Result};

use super::Out;
use crate::model::{Entry, Level, SysVals};

/// Parts of 0.1 J that have not been given to an app or a column yet. A field of the `Engine`.
#[derive(Default)]
pub struct Power {}

impl Power {
    /// Fills in the temperature and energy columns of `sys` and `A_ENERGY` of the apps in `cur`,
    /// whose shares of CPU and GPU are final and whose masks are not set yet. `cur` is empty when
    /// the apps of this second are not known.
    pub fn apply(
        &mut self,
        _s: Option<&Out>,
        _sys: &mut SysVals,
        _dev: &[Entry],
        _cur: &mut [Entry],
    ) {
    }
}

/// Splits `above_mj` by share. The sum of the parts is never above it.
pub fn split(_above_mj: u64, _uses: &[(u32, u64)]) -> Vec<(u32, u64)> {
    Vec::new()
}

/// What the estimates are made from.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Set {
    /// Memory modules.
    pub ram: u32,
    /// Device ID and type.
    pub disks: Vec<(u32, Part)>,
    pub board_w: u32,
    /// Of the power supply, percent.
    pub efficiency: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Part {
    Nvme,
    Ssd,
    Hdd,
}

/// Memory, disks, motherboard and fans, mW.
pub fn estimate(_set: &Set, _dev: &[Entry]) -> u64 {
    0
}

/// Loss of the power supply, mW.
pub fn loss(_dc_mw: u64, _efficiency: u32) -> u64 {
    0
}

/// Watts of motherboard and fans, never below 0.
pub fn board_from_wall(_wall_w: u32, _efficiency: u32, _without_board_mw: u64) -> u32 {
    0
}

/// The lowest minute of this and of last week: the watts when idle.
#[derive(Default)]
pub struct Idle {}

impl Idle {
    /// Adds the average of a minute and returns the watts when idle, both in 0.1 W.
    pub fn push(&mut self, _now: i64, _minute_avg: u32) -> u32 {
        0
    }

    /// From the setting `idle_watts`.
    pub fn load(_s: &str) -> Idle {
        Idle {}
    }

    pub fn save(&self) -> String {
        String::new()
    }
}

/// One point of the Power tab, in watts.
#[derive(Clone, PartialEq, Debug)]
pub struct PowerPt {
    pub t: i64,
    /// Seconds of recording.
    pub n: u32,
    pub cpu: f64,
    pub gpu: Option<f64>,
    pub est: f64,
    pub loss: f64,
}

/// Energy in 0.1 J.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Costs {
    /// Start of each local day.
    pub days: Vec<(i64, u64)>,
    pub apps: Vec<(u32, u64)>,
    pub total: u64,
    /// Seconds recorded.
    pub secs: u32,
}

pub fn graph(
    _conn: &Connection,
    _level: Level,
    _from: i64,
    _to: i64,
    _buckets: u32,
) -> Result<Vec<PowerPt>> {
    Ok(Vec::new())
}

/// At most 31 days.
pub fn costs(_conn: &Connection, _from: i64, _to: i64) -> Result<Costs> {
    Ok(Costs::default())
}

/// Price of `dj` times 0.1 J.
pub fn price(_dj: u64, _per_kwh: f64) -> f64 {
    0.0
}
