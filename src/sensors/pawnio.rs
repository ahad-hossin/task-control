//! CPU temperature through the PawnIO driver. P1.
//!
//! Stub: the driver is not used.

pub use super::driver::{remove, Removal};

/// What the CPU temperature is doing. Kept in `Shared::cpu_temp`.
#[derive(Clone, PartialEq, Debug, Default)]
pub enum State {
    #[default]
    Off,
    /// Being switched on or off.
    Working,
    Ready {
        version: String,
        /// Set up by us, so removed with us.
        ours: bool,
    },
    NotInstalled,
    /// The driver is there and does not work; the reason in words.
    NoAnswer(String),
    /// Not for this processor.
    Unsupported,
}

pub struct Pawn {}

impl Pawn {
    pub fn open() -> Result<Pawn, State> {
        Err(State::NotInstalled)
    }

    /// 0.1 °C.
    pub fn cpu_temp(&mut self) -> Option<u32> {
        None
    }
}
