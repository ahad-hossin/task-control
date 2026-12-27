//! The bytes between the translator and the running program. The types only, for now.

use crate::ai::{FlagState, NewFlag};
use crate::events::Group;

/// All that can be asked. `after` is the `next` of the answer before, 0 at the start.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Ask {
    Overview,
    Apps {
        search: String,
        running: bool,
        unsigned: bool,
        /// First seen in this many days; 0 for all.
        new_days: u16,
        after: u64,
        /// 1 to `MAX_ROWS`.
        limit: u8,
    },
    App {
        id: u32,
        /// 1, 7 or 30.
        days: u8,
    },
    Startup {
        after: u64,
    },
    Services {
        drivers: bool,
        running: bool,
        search: String,
        after: u64,
    },
    Events {
        group: Option<Group>,
        app: Option<u32>,
        from: i64,
        to: i64,
        after: u64,
    },
    Connections {
        app: Option<u32>,
        after: u64,
    },
    Flags {
        state: Option<FlagState>,
        after: u64,
    },
    Flag(NewFlag),
}

impl Ask {
    /// The number of the variant, on the wire and in the log.
    pub fn tag(&self) -> u8 {
        match self {
            Ask::Overview => 0,
            Ask::Apps { .. } => 1,
            Ask::App { .. } => 2,
            Ask::Startup { .. } => 3,
            Ask::Services { .. } => 4,
            Ask::Events { .. } => 5,
            Ask::Connections { .. } => 6,
            Ask::Flags { .. } => 7,
            Ask::Flag(_) => 8,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Ok,
    /// The user has not decided about this client yet.
    Wait,
    Refused,
    NoKey,
    Busy,
    Bad,
    Failed,
}
