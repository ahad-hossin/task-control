//! Setting up and removing the PawnIO driver. P2.
//!
//! Stub: nothing is installed, so nothing has to be removed.

use super::pawnio::State;

/// Only after the user has said yes. The error says why in words; nothing is left behind then.
pub fn install() -> Result<(), String> {
    Err("The driver is not available yet".into())
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Removal {
    Removed,
    /// Another program set it up, or it is not there: left alone.
    NotOurs,
    /// Another program has it open: left alone.
    InUse,
    AfterRestart,
}

pub fn remove() -> Result<Removal, String> {
    Ok(Removal::NotOurs)
}

/// For the time that `Pawn::open` works: which driver it is, and whether it goes when we go.
pub fn ready() -> State {
    State::Ready {
        version: String::new(),
        ours: false,
    }
}
