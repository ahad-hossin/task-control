//! What Task Control itself finds worth a decision of the user: crashes, programs that hang, and
//! programs that do not behave as they always have.
//!
//! The events are the diary, this is the short list. Nothing here acts: the page "Alerts" asks,
//! and what the user chooses goes through `control` like every other action.
//!
//! - `watch` is the sampler's part: it adds up a minute, keeps who works in what, and finds windows
//!   that hang. It asks `rules`, which decide on numbers alone.
//! - `news` turns events, new startup items, the free space of the drives and a play that stuttered
//!   into alerts.
//! - `store` has the table, with everything about "again", "remembered" and "not too many".
//! - `text` is what the user reads.

pub(crate) mod hang;
mod news;
mod rules;
mod store;
#[cfg(test)]
mod tests;
mod text;
mod watch;

use std::collections::HashMap;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::ai::FlagState;
use crate::ai::Level;
use crate::recorder::{Reply, Shared};

#[allow(unused_imports)] // Until the recorder calls it when a play has ended.
pub(crate) use news::stutter;
pub(crate) use news::{on_events, space};
pub(crate) use store::adopt;
pub(crate) use watch::{Now, Watch};

const DAY: i64 = 86_400;

/// What the threads tell each other. In `Shared::alerts`.
#[derive(Default)]
pub struct State {
    /// When each app was last in front, in Unix seconds. Of this run.
    front: Mutex<HashMap<u32, i64>>,
    /// Processes with a window that does not respond, as of the last second in which they were
    /// asked: not while the PC is overloaded or a dump is written.
    pub hung: Mutex<Vec<u32>>,
}

fn unix_now() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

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
    /// A game stood still again and again. Told once it is closed or left.
    Stutter = 12,
}

impl Cause {
    /// In the order of their numbers, which begin at 1 and have no gaps.
    pub const ALL: [Cause; 12] = [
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
        Cause::Stutter,
    ];

    /// `None` for a number of a later version.
    pub fn from_i64(n: i64) -> Option<Cause> {
        Cause::ALL
            .get(usize::try_from(n).ok()?.checked_sub(1)?)
            .copied()
    }
}

/// What can be offered, the recommended one first. All but the last three go through
/// `actions::Flow` with its questions and guards. The numbers are stored and never change.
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

impl Act {
    /// In the order of their numbers, which begin at 0 and have no gaps.
    pub const ALL: [Act; 11] = [
        Act::End,
        Act::Restart,
        Act::Open,
        Act::LowerPriority,
        Act::Disable,
        Act::Block,
        Act::SetLimit,
        Act::Storage,
        Act::Details,
        Act::Later,
        Act::Normal,
    ];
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
    /// cause: 0.01% of the PC, KB, KB/s, 0.1 °C. `usual` is the most there was in 14 days, but:
    /// memory: before it began to grow, `None` when the PC is out of memory; a disk that is full:
    /// its size; heat: the limit. A game that stuttered: how often it did in the last play, and the ID
    /// of the app that was busy then, `None` if it was no app or nothing fits.
    pub value: Option<u64>,
    pub usual: Option<u64>,
    /// Further facts, name and text, cleaned and ready to be shown.
    pub facts: Vec<(String, String)>,
    pub state: FlagState,
    pub decided: Option<i64>,
    pub done: Option<Act>,
}

/// Those that wait first, then those put aside, then what is decided; the newest first in each.
pub fn list(db: &rusqlite::Connection) -> rusqlite::Result<Vec<Alert>> {
    store::list(db, unix_now())
}

/// Stores what the user decided. `Kept` means "It is normal". `Shared::alerts_gen` goes up once
/// it is stored.
pub fn decide(shared: &Arc<Shared>, id: i64, state: FlagState, done: Option<Act>) {
    let to = shared.clone();
    shared.write_db(Box::new(move |db| {
        store::decide(db.conn(), id, state, done, unix_now())?;
        refresh(&to, db.conn())?;
        Ok(Reply::Done)
    }));
}

/// Counts what waits and says that alerts have changed. For the writer thread, after every change.
fn refresh(shared: &Shared, db: &rusqlite::Connection) -> rusqlite::Result<()> {
    shared
        .alerts_waiting
        .store(store::count_waiting(db)?, Relaxed);
    shared.alerts_gen.fetch_add(1, Relaxed);
    Ok(())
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

pub fn quiet(db: &rusqlite::Connection) -> rusqlite::Result<Quiet> {
    store::quiet(db, unix_now())
}
