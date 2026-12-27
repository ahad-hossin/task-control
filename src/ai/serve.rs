//! The thread that answers the AI: key, state, caller, rate, log. T7.

use std::sync::Arc;

use crate::ai::view::View;
use crate::ai::wire::{Ask, Status};
use crate::recorder::Shared;

/// What the clients have used of their rates.
#[derive(Default)]
pub struct Limits {}

pub fn answer(_view: &View, _limits: &mut Limits, _client: i64, _ask: Ask) -> (Status, String) {
    todo!("T7")
}

/// Starts or stops the server by the setting `ai_on`. There is no server yet.
pub fn follow(_shared: &Arc<Shared>) {}
