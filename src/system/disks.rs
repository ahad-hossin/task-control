//! Health of the drives and free space of the volumes. S6.
//!
//! Stub: no drive says anything and nothing is stored.

use std::sync::Arc;

use rusqlite::Connection;

use crate::recorder::Shared;

// Bits of `Health::state`.
pub const FAIL_PREDICTED: u32 = 1;
pub const SPARE_LOW: u32 = 2;
pub const UNRELIABLE: u32 = 4;
pub const READ_ONLY: u32 = 8;
pub const BACKUP_FAILED: u32 = 16;

/// `None` is what the drive does not say.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Health {
    pub state: u32,
    /// False when the drive says nothing at all.
    pub known: bool,
    pub temp_c: Option<i32>,
    /// Percent used up.
    pub wear: Option<u32>,
    pub spare: Option<u32>,
    pub hours: Option<u64>,
    /// Bytes.
    pub written: Option<u64>,
    pub errors: Option<u64>,
}

/// The newest stored health of a drive. A volume has only its key and name.
#[derive(Clone, PartialEq, Debug)]
pub struct Stored {
    /// `recorder::DEV_DISK` or `DEV_VOLUME`.
    pub kind: u8,
    pub key: String,
    pub name: String,
    pub t: i64,
    pub health: Health,
}

/// Key, name and health of drive number `index`. `None`: no such drive, or it is asleep.
pub fn read(_index: u32) -> windows::core::Result<Option<(String, String, Health)>> {
    Ok(None)
}

/// Starts a thread that ends with the process. It stores health and free space once an hour.
pub fn watch(_shared: Arc<Shared>) {}

/// The text of the warning, if `cur` is worth one.
pub fn judge(_prev: Option<&Health>, _cur: &Health) -> Option<String> {
    None
}

/// For a `recorder::DbJob`.
pub fn latest(_c: &Connection) -> rusqlite::Result<Vec<Stored>> {
    Ok(Vec::new())
}

/// Time, free and total bytes of the volume `key`. For a `recorder::DbJob`.
pub fn space(
    _c: &Connection,
    _key: &str,
    _from: i64,
    _to: i64,
) -> rusqlite::Result<Vec<(i64, u64, u64)>> {
    Ok(Vec::new())
}
