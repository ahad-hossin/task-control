//! Storing, merging and reading events. E1. Everything here runs on the writer thread, inside a
//! `recorder::DbJob`, but for `mark_read` and `clear`, which send one.
//!
//! Stub: there are no events.

use std::sync::Arc;

use rusqlite::{Connection, Result};

use super::{Event, Group, Kind};
use crate::recorder::Shared;

/// A row of the table `event`. One of a kind this version does not know is left out.
#[derive(Clone, PartialEq, Debug)]
pub struct Stored {
    pub id: i64,
    pub ev: Event,
    pub app: Option<u32>,
    pub read: bool,
}

/// One bucket of the graph with events in it: the newest of them, and how many there are.
#[derive(Clone, PartialEq, Debug)]
pub struct Mark {
    pub t: i64,
    pub id: i64,
    pub kind: Kind,
    pub n: u32,
}

/// The conditions add up.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Filter {
    pub group: Option<Group>,
    pub app: Option<u32>,
    /// Only what has not been read.
    pub unread: bool,
    pub text: String,
    pub range: Option<(i64, i64)>,
}

/// Stores events, merging each with the one it goes on from.
pub fn put(_conn: &Connection, _evs: &[Event]) -> Result<()> {
    Ok(())
}

/// Newest first. `before` is time and ID of the last one of the page before.
pub fn page(
    _conn: &Connection,
    _f: &Filter,
    _before: Option<(i64, i64)>,
    _limit: u32,
) -> Result<Vec<Stored>> {
    Ok(Vec::new())
}

pub fn one(_conn: &Connection, _id: i64) -> Result<Option<Stored>> {
    Ok(None)
}

/// At most one mark for each of `buckets` equal parts of the range.
pub fn marks(_conn: &Connection, _from: i64, _to: i64, _buckets: u32) -> Result<Vec<Mark>> {
    Ok(Vec::new())
}

/// One event, or all of them.
pub fn mark_read(_shared: &Arc<Shared>, _id: Option<i64>) {}

/// Deletes every event.
pub fn clear(_shared: &Arc<Shared>) {}
