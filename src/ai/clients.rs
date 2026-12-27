//! The added AI clients and the log of what they asked. T1.

use rusqlite::Connection;

use crate::ai::pipe::Caller;
use crate::ai::wire::Status;
use crate::ai::{Client, ClientState};

/// The client with the key that has this SHA-256.
pub fn by_key(_db: &Connection, _hash: &[u8; 32]) -> rusqlite::Result<Option<Client>> {
    todo!("T1")
}

/// A program came with the client's key. Moves `New` or `Allowed` to `Asked` if need be, never to
/// `Allowed`.
pub fn came(
    _db: &Connection,
    _client: i64,
    _caller: &Caller,
    _now: i64,
) -> rusqlite::Result<ClientState> {
    todo!("T1")
}

/// `ask` is `Ask::tag`.
pub fn log(
    _db: &Connection,
    _client: i64,
    _ask: u8,
    _about: &str,
    _bytes: u32,
    _status: Status,
    _now: i64,
) -> rusqlite::Result<()> {
    todo!("T1")
}

pub fn prune(_db: &Connection, _now: i64) -> rusqlite::Result<()> {
    todo!("T1")
}
