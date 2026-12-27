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

pub use serve::follow;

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
