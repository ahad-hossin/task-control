//! The stored flags. T1.

use rusqlite::Connection;

use crate::ai::{Flag, NewFlag, Subject};

/// Why a flag was not stored.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum No {
    Kept,
    Waiting,
    Limit,
}

pub fn add(
    _db: &Connection,
    _client: i64,
    _flag: &NewFlag,
    _subject: &Subject,
    _now: i64,
) -> rusqlite::Result<Result<i64, No>> {
    todo!("T1")
}

pub fn list(_db: &Connection) -> rusqlite::Result<Vec<Flag>> {
    todo!("T1")
}

pub fn count_waiting(_db: &Connection) -> rusqlite::Result<u32> {
    todo!("T1")
}
