//! Uninstalls an app and finds what it leaves behind.
//!
//! Nothing that an uninstall entry names ever runs or deletes with our rights: whoever may write an
//! entry could otherwise do anything. Our own copy, started as the desktop user without
//! administrator rights, does it, and Windows asks the user if the uninstaller wants more.
//!
//! Every function here blocks: run it on the thread "uninstall" or through `Shared::work`.

pub mod find;
pub mod guard;
mod keys;
pub mod list;
pub mod remove;
pub mod run;

use std::path::PathBuf;
use std::sync::Arc;

use crate::recorder::Shared;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Origin {
    /// `HKEY_LOCAL_MACHINE`, 64-bit.
    Machine,
    /// `HKEY_LOCAL_MACHINE` under `WOW6432Node`.
    Machine32,
    /// The hive of the desktop user.
    User,
    Store,
}

#[derive(Clone, PartialEq, Debug)]
pub struct App {
    /// Made by `id`. Never shown.
    pub id: String,
    pub origin: Origin,
    pub name: String,
    pub publisher: String,
    pub version: String,
    pub size: Option<u64>,
    pub date: Option<i64>,
    pub last_used: Option<i64>,
    pub icon: Option<PathBuf>,
    pub folder: Option<PathBuf>,
    pub how: How,
}

#[derive(Clone, PartialEq, Debug)]
pub enum How {
    /// The product code, with its braces.
    Msi(String),
    /// The command line as the entry has it.
    Command(String),
    /// The full name of a package.
    Package(String),
    /// Its uninstaller is gone.
    Missing,
    /// It cannot be uninstalled, and why.
    Refused(&'static str),
}

/// Something an app left. Keys are below the root of their hive, without a `\` at either end.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum What {
    Folder(PathBuf),
    File(PathBuf),
    Key(Hive, String),
    /// Key and name of the value.
    Value(Hive, String, String),
    /// The ID of the service.
    Service(String),
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Hive {
    Machine,
    /// The SID of the user.
    User(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Class {
    Sure,
    Probably,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Find {
    pub what: What,
    pub why: String,
    pub class: Class,
    pub size: Option<u64>,
    pub ticked: bool,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Step {
    Preparing,
    Running {
        since: i64,
    },
    /// The reason.
    StillInstalled(String),
    Searching,
    Finds(Vec<Find>, Notes),
    Removing {
        done: u32,
        of: u32,
    },
    Done(Outcome),
    Failed(String),
}

#[derive(Clone, Default, PartialEq, Debug)]
pub struct Notes {
    pub restart: bool,
    /// Places that could not be read.
    pub not_searched: Vec<String>,
}

#[derive(Clone, Default, PartialEq, Debug)]
pub struct Outcome {
    pub files: u32,
    pub bytes: u64,
    /// Keys, values and services.
    pub entries: u32,
    /// What is still there, and why.
    pub kept: Vec<(What, String)>,
    /// Name of the file with the registry entries, as `remove::Backup::file`.
    pub backup: Option<String>,
}

/// The one app that is being uninstalled, in `Shared::uninstall`. `WM_QUERY_DONE` is posted after
/// each change.
#[derive(Clone, PartialEq, Debug)]
pub struct Flow {
    pub app: App,
    pub step: Step,
}

/// Where the entries of apps are, below a hive.
pub const ENTRIES: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
pub const ENTRIES_32: &str = r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall";

/// The ID of an app: where it comes from, and the name of its key or package.
pub fn id(origin: Origin, name: &str) -> String {
    let from = match origin {
        Origin::Machine => 'm',
        Origin::Machine32 => 'w',
        Origin::User => 'u',
        Origin::Store => 's',
    };
    format!("{from}:{name}")
}

impl App {
    /// Its own entry, as `What::Key` names it. `None` for a Store app. `sid`: the desktop user.
    pub fn entry(&self, sid: &str) -> Option<(Hive, String)> {
        let (_, name) = self.id.split_once(':')?;
        match self.origin {
            Origin::Machine => Some((Hive::Machine, format!(r"{ENTRIES}\{name}"))),
            Origin::Machine32 => Some((Hive::Machine, format!(r"{ENTRIES_32}\{name}"))),
            Origin::User => Some((Hive::User(sid.into()), format!(r"{ENTRIES}\{name}"))),
            Origin::Store => None,
        }
    }
}

/// Starts the flow for `app`. `forced`: without its uninstaller. Refused while there is another.
pub fn begin(s: &Arc<Shared>, app: App, forced: bool) -> Result<(), String> {
    todo!("{s:p} {app:?} {forced}")
}

/// Does not wait for the uninstaller any longer. That goes on by itself.
pub fn stop_waiting(s: &Shared) {
    todo!("{s:p}")
}

/// Back to the list: drops the flow, unless something is being removed.
pub fn close(s: &Shared) {
    todo!("{s:p}")
}

/// Removes these of the finds.
pub fn remove(s: &Arc<Shared>, ticked: Vec<What>) {
    todo!("{s:p} {ticked:?}")
}

pub use remove::{backups, put_back, Backup};
