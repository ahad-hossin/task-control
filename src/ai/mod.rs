//! The AI looks, the human decides: an AI client reads what Task Control knows and flags what
//! looks wrong. It can do nothing else.

pub mod clients;
pub mod decide;
pub mod flags;
pub mod json;
pub mod mcp;
pub mod net;
pub mod pipe;
pub mod serve;
#[cfg(test)]
mod tests;
pub mod view;
pub mod wire;

use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::recorder::{join_within, lock, Shared};

/// How it stands with AI access.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Access {
    #[default]
    Off,
    /// For a moment only.
    Starting,
    On,
    /// Another program has our name. Tried again until it is free.
    Taken,
    /// Task Control was started with the password of another account than the one signed in here,
    /// whose programs it could not tell apart.
    OtherUser,
    Failed,
}

impl Access {
    /// What the user has to know while the switch is on.
    pub fn trouble(self) -> Option<&'static str> {
        match self {
            Access::Off | Access::Starting | Access::On => None,
            Access::Taken => Some(
                "AI access does not work: another program uses the name that Task Control needs \
                 for it. Task Control keeps trying.",
            ),
            Access::OtherUser => Some(
                "AI access is not available: Task Control was started with the password of another \
                 account than the one you are signed in with.",
            ),
            Access::Failed => {
                Some("AI access does not work: Windows refused it. Task Control keeps trying.")
            }
        }
    }
}

/// How long the end of the program waits for a question that is being answered.
const END: Duration = Duration::from_millis(500);
/// The name may be held for a moment by our own thread of before, so the first tries are quick.
const QUICK: (u32, Duration) = (20, Duration::from_millis(100));
const SLOW: Duration = Duration::from_secs(5);

struct Running {
    stop: Arc<pipe::Stop>,
    thread: JoinHandle<()>,
}

struct Switch {
    /// The server thread, if there is one. Held while `Shared::ai_access` is set.
    running: Mutex<Option<Running>>,
    name: &'static str,
    /// The rights of the pipe, or why there can be none.
    rights: fn() -> Result<String, Access>,
}

static SWITCH: Switch = Switch {
    running: Mutex::new(None),
    name: pipe::NAME,
    rights: || {
        if !crate::setup::session_is_ours() {
            return Err(Access::OtherUser);
        }
        pipe::rights().ok_or(Access::Failed)
    },
};

/// Starts or stops the server by the setting `view::ON`. Does not wait for either.
pub fn follow(shared: &Arc<Shared>) {
    SWITCH.follow(shared);
}

/// For the end of the program, before the writer thread ends. Takes at most half a second.
pub fn stop() {
    SWITCH.stop(END);
}

fn tell(shared: &Shared, access: Access) {
    if std::mem::replace(&mut *lock(&shared.ai_access), access) != access {
        shared.flags_gen.fetch_add(1, Relaxed);
    }
}

impl Switch {
    fn follow(&'static self, shared: &Arc<Shared>) {
        let on = lock(&shared.settings).get(view::ON).map(String::as_str) == Some("1");
        let mut running = lock(&self.running);
        if on == running.is_some() {
            return;
        }
        if !on {
            // It ends by itself: a question that is being answered must not hold up the window.
            if let Some(running) = running.take() {
                running.stop.set();
            }
            return tell(shared, Access::Off);
        }
        *running = pipe::Stop::new().and_then(|stop| {
            let (shared, until) = (shared.clone(), stop.clone());
            let thread = std::thread::Builder::new()
                .name("ai".into())
                .spawn(move || self.serve(&shared, &until))
                .ok()?;
            Some(Running { stop, thread })
        });
        let started = running.is_some();
        tell(
            shared,
            if started {
                Access::Starting
            } else {
                Access::Failed
            },
        );
    }

    fn stop(&self, at_most: Duration) -> bool {
        let running = lock(&self.running).take();
        running.is_none_or(|r| {
            r.stop.set();
            join_within(r.thread, at_most)
        })
    }

    fn serve(&self, shared: &Arc<Shared>, stop: &Arc<pipe::Stop>) {
        let tell = |access| {
            let running = lock(&self.running);
            // Not over what the thread that came after this one has said.
            if running.as_ref().is_some_and(|r| Arc::ptr_eq(&r.stop, stop)) {
                tell(shared, access);
            }
        };
        let rights = match (self.rights)() {
            Ok(rights) => rights,
            Err(why) => return tell(why),
        };
        let mut tries = 0;
        loop {
            let why = match pipe::Server::open(self.name, &rights) {
                Ok(mut server) => {
                    tell(Access::On);
                    return serve::run(&view::View::new(shared.clone()), &mut server, stop);
                }
                Err(pipe::NoServer::Taken) => Access::Taken,
                Err(pipe::NoServer::Failed) => Access::Failed,
            };
            let wait = if tries < QUICK.0 {
                tries += 1;
                QUICK.1
            } else {
                tell(why);
                SLOW
            };
            if stop.wait(wait) {
                return;
            }
        }
    }
}

// The number of a variant, on the wire and in the database, is `as u8`; `ALL` leads back.

/// How bad the AI thinks it is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Look,
    Suspicious,
    Dangerous,
}

impl Level {
    pub const ALL: [Level; 3] = [Level::Look, Level::Suspicious, Level::Dangerous];
}

/// What the AI would do. Only ever shown as text, and what the user did afterwards.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Suggest {
    Nothing,
    End,
    Disable,
    Block,
}

impl Suggest {
    pub const ALL: [Suggest; 4] = [
        Suggest::Nothing,
        Suggest::End,
        Suggest::Disable,
        Suggest::Block,
    ];
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FlagState {
    Waiting,
    Later,
    Kept,
    Acted,
}

impl FlagState {
    pub const ALL: [FlagState; 4] = [
        FlagState::Waiting,
        FlagState::Later,
        FlagState::Kept,
        FlagState::Acted,
    ];
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ClientState {
    New,
    Asked,
    Allowed,
    Refused,
}

impl ClientState {
    pub const ALL: [ClientState; 4] = [
        ClientState::New,
        ClientState::Asked,
        ClientState::Allowed,
        ClientState::Refused,
    ];
}

/// What a flag is about, by our own ID.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum About {
    App(u32),
    /// This and the next two: 12 hex digits of the SHA-256 of our own key.
    Startup(String),
    Service(String),
    Driver(String),
    Event(i64),
}

/// A flag as the AI sends it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct NewFlag {
    pub about: About,
    pub level: Level,
    pub reason: String,
    pub evidence: Vec<String>,
    pub suggest: Suggest,
}

/// What we know ourselves about the thing a flag is about, when it is made.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Subject {
    /// Our own key, which stays the same for the same thing.
    pub key: String,
    pub app: Option<u32>,
    pub name: String,
    pub path: Option<String>,
    pub sha256: Option<[u8; 32]>,
}

/// A stored flag.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Flag {
    pub id: i64,
    pub client: i64,
    pub made: i64,
    pub about: About,
    pub subject: Subject,
    pub level: Level,
    pub reason: String,
    pub evidence: Vec<String>,
    pub suggest: Suggest,
    pub state: FlagState,
    pub decided: Option<i64>,
    /// What the user did: never `Nothing`.
    pub verb: Option<Suggest>,
}

/// An AI client the user has added. Its key is not here.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Client {
    pub id: i64,
    pub name: String,
    pub state: ClientState,
    /// This and the next two: of the program that started the translator, once one came.
    pub path: Option<String>,
    pub signer: Option<String>,
    pub sha256: Option<[u8; 32]>,
    pub made: i64,
    pub last: Option<i64>,
}
