//! The one thread that waits for every notification of Windows. E2.
//!
//! The thread asks `consent`, `system`, `browsers` and `winlog` once for their `sources`.
//! Stub: there is no thread.

use std::sync::Arc;
use std::time::Duration;

use windows::core::Result;
use windows::Win32::Foundation::HANDLE;

use super::Event;
use crate::recorder::Shared;

/// Something that can change, and what its changes mean.
pub trait Source {
    /// Quiet time to wait after a signal.
    const SETTLE: Duration;
    /// Asks Windows to signal these at the next change.
    fn arm(&mut self) -> Vec<HANDLE>;
    /// After a signal, and once at the start. On an error nothing has changed and it is tried
    /// again.
    fn scan(&mut self, ctx: &mut Ctx) -> Result<Vec<Event>>;
}

/// A `Source` as one of a list: a trait with a constant cannot be behind a pointer. Every
/// `Source` is one.
pub trait AnySource {
    fn settle(&self) -> Duration;
    fn arm(&mut self) -> Vec<HANDLE>;
    fn scan(&mut self, ctx: &mut Ctx) -> Result<Vec<Event>>;
}

impl<S: Source> AnySource for S {
    fn settle(&self) -> Duration {
        S::SETTLE
    }

    fn arm(&mut self) -> Vec<HANDLE> {
        Source::arm(self)
    }

    fn scan(&mut self, ctx: &mut Ctx) -> Result<Vec<Event>> {
        Source::scan(self, ctx)
    }
}

/// What each detector file gives the thread. Called on the thread, so nothing has to be `Send`.
pub type Sources = Vec<Box<dyn AnySource>>;

/// Keys and values that differ from the scan before.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Diff {
    pub added: Vec<(String, String)>,
    /// Key, value before, value now.
    pub changed: Vec<(String, String, String)>,
    pub removed: Vec<(String, String)>,
}

/// What the detectors saw last: the table `baseline`.
#[derive(Default)]
pub struct Ctx {}

impl Ctx {
    /// Compares with the scan before and remembers this one. Empty on the first run of `src`.
    pub fn diff(&mut self, _src: &str, _now: Vec<(String, String)>) -> Diff {
        Diff::default()
    }

    pub fn get(&self, _src: &str, _key: &str) -> Option<&str> {
        None
    }

    pub fn set(&mut self, _src: &str, _key: &str, _value: String) {}
}

/// More than 5 events of one scan become one, which lists up to 50.
pub fn few(evs: Vec<Event>, _title: &str) -> Vec<Event> {
    evs
}

/// The running thread.
pub struct Watcher {}

impl Watcher {
    /// Ends the thread and waits for it, at most 500 ms.
    pub fn stop(self) {}
}

pub fn start(_shared: &Arc<Shared>) -> Watcher {
    Watcher {}
}
