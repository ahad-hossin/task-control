//! What the user decides. Nothing that serves the AI may use this. T1.

use std::sync::Arc;

use crate::ai::FlagState;
use crate::recorder::Shared;
use crate::ui::actions::Verb;

pub fn flag(_shared: &Arc<Shared>, _id: i64, _state: FlagState, _verb: Option<Verb>) {
    todo!("T1")
}

pub fn allow(_shared: &Arc<Shared>, _client: i64) {
    todo!("T1")
}

pub fn refuse(_shared: &Arc<Shared>, _client: i64) {
    todo!("T1")
}

pub fn remove(_shared: &Arc<Shared>, _client: i64) {
    todo!("T1")
}

/// Adds a client and returns its key, which is not stored: only its SHA-256 is.
pub fn add_client(_shared: &Arc<Shared>, _name: &str) -> Option<[u8; 16]> {
    todo!("T1")
}
