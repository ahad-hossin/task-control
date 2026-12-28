//! What Task Control itself finds worth a decision of the user: crashes, programs that hang, and
//! programs that do not behave as they always have.
//!
//! The events are the diary, this is the short list. Nothing here acts: the page "Alerts" asks,
//! and what the user chooses goes through `control` like every other action.

use std::sync::Arc;

use crate::ai::FlagState;
use crate::ai::Level;
use crate::recorder::Shared;

/// The numbers are stored and never change.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Cause {
    Crash = 1,
    NotResponding = 2,
    Cpu = 3,
    Memory = 4,
    Disk = 5,
    Upload = 6,
    Hot = 7,
    DiskFull = 8,
    DiskHealth = 9,
    /// Windows ended without being shut down.
    Restarted = 10,
    /// New, unsigned, and at a place or with a right that asks for a look.
    Unsafe = 11,
}

impl Cause {
    /// In the order of their numbers, which begin at 1 and have no gaps.
    pub const ALL: [Cause; 11] = [
        Cause::Crash,
        Cause::NotResponding,
        Cause::Cpu,
        Cause::Memory,
        Cause::Disk,
        Cause::Upload,
        Cause::Hot,
        Cause::DiskFull,
        Cause::DiskHealth,
        Cause::Restarted,
        Cause::Unsafe,
    ];

    /// `None` for a number of a later version.
    pub fn from_i64(n: i64) -> Option<Cause> {
        Cause::ALL
            .get(usize::try_from(n).ok()?.checked_sub(1)?)
            .copied()
    }
}

/// What can be offered, the recommended one first. All but the last three go through
/// `actions::Flow` with its questions and guards.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Act {
    End,
    /// Ends it and starts it again, with the rights of the user.
    Restart,
    /// Starts it again after a crash, with the rights of the user.
    Open,
    LowerPriority,
    Disable,
    Block,
    SetLimit,
    /// Windows' own page that shows what takes the space.
    Storage,
    /// Leads to the app, the event or the disk.
    Details,
    Later,
    /// Not told again for this app and cause.
    Normal,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Alert {
    pub id: i64,
    pub cause: Cause,
    pub level: Level,
    pub app: Option<u32>,
    /// The event it comes from, for "Details".
    pub event: Option<i64>,
    /// The program, disk or sensor, cleaned.
    pub name: String,
    pub path: Option<String>,
    pub first: i64,
    pub last: i64,
    pub count: u32,
    /// It goes on now. False once it is over by itself.
    pub live: bool,
    /// What was measured, for the sentence: now, and what is usual for it. In the unit of the
    /// cause: 0.01% of the PC, KB, KB/s, 0.1 °C.
    pub value: Option<u64>,
    pub usual: Option<u64>,
    /// Further facts, name and text, cleaned and ready to be shown.
    pub facts: Vec<(String, String)>,
    pub state: FlagState,
    pub decided: Option<i64>,
    pub done: Option<Act>,
}

impl Alert {
    /// One sentence that says what happened: "Photo Editor crashed 3 times today".
    pub fn title(&self) -> String {
        todo!("engine")
    }

    /// Why this is told, and what it means for the user, in one or two plain sentences.
    pub fn why(&self) -> String {
        todo!("engine")
    }

    /// What can be done about it now, the recommended one first.
    pub fn acts(&self) -> Vec<Act> {
        todo!("engine")
    }
}

/// Those that wait first, then those put aside, then what is decided; the newest first in each.
pub fn list(_db: &rusqlite::Connection) -> rusqlite::Result<Vec<Alert>> {
    todo!("engine")
}

/// Stores what the user decided. `Kept` means "It is normal". `Shared::alerts_gen` goes up once
/// it is stored.
pub fn decide(_shared: &Arc<Shared>, _id: i64, _state: FlagState, _done: Option<Act>) {
    todo!("engine")
}

/// What is watched and since when, and what happened lately, for the page when nothing waits.
#[derive(Clone, PartialEq, Eq, Default, Debug)]
pub struct Quiet {
    /// Start of the history the "usual" values come from.
    pub since: Option<i64>,
    pub apps: u32,
    /// Crashes, hangs and unexpected ends of Windows in the last 7 days.
    pub crashes: u32,
    pub hangs: u32,
    pub restarts: u32,
    /// Alerts decided in the last 30 days.
    pub decided: u32,
}

pub fn quiet(_db: &rusqlite::Connection) -> rusqlite::Result<Quiet> {
    todo!("engine")
}
