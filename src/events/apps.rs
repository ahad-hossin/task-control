//! New and updated apps. E6.
//!
//! Stub: nothing is detected.

use std::sync::Arc;

use rusqlite::Connection;

use crate::facts::Facts;
use crate::recorder::Shared;

/// Called by the writer thread each time the file of an app has been read, before `new` takes
/// the place of what is stored: the row of the app in `conn` still has the facts before it.
pub fn on_facts(_shared: &Arc<Shared>, _conn: &Connection, _app: u32, _new: &Facts) {}
