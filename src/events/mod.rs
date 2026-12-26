//! What happened on the PC: the event type, and the start and stop of the detectors. E1.
//!
//! Stub: nothing is detected and nothing is stored.

pub mod apps;
pub mod browsers;
pub mod consent;
pub mod slow;
pub mod store;
pub mod system;
pub mod watch;
pub mod winlog;

use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;

use crate::recorder::Shared;

pub use store::{Mark, Stored};
pub use watch::Watcher;

/// The numbers are stored and never change. 40 and up are kept for phase 6.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
    NewApp = 1,
    AppUpdated = 2,
    Camera = 3,
    Mic = 4,
    Location = 5,
    StartupAdded = 6,
    StartupChanged = 7,
    ServiceAdded = 8,
    ServiceRemoved = 9,
    DriverAdded = 10,
    DriverRemoved = 11,
    Hosts = 12,
    ExtAdded = 13,
    ExtPermissions = 14,
    TempHigh = 15,
    TempOk = 16,
    Slow = 17,
    Crash = 18,
    Hang = 19,
    Start = 20,
    Shutdown = 21,
    Sleep = 22,
    Wake = 23,
    Unexpected = 24,
    DiskHealth = 25,
}

impl Kind {
    /// `None` for a number of a later version.
    pub fn from_u8(_n: u8) -> Option<Kind> {
        None
    }

    pub fn title(self) -> &'static str {
        "Event"
    }

    /// One or two sentences for the event panel.
    pub fn about(self) -> &'static str {
        ""
    }

    /// Name in `ui::icons::ICONS`.
    pub fn icon(self) -> &'static str {
        "pulse"
    }

    /// Two of the same become one when no more than this many seconds are between them.
    pub fn gap(self) -> i64 {
        0
    }

    /// Stored as read: never counts as news.
    pub fn quiet(self) -> bool {
        false
    }

    pub fn group(self) -> Group {
        Group::Apps
    }
}

/// The filters of the Events page.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Group {
    Apps,
    Privacy,
    Startup,
    Browser,
    Slow,
    Crashes,
    Hardware,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Who {
    Nobody,
    App(u32),
    /// Looked up in the table `app` when the event is stored.
    Path(String),
}

#[derive(Clone, PartialEq, Debug)]
pub struct Event {
    /// Unix seconds. `until` is the end, or the same as `t`.
    pub t: i64,
    pub until: i64,
    pub kind: Kind,
    pub who: Who,
    /// What makes two events of one kind the same thing.
    pub key: String,
    pub subject: String,
    /// Lines `Label: value`, shown as they are.
    pub detail: String,
    /// How many this stands for. 0: the one before goes on.
    pub n: u32,
}

/// Stores an event. From any thread; never blocks.
pub fn record(_shared: &Arc<Shared>, _ev: Event) {}

/// Events the user has not looked at.
pub fn unread(shared: &Shared) -> u32 {
    shared.unread.load(Relaxed)
}

/// Starts the thread that waits for changes.
pub fn start(shared: &Arc<Shared>) -> Watcher {
    watch::start(shared)
}
