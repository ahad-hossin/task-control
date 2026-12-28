//! What an app has used since the history began.

use rusqlite::{Connection, Result};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Totals {
    /// Unix seconds. 0: nothing is recorded.
    pub since: i64,
    pub secs: u64,
    /// 0.01% of the PC times seconds.
    pub cpu: u64,
    pub rx: u64,
    pub tx: u64,
    pub read: u64,
    pub write: u64,
    /// 0.1 J.
    pub energy: u64,
}

/// Adds up finished days into `app_day`, at most 4 a call. In the transaction of the roll-up.
pub fn fill_days(_c: &Connection, _m5_done: i64) -> Result<()> {
    Ok(())
}

pub fn read(_c: &Connection, _app: u32) -> Result<Totals> {
    Ok(Totals::default())
}
