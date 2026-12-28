//! What an app that does not respond is waiting for.

use crate::recorder::Shared;

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Answer {
    Waits { on: Who, how: How, circle: bool },
    Busy,
    Unknown,
    Answers,
    Gone,
    Failed(String),
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Who {
    pub pid: u32,
    pub app: Option<u32>,
    pub name: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum How {
    Window,
    Lock,
    Call,
    Com,
    Process,
    Thread,
    Network,
    File,
}

/// Blocks: only through `Shared::work`.
pub fn look(_shared: &Shared, _app: u32) -> Answer {
    Answer::Unknown
}
