//! Acting on processes: identity, protection, kill, suspend, priority, and the worker thread. A4.
//!
//! Stub: there is no worker, nothing can be acted on, and every app counts as protected.

use std::collections::HashMap;
use std::fmt;
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::thread::JoinHandle;

use crate::apps::AppMeta;
use crate::block;
use crate::facts;
use crate::model::{Entry, ProcKey};
use crate::recorder::Shared;
use crate::sample::nt::ProcRaw;

/// Base priority 4, 6, 8, 10 and 13.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Prio {
    Low,
    BelowNormal,
    Normal,
    AboveNormal,
    High,
}

/// Index in `Shared::activity` and `kind` in the table `activity`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Activity {
    Net,
    Mic,
    Camera,
    Location,
}

/// `kind` in the table `rule`. 4 and 5 are kept for phase 6.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum RuleKind {
    Disable = 1,
    Network = 2,
    Priority = 3,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Rule {
    pub id: i64,
    pub kind: RuleKind,
    pub path: String,
    /// A priority rule: the `Prio`.
    pub value: i64,
    /// A priority rule: the class before.
    pub undo: Option<i64>,
    /// The rule it was extended from, for an app that moved.
    pub origin: Option<i64>,
    /// Windows really has it. Not stored.
    pub holds: bool,
}

/// What is in force for one app.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct State {
    /// `Some(false)`: wanted, but Windows does not have it. The same for `blocked`.
    pub disabled: Option<bool>,
    pub blocked: Option<bool>,
    pub prio: Option<Prio>,
    pub paused: bool,
    pub guard: Option<Guard>,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Rules {
    pub list: Vec<Rule>,
    /// Only apps with something to say.
    pub apps: HashMap<u32, State>,
}

/// Why an app may not be acted on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Guard {
    Own,
    Core,
    Critical,
    Security,
    NoPath,
    /// It could not be checked.
    Refused,
}

impl fmt::Display for Guard {
    /// The reason, as shown to the user.
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Guard::Own => "This is Task Control itself",
            Guard::Core => "This is a core part of Windows",
            Guard::Critical => "Windows stops working without this",
            Guard::Security => "This protects your PC",
            Guard::NoPath => "This is part of Windows and has no file",
            Guard::Refused => "Windows does not allow this",
        })
    }
}

/// From the path and facts only, no system call. `lasting` is for disable and block, which
/// refuse more.
pub fn guard_of(_meta: &AppMeta, _lasting: bool) -> Option<Guard> {
    Some(Guard::Refused)
}

/// Work for the control thread.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Job {
    /// Every process of the app, or only one.
    Kill {
        app: u32,
        only: Option<ProcKey>,
    },
    Suspend(u32),
    Resume(u32),
    Disable(u32, bool),
    Network(u32, bool),
    /// `None` takes the rule away.
    Priority(u32, Option<Prio>),
    Look(u32),
    /// Shows the file in Explorer.
    Reveal(u32),
    /// From `Watch`: processes first seen, with their apps.
    Started(Vec<(ProcKey, u32)>),
    /// From `Watch`: processes that do not have the priority their rule gives them.
    Drifted(Vec<(ProcKey, u32)>),
    /// From the writer: the facts of this app have been read.
    Known(u32),
    /// Made by `ask`: a job and the request ID its answer goes to, with `Shared::reply`.
    Asked(u64, Box<Job>),
    Stop,
}

/// Sends `job` to the control thread and returns its request ID. The answer is `Reply::Action`,
/// or `Reply::App` for a `Look`. `None` when there is no such thread.
pub fn ask(shared: &Shared, owner: u8, job: Job) -> Option<u64> {
    let id = Shared::new_id(owner);
    let control = shared.control.get()?;
    control.send(Job::Asked(id, Box::new(job))).ok()?;
    Some(id)
}

/// What an action really did.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Report {
    pub app: u32,
    /// Processes it worked for.
    pub done: u32,
    /// Process ID and reason.
    pub failed: Vec<(u32, String)>,
    pub note: Option<String>,
}

/// What the details panel shows and nothing stores.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Look {
    pub guard: Option<Guard>,
    pub more: facts::More,
    /// Running processes with the name of their user.
    pub procs: Vec<(ProcKey, String)>,
}

/// Starts the control thread. It ends on `Job::Stop`. Here it ends at once, and with it the
/// receiver, so nothing piles up that nobody reads.
pub fn spawn(_shared: Arc<Shared>, jobs: Receiver<Job>, _block: block::Api) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("control".into())
        .spawn(move || drop(jobs))
        .expect("the control thread could not be started")
}

/// The sampler's part: finds what the control thread has to look at. At most 20 us a tick.
#[derive(Default)]
pub struct Watch {}

impl Watch {
    /// Called once a second when there is a process list. `apps` is the app of each process,
    /// `cur` every running app with its values of this second and empty when they are not known,
    /// `started` the processes first seen in this tick.
    pub fn tick(
        &mut self,
        _shared: &Arc<Shared>,
        _procs: &[ProcRaw],
        _apps: &HashMap<ProcKey, u32>,
        _cur: &[Entry],
        _started: &[(ProcKey, u32)],
    ) {
    }
}
