//! What can be done with an app: the row menu, the questions before it, and the result. A6.
//!
//! The window has one `Flow` for as long as it is open. A screen asks for the menu of an app with
//! `Cmd::AppMenu` and for an action with `Cmd::Act`; everything after that happens here. It gets
//! its menu's `Event::Action`, `Event::Answer` and replies like a screen, and answers with `Cmd`s,
//! but is never drawn.
//!
//! **The right app.** The app is fixed when its menu opens or `act` is called, by its ID, which
//! stands for one file. Every menu has a number of its own that is part of its actions, and every
//! question one that is its tag. A choice or an answer is taken once, and only if it carries the
//! number of what is open, so none can reach an app other than the one it was made for.
//!
//! **Checks.** Those here only keep the user from asking for what cannot work. The one that counts
//! is made by the control thread on the process itself, just before it acts.
//!
//! Widget IDs and actions from `0x8000_0000`, requests with `OWNER`.

use std::mem::take;
use std::ptr::null_mut;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;

use crate::ai::FlagState;
use crate::apps::{self, clean, AppKind, AppMeta};
use crate::control::{self, guard_of, Guard, Job, Prio, Report, State};
use crate::dump;
use crate::facts::Sign;
use crate::lang;
use crate::launch;
use crate::model::{self, ProcKey};
use crate::recorder::{lock, Reply, Shared, WriterMsg};
use crate::ui::details;
use crate::ui::dialog::{Dialog, Look};
use crate::ui::fmt;
use crate::ui::gfx::{Gfx, Rect};
use crate::ui::list::{self, table::group};
use crate::ui::notifications::{self, Choice, Key};
use crate::ui::run::donors;
use crate::ui::screens::{self, ready, Cmd, Page, Panel, Screen};
use crate::ui::theme::Theme;
use crate::ui::widgets::{Event, Menu, MenuItem, Ui};

pub const OWNER: u8 = 8;

/// Actions of the menu: this, the number of the menu from bit 8 on, and the line.
const PICK: u32 = (OWNER as u32) << 28;
/// Most reasons a dialog lists.
const REASONS: usize = 6;
/// What `dump.rs` says after a cancel.
const CANCELLED: &str = "Cancelled"; // lang: no
/// Most characters of a command line that are shown.
const MOST_LINE: usize = 900;
/// Settings that are "0" once the user does not want to be asked again.
const CONFIRM_KILL: &str = "confirm_kill";
const CONFIRM_DISABLE: &str = "confirm_disable";
/// Said on the page and in the question.
pub(super) const CHANGED: &str = n!("The file has changed since your AI looked at it.");

const PRIOS: [Prio; 5] = [
    Prio::Low,
    Prio::BelowNormal,
    Prio::Normal,
    Prio::AboveNormal,
    Prio::High,
];

pub fn prio_name(p: Prio) -> &'static str {
    match p {
        Prio::Low => t!("Low"),
        Prio::BelowNormal => t!("Below normal"),
        Prio::Normal => t!("Normal"),
        Prio::AboveNormal => t!("Above normal"),
        Prio::High => t!("High"),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Verb {
    /// All processes of the app.
    Kill,
    KillOne(ProcKey),
    /// The process and everything it has started.
    KillTree(ProcKey),
    /// What a row of the table of processes shows: the app with what it has started.
    EndRow,
    /// Of that only the app itself.
    EndOwn,
    Suspend,
    Resume,
    SuspendOne(ProcKey),
    ResumeOne(ProcKey),
    /// Shows the command line it was started with.
    CommandLine(ProcKey),
    /// Finds out how large a memory dump gets, asks, and then does `SaveDump`.
    Dump(ProcKey),
    SaveDump(ProcKey),
    CancelDump,
    /// Deletes the file of a dump that was just saved.
    DeleteDump,
    Disable,
    Enable,
    /// Its network.
    Block,
    Unblock,
    /// `None` lets go of the priority that was set.
    Priority(Option<Prio>),
    Efficiency(bool),
    /// Opens the details with the automatic rule: a new one, or `true` for the one it has.
    Rule(bool),
    Details,
    Events,
    /// Of no app: ends the taskbar and desktop, and starts them again.
    RestartShell,
    /// Starts it, with the rights of the user.
    Start,
    /// `Kill` and then `Start`.
    Restart,
    /// Of no app: Windows' own page that shows what takes the space of a disk.
    Storage,
}

impl Verb {
    /// As in the menu.
    fn label(self) -> &'static str {
        match self {
            Verb::Kill | Verb::KillOne(_) | Verb::EndRow | Verb::EndOwn => t!("End", "verb"),
            Verb::KillTree(_) => t!("End with everything it started"),
            Verb::Suspend | Verb::SuspendOne(_) => t!("Suspend"),
            Verb::Resume | Verb::ResumeOne(_) => t!("Resume"),
            Verb::CommandLine(_) => t!("Command line"),
            Verb::Dump(_) | Verb::SaveDump(_) => t!("Save memory dump"),
            Verb::CancelDump => t!("Cancel the memory dump"),
            Verb::DeleteDump => t!("Delete file"),
            Verb::Disable => t!("Disable"),
            Verb::Enable => t!("Enable"),
            Verb::Block => t!("Block network"),
            Verb::Unblock => t!("Allow network"),
            Verb::Priority(_) => t!("CPU priority"),
            Verb::Efficiency(_) => t!("Efficiency mode"),
            Verb::Rule(false) => t!("Add a rule\u{2026}"),
            Verb::Rule(true) => t!("Change the rule\u{2026}"),
            Verb::Details => t!("Details"),
            Verb::Events => t!("Events"),
            Verb::RestartShell => t!("Restart"),
            Verb::Start => t!("Open again"),
            Verb::Restart => t!("End and open again"),
            Verb::Storage => t!("Storage"),
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Verb::Kill | Verb::KillOne(_) | Verb::EndRow | Verb::EndOwn => "close_square",
            Verb::KillTree(_) => "close_circle",
            Verb::Suspend | Verb::SuspendOne(_) => "pause",
            Verb::Resume | Verb::ResumeOne(_) | Verb::Enable => "play",
            Verb::CommandLine(_) => "file",
            Verb::Dump(_) | Verb::SaveDump(_) => "database",
            Verb::CancelDump => "close",
            Verb::DeleteDump => "database",
            Verb::Disable => "forbidden_circle",
            Verb::Block => "wi_fi_off",
            Verb::Unblock => "global",
            Verb::Priority(_) => "speedometer_middle",
            Verb::Efficiency(_) => "bolt",
            Verb::Rule(_) => "pulse",
            Verb::Details => "info_circle",
            Verb::Events => "history",
            Verb::RestartShell | Verb::Restart => "restart",
            Verb::Start => "play",
            Verb::Storage => "server_minimalistic",
        }
    }

    /// That it did not work, as `went` says. A whole sentence for each, as other languages have
    /// other endings.
    fn failed(self, name: &str, went: Went) -> String {
        let all = match self {
            Verb::Kill | Verb::EndOwn => [
                n!("{name} cannot be ended"),
                n!("{name} could not be ended"),
                n!("{name} was only partly ended"),
            ],
            Verb::KillOne(_) => [
                n!("A process of {name} cannot be ended"),
                n!("A process of {name} could not be ended"),
                n!("A process of {name} was only partly ended"),
            ],
            Verb::KillTree(_) => [
                n!("A process of {name} and what it started cannot be ended"),
                n!("A process of {name} and what it started could not be ended"),
                n!("A process of {name} and what it started was only partly ended"),
            ],
            Verb::EndRow => [
                n!("{name} and what it started cannot be ended"),
                n!("{name} and what it started could not be ended"),
                n!("{name} and what it started was only partly ended"),
            ],
            Verb::Suspend => [
                n!("{name} cannot be suspended"),
                n!("{name} could not be suspended"),
                n!("{name} was only partly suspended"),
            ],
            Verb::SuspendOne(_) => [
                n!("A process of {name} cannot be suspended"),
                n!("A process of {name} could not be suspended"),
                n!("A process of {name} was only partly suspended"),
            ],
            Verb::Resume => [
                n!("{name} cannot be resumed"),
                n!("{name} could not be resumed"),
                n!("{name} was only partly resumed"),
            ],
            Verb::ResumeOne(_) => [
                n!("A process of {name} cannot be resumed"),
                n!("A process of {name} could not be resumed"),
                n!("A process of {name} was only partly resumed"),
            ],
            Verb::CommandLine(_) => [
                n!("The command line of {name} cannot be read"),
                n!("The command line of {name} could not be read"),
                n!("The command line of {name} was only partly read"),
            ],
            Verb::Dump(_) | Verb::SaveDump(_) => [
                n!("The memory of {name} cannot be saved"),
                n!("The memory of {name} could not be saved"),
                n!("The memory of {name} was only partly saved"),
            ],
            Verb::CancelDump => [
                n!("The memory dump cannot be cancelled"),
                n!("The memory dump could not be cancelled"),
                n!("The memory dump was only partly cancelled"),
            ],
            Verb::DeleteDump => [
                n!("The memory dump cannot be deleted"),
                n!("The memory dump could not be deleted"),
                n!("The memory dump was only partly deleted"),
            ],
            Verb::Disable => [
                n!("{name} cannot be disabled"),
                n!("{name} could not be disabled"),
                n!("{name} was only partly disabled"),
            ],
            Verb::Enable => [
                n!("{name} cannot be enabled"),
                n!("{name} could not be enabled"),
                n!("{name} was only partly enabled"),
            ],
            Verb::Block => [
                n!("The network of {name} cannot be blocked"),
                n!("The network of {name} could not be blocked"),
                n!("The network of {name} was only partly blocked"),
            ],
            Verb::Unblock => [
                n!("The network of {name} cannot be allowed"),
                n!("The network of {name} could not be allowed"),
                n!("The network of {name} was only partly allowed"),
            ],
            Verb::Priority(_) => [
                n!("The priority of {name} cannot be changed"),
                n!("The priority of {name} could not be changed"),
                n!("The priority of {name} was only partly changed"),
            ],
            Verb::Rule(_) => [
                n!("The rule for {name} cannot be changed"),
                n!("The rule for {name} could not be changed"),
                n!("The rule for {name} was only partly changed"),
            ],
            Verb::Efficiency(true) => [
                n!("Efficiency mode of {name} cannot be turned on"),
                n!("Efficiency mode of {name} could not be turned on"),
                n!("Efficiency mode of {name} was only partly turned on"),
            ],
            Verb::Efficiency(false) => [
                n!("Efficiency mode of {name} cannot be turned off"),
                n!("Efficiency mode of {name} could not be turned off"),
                n!("Efficiency mode of {name} was only partly turned off"),
            ],
            Verb::Details | Verb::Events | Verb::Start => [
                n!("{name} cannot be opened"),
                n!("{name} could not be opened"),
                n!("{name} was only partly opened"),
            ],
            Verb::Storage => [
                n!("The page of Windows about storage cannot be opened"),
                n!("The page of Windows about storage could not be opened"),
                n!("The page of Windows about storage was only partly opened"),
            ],
            Verb::RestartShell => [
                n!("Explorer cannot be restarted"),
                n!("Explorer could not be restarted"),
                n!("Explorer was only partly restarted"),
            ],
            Verb::Restart => [
                n!("{name} cannot be restarted"),
                n!("{name} could not be restarted"),
                n!("{name} was only partly restarted"),
            ],
        };
        lang::get(all[went as usize]).replace("{name}", name)
    }

    /// The same where the app is not known any more. Whole sentences again: "the app" put in for a
    /// name has no case in other languages.
    fn failed_unknown(self, partly: bool) -> String {
        let all = match self {
            Verb::Kill | Verb::EndOwn => [
                n!("The app could not be ended"),
                n!("The app was only partly ended"),
            ],
            Verb::KillOne(_) => [
                n!("A process of the app could not be ended"),
                n!("A process of the app was only partly ended"),
            ],
            Verb::KillTree(_) => [
                n!("A process of the app and what it started could not be ended"),
                n!("A process of the app and what it started was only partly ended"),
            ],
            Verb::EndRow => [
                n!("The app and what it started could not be ended"),
                n!("The app and what it started was only partly ended"),
            ],
            Verb::Suspend => [
                n!("The app could not be suspended"),
                n!("The app was only partly suspended"),
            ],
            Verb::SuspendOne(_) => [
                n!("A process of the app could not be suspended"),
                n!("A process of the app was only partly suspended"),
            ],
            Verb::Resume => [
                n!("The app could not be resumed"),
                n!("The app was only partly resumed"),
            ],
            Verb::ResumeOne(_) => [
                n!("A process of the app could not be resumed"),
                n!("A process of the app was only partly resumed"),
            ],
            Verb::CommandLine(_) => [
                n!("The command line of the app could not be read"),
                n!("The command line of the app was only partly read"),
            ],
            Verb::Dump(_) | Verb::SaveDump(_) => [
                n!("The memory of the app could not be saved"),
                n!("The memory of the app was only partly saved"),
            ],
            Verb::Disable => [
                n!("The app could not be disabled"),
                n!("The app was only partly disabled"),
            ],
            Verb::Enable => [
                n!("The app could not be enabled"),
                n!("The app was only partly enabled"),
            ],
            Verb::Block => [
                n!("The network of the app could not be blocked"),
                n!("The network of the app was only partly blocked"),
            ],
            Verb::Unblock => [
                n!("The network of the app could not be allowed"),
                n!("The network of the app was only partly allowed"),
            ],
            Verb::Priority(_) => [
                n!("The priority of the app could not be changed"),
                n!("The priority of the app was only partly changed"),
            ],
            Verb::Efficiency(true) => [
                n!("Efficiency mode of the app could not be turned on"),
                n!("Efficiency mode of the app was only partly turned on"),
            ],
            Verb::Efficiency(false) => [
                n!("Efficiency mode of the app could not be turned off"),
                n!("Efficiency mode of the app was only partly turned off"),
            ],
            Verb::Start => [
                n!("The app could not be opened"),
                n!("The app was only partly opened"),
            ],
            Verb::Restart => [
                n!("The app could not be restarted"),
                n!("The app was only partly restarted"),
            ],
            // The others have no name in their sentence, or never get here.
            _ => return self.failed("", if partly { Went::Partly } else { Went::Not }),
        };
        lang::get(all[usize::from(partly)]).into()
    }
}

/// How something did not work: the place of its sentence in `Verb::failed`.
#[derive(Clone, Copy)]
enum Went {
    Cannot,
    Not,
    Partly,
}

/// An app as it is now.
struct Subject {
    meta: AppMeta,
    state: State,
    procs: Vec<ProcKey>,
    /// It is Windows' own, by the rule of the lists.
    part: bool,
}

impl Subject {
    fn of(shared: &Shared, app: u32) -> Option<Subject> {
        let meta = lock(&shared.apps).meta(app).cloned()?;
        let state = lock(&shared.rules).apps.get(&app).cloned();
        let window = lock(&shared.windowed)
            .as_ref()
            .is_some_and(|w| w.contains(&app));
        let live = lock(&shared.live);
        let mine = live.procs.iter().filter(|p| *p.1 == app);
        Some(Subject {
            part: apps::kind(&meta, window) == AppKind::Windows,
            meta,
            state: state.unwrap_or_default(),
            procs: mine.map(|p| *p.0).collect(),
        })
    }

    /// Why it is protected. `lasting` is for what stays after a restart.
    fn guard(&self, lasting: bool) -> Option<String> {
        let guard = guard_of(&self.meta, lasting).or(self.state.guard)?;
        // Not everything that is known by its name only is part of Windows.
        if guard == Guard::NoPath && self.meta.path.contains('.') {
            return Some(t!("Its file is not known").into());
        }
        Some(guard.to_string())
    }

    fn why_not(&self, verb: Verb) -> Option<String> {
        let idle = || {
            self.procs
                .is_empty()
                .then(|| t!("It is not running").into())
        };
        match verb {
            Verb::Kill | Verb::Suspend => self.guard(false).or_else(idle),
            // The app itself may have ended while what it started runs: see `begin_row`.
            Verb::EndRow | Verb::EndOwn => self.guard(false),
            Verb::Restart => self.guard(false).or_else(idle).or_else(|| self.no_file()),
            Verb::Start if !self.procs.is_empty() => Some(t!("It is running").into()),
            Verb::Start => self.no_file(),
            Verb::KillOne(key) | Verb::KillTree(key) | Verb::SuspendOne(key) => {
                self.guard(false).or_else(|| self.gone(key))
            }
            Verb::Dump(key) | Verb::SaveDump(key) => self.guard(false).or_else(|| self.gone(key)),
            // It only reads.
            Verb::CommandLine(key) => self.gone(key),
            Verb::Disable | Verb::Block => self.guard(true),
            Verb::Efficiency(true) | Verb::Rule(false) => self.guard(true),
            Verb::Priority(Some(_)) => {
                // The rule is for a path.
                let bare = !self.meta.path.contains('\\');
                self.guard(false)
                    .or_else(|| self.guard(true).filter(|_| bare))
            }
            // What was done can be taken back whatever the app is now.
            Verb::Resume
            | Verb::ResumeOne(_)
            | Verb::Enable
            | Verb::Unblock
            | Verb::Efficiency(false)
            | Verb::Rule(true)
            | Verb::Priority(None) => None,
            Verb::Events => (!ready(Page::Events)).then(|| t!("There is no such page").into()),
            Verb::Details
            | Verb::RestartShell
            | Verb::Storage
            | Verb::CancelDump
            | Verb::DeleteDump => None,
        }
    }

    fn no_file(&self) -> Option<String> {
        let known = self.meta.path.contains('\\') && apps::is_file_path(&self.meta.path);
        (!known).then(|| t!("Its file is not known").into())
    }

    fn gone(&self, key: ProcKey) -> Option<String> {
        let gone = !self.procs.contains(&key);
        gone.then(|| t!("This process has ended already").into())
    }

    /// True for what may belong to Windows: that is always asked about.
    fn windows(&self) -> bool {
        let path = &self.meta.path;
        self.part || !apps::is_file_path(path) || apps::under(path, apps::windows_dir())
    }

    /// The question before `verb` and the setting that turns it off, if it can be turned off.
    /// `started` is for `KillTree`, and for `EndRow` the programs of other apps in the row.
    fn question(
        &self,
        verb: Verb,
        tag: u32,
        started: &[Started],
    ) -> Option<(Dialog, Option<&'static str>)> {
        let name = &self.meta.name;
        let windows = self.windows();
        let procs = self.procs.len();
        let ends = tn!(
            n = procs,
            "{n} process will be ended.",
            "{n} processes will be ended."
        );
        let lost = t!("Work that is not saved is lost.");
        let left_alone = |left: &[&Started]| {
            let list = names(left);
            tf!("Protected and left alone: {list}.", list = list)
        };
        let (title, mut text, key) = match verb {
            Verb::Kill => (
                tf!("End {name}?", name = name),
                format!("{ends} {lost}"),
                CONFIRM_KILL,
            ),
            Verb::Restart => (
                tf!("End {name} and open it again?", name = name),
                format!("{ends} {lost}"),
                CONFIRM_KILL,
            ),
            Verb::KillOne(key) => {
                let one = tf!("Process {pid} will be ended.", pid = key.pid);
                (
                    tf!("End one process of {name}?", name = name),
                    format!("{one} {lost}"),
                    CONFIRM_KILL,
                )
            }
            Verb::KillTree(key) => {
                let (left, end): (Vec<_>, Vec<_>) = started.iter().partition(|s| s.guarded);
                let title = tn!(
                    n = end.len(),
                    "End {name} and {n} process it started?",
                    "End {name} and {n} processes it started?",
                    name = name
                );
                let mut text = match end.is_empty() {
                    true => tf!(
                        "Process {pid} of {name} will be ended.",
                        pid = key.pid,
                        name = name
                    ),
                    false => tf!(
                        "Process {pid} of {name} will be ended, with what it started: {list}.",
                        pid = key.pid,
                        name = name,
                        list = names(&end)
                    ),
                };
                text = format!("{text} {lost}");
                if !left.is_empty() {
                    text = format!("{text} {}", left_alone(&left));
                }
                (title, text, "")
            }
            Verb::EndRow if !started.is_empty() => {
                let (left, end): (Vec<_>, Vec<_>) = started.iter().partition(|s| s.guarded);
                let title = match (self.procs.is_empty(), end.is_empty()) {
                    (_, true) => tf!("End {name}?", name = name),
                    (true, _) => tn!(
                        n = end.len(),
                        "End {n} program that {name} started?",
                        "End {n} programs that {name} started?",
                        name = name
                    ),
                    _ => tn!(
                        n = end.len(),
                        "End {name} and {n} program it started?",
                        "End {name} and {n} programs it started?",
                        name = name
                    ),
                };
                let mut text = match self.procs.is_empty() {
                    // All that it started is protected: there is no list.
                    true if end.is_empty() => tf!("{name} itself has ended.", name = name),
                    true => tf!(
                        "{name} itself has ended. It started: {list}.",
                        name = name,
                        list = names(&end)
                    ),
                    false => ends.clone(),
                };
                if !self.procs.is_empty() && !end.is_empty() {
                    text = tn!(
                        n = procs,
                        "{n} process of {name} will be ended, with what it started: {list}.",
                        "{n} processes of {name} will be ended, with what it started: {list}.",
                        name = name,
                        list = names(&end)
                    );
                }
                text = format!("{text} {lost}");
                if !left.is_empty() {
                    text = format!("{text} {}", left_alone(&left));
                }
                (title, text, "")
            }
            // The app runs elsewhere too, started by another one.
            Verb::EndRow => {
                let goes_on = t!("What another program has started of it goes on.");
                (
                    tf!("End {name}?", name = name),
                    format!("{ends} {lost} {goes_on}"),
                    CONFIRM_KILL,
                )
            }
            Verb::Disable => {
                let mut text = t!("It cannot start until you enable it again.").to_string();
                if !self.procs.is_empty() {
                    let now = tn!(
                        n = procs,
                        "{n} process will be ended now.",
                        "{n} processes will be ended now."
                    );
                    text = format!("{text} {now} {lost}");
                }
                if !self.meta.package.is_empty() {
                    let anyway = t!("If Windows starts it anyway, it is ended at once.");
                    text = format!("{text} {anyway}");
                }
                (tf!("Disable {name}?", name = name), text, CONFIRM_DISABLE)
            }
            Verb::Block if windows => (
                tf!("Block the network of {name}?", name = name),
                t!("It cannot use the network until you allow it again.").into(),
                "",
            ),
            _ => return None,
        };
        let path = &self.meta.path;
        // Whoever named the file must not write lines of ours, nor turn the text around.
        let file = clean(path, MOST_LINE);
        let about = match self.meta.sign {
            _ if !path.contains('\\') => Some(tf!(
                "Its file is not known. Its name is\n{path}",
                path = file
            )),
            _ if self.part => Some(tf!(
                "This is part of Windows. Without it, Windows may not work as it should.\n{path}",
                path = file
            )),
            Sign::Valid => None,
            Sign::Unknown => Some(tf!(
                "Its signature has not been checked yet. Its file is\n{path}",
                path = file
            )),
            Sign::None | Sign::Bad => Some(tf!(
                "It has no valid signature. Its file is\n{path}",
                path = file
            )),
        };
        if let Some(about) = about {
            text += &format!("\n\n{about}");
        }
        let key = Some(key).filter(|k| !windows && !k.is_empty());
        let dialog = Dialog {
            owner: OWNER,
            tag,
            title,
            text,
            check: key.map(|_| t!("Don't ask again")),
            buttons: vec![
                (t!("Cancel").into(), Look::Plain),
                (
                    match verb {
                        Verb::KillTree(_) => t!("End all").into(),
                        Verb::EndRow if !started.is_empty() => t!("End all").into(),
                        Verb::Restart => t!("End and open").into(),
                        _ => verb.label().into(),
                    },
                    Look::Danger,
                ),
            ],
        };
        Some((dialog, key))
    }
}

/// A process that another one has started.
struct Started {
    name: String,
    guarded: bool,
}

/// What runs of all that `key` and its children have started.
fn started(shared: &Shared, key: ProcKey) -> Vec<Started> {
    let all = lock(&shared.live).proc_now.clone();
    let below = model::below(&all, key).into_iter().skip(1);
    let apps: Vec<u32> = below
        .filter_map(|k| all.iter().find(|p| p.key == k).map(|p| p.app))
        .collect();
    named(shared, &apps)
}

/// One for each process, which is of the app at its place in `apps`.
fn named(shared: &Shared, apps: &[u32]) -> Vec<Started> {
    let reg = lock(&shared.apps);
    let rules = lock(&shared.rules);
    let one = |app: &u32| {
        let meta = reg.meta(*app).cloned().unwrap_or_default();
        let live = rules.apps.get(app).and_then(|s| s.guard);
        Started {
            guarded: guard_of(&meta, false).or(live).is_some(),
            name: meta.name,
        }
    };
    apps.iter().map(one).collect()
}

/// "Notes, Paint (3) and 2 more".
fn names(of: &[&Started]) -> String {
    let mut all: Vec<(&str, usize)> = Vec::new();
    for s in of {
        match all.iter_mut().find(|a| a.0 == s.name) {
            Some(a) => a.1 += 1,
            None => all.push((&s.name, 1)),
        }
    }
    // Where some are not named, it is those with the fewest.
    if all.len() > REASONS {
        all.sort_by_key(|a| std::cmp::Reverse(a.1));
    }
    let one = |(name, n): &(&str, usize)| match n {
        1 => short(name),
        n => format!("{} ({n})", short(name)),
    };
    let mut out: Vec<String> = all.iter().take(REASONS).map(one).collect();
    let more: usize = all.iter().skip(REASONS).map(|a| a.1).sum();
    let last = match more {
        0 if out.len() > 1 => out.pop(),
        0 => None,
        n => Some(tf!("{n} more", n = n)),
    };
    let out = out.join(", ");
    last.map_or(out.clone(), |last| {
        tf!("{out} and {last}", out = out, last = last)
    })
}

/// Why `verb` cannot be done with `app` now, for a button that is gray then.
pub fn why_not(shared: &Shared, app: u32, verb: Verb) -> Option<String> {
    match Subject::of(shared, app) {
        Some(s) => s.why_not(verb),
        None => Some(t!("This app is not known").into()),
    }
}

/// Leaves room for the rest of a menu.
fn short(name: &str) -> String {
    match name.char_indices().nth(40) {
        Some((at, _)) => format!("{}\u{2026}", name[..at].trim_end()),
        None => name.into(),
    }
}

#[derive(Clone, Copy)]
enum Pick {
    Do(Verb),
    /// Opens the menu of priorities.
    Priorities,
}

/// The menu opened last.
struct Opened {
    number: u32,
    app: u32,
    owner: u32,
    anchor: Rect,
    picks: Vec<Pick>,
}

struct Asked {
    tag: u32,
    app: u32,
    verb: Verb,
    /// The entry in Alerts that this is the answer to.
    entry: Option<Key>,
    /// The setting behind its check box.
    key: Option<&'static str>,
    /// The apps that a question about a row has named.
    row: Vec<u32>,
}

#[derive(PartialEq, Debug)]
enum After {
    Copy(String),
    /// The file of a dump: "Delete file" or "Copy path".
    Dump(String),
}

/// Starts a program with the rights of one of these processes.
type Start = fn(&str, &[u32]) -> Result<(), String>;

fn start(command: &str, donors: &[u32]) -> Result<(), String> {
    launch::run(&launch::find(command)?, false, donors).map(|_| ())
}

type Starting = (u64, Receiver<Result<(), String>>);

pub struct Flow {
    pub shared: Arc<Shared>,
    out: Vec<Cmd>,
    /// Number of the last menu or question.
    last: u32,
    menu: Option<Opened>,
    /// Questions without an answer.
    asked: Vec<Asked>,
    /// Requests to the control thread, and the entry in Alerts that each is about.
    sent: Vec<(u64, u32, Verb, Option<Key>)>,
    /// Programs that are being started: request ID, and the same.
    starting: Vec<Starting>,
    start: Start,
    /// What the second button of the dialog with this tag does.
    after: Vec<(u32, After)>,
}

impl Flow {
    pub fn new(shared: &Arc<Shared>) -> Flow {
        Flow {
            shared: shared.clone(),
            out: Vec::new(),
            last: 0,
            menu: None,
            asked: Vec::new(),
            sent: Vec::new(),
            starting: Vec::new(),
            start,
            after: Vec::new(),
        }
    }

    /// The menu of `app`, for the widget `owner` at `anchor`.
    pub fn menu(&mut self, app: u32, owner: u32, anchor: Rect) -> Option<Menu> {
        // The button of an open row asks for the priorities alone.
        if owner == list::PRIORITY {
            return self.priorities(app, owner, anchor);
        }
        self.app_menu(app, owner, anchor, false)
    }

    /// The same for a row in the table of processes: it ends what the row shows, and says that all
    /// else is for the app alone.
    pub fn row_menu(&mut self, app: u32, owner: u32, anchor: Rect) -> Option<Menu> {
        self.app_menu(app, owner, anchor, true)
    }

    fn app_menu(&mut self, app: u32, owner: u32, anchor: Rect, row: bool) -> Option<Menu> {
        let s = Subject::of(&self.shared, app)?;
        let members = match row {
            true => group::members(&self.shared, app),
            false => Vec::new(),
        };
        let others = members.iter().any(|m| m.1 != app);
        let state = &s.state;
        let mut items = vec![MenuItem::note(short(&s.meta.name))];
        if let Some(why) = s.guard(false) {
            items.push(MenuItem::note(why));
        } else {
            if let Some(why) = s.guard(true) {
                items.push(MenuItem::note(t!(
                    "Cannot be disabled, blocked or have a rule"
                )));
                items.push(MenuItem::note(why));
            }
            if s.procs.is_empty() {
                items.push(MenuItem::note(t!("Not running")));
            }
        }
        let either = |on: bool, back: Verb, forth: Verb| Pick::Do(if on { back } else { forth });
        let mut picks = vec![
            Pick::Do(if row { Verb::EndRow } else { Verb::Kill }),
            either(state.paused, Verb::Resume, Verb::Suspend),
            // A rule that Windows has lost can be made again.
            either(state.disabled == Some(true), Verb::Enable, Verb::Disable),
            either(state.blocked == Some(true), Verb::Unblock, Verb::Block),
            Pick::Priorities,
            Pick::Do(Verb::Efficiency(!state.efficiency)),
            Pick::Do(Verb::Rule(state.auto.is_some())),
        ];
        let line = picks.len();
        if ready(Page::Events) {
            picks.push(Pick::Do(Verb::Events));
        }
        // Its own panel has no use for it.
        if screens::owner(owner) != Some(Panel::App(app).owner()) {
            picks.push(Pick::Do(Verb::Details));
        }
        let first = self.open(app, owner, anchor, picks.clone());
        for (i, pick) in picks.into_iter().enumerate() {
            if i == line {
                items.push(MenuItem::separator());
            }
            if i == 1 && others {
                items.push(MenuItem::separator());
                let name = short(&s.meta.name);
                let only = tf!("Only {name}, not what it started", name = name);
                items.push(MenuItem::note(only));
            }
            let (verb, why) = match pick {
                Pick::Do(Verb::EndRow) if members.is_empty() => {
                    (Verb::EndRow, Some(t!("It is not running").into()))
                }
                Pick::Do(verb) => (verb, s.why_not(verb)),
                Pick::Priorities => {
                    let set = Verb::Priority(Some(Prio::Normal));
                    // One that is set can be taken away.
                    (set, s.why_not(set).filter(|_| state.prio.is_none()))
                }
            };
            let item = MenuItem::new(verb.label(), first + i as u32);
            let item = match verb {
                // It is on, and choosing it turns it off.
                Verb::Efficiency(false) => item.checked(true),
                _ => item.icon(verb.icon()),
            };
            items.push(match why {
                Some(why) => item.disabled(why),
                None => item,
            });
        }
        Some(Menu {
            owner,
            anchor,
            items,
        })
    }

    /// The menu of one process of `app`.
    pub fn process_menu(
        &mut self,
        app: u32,
        key: ProcKey,
        owner: u32,
        anchor: Rect,
    ) -> Option<Menu> {
        let s = Subject::of(&self.shared, app)?;
        let title = tf!("{name}, ID {id}", name = short(&s.meta.name), id = key.pid);
        let mut items = vec![MenuItem::note(title)];
        let guard = s.guard(false);
        let free = guard.is_none();
        items.extend(guard.map(MenuItem::note));
        let verbs = [
            Verb::KillOne(key),
            Verb::KillTree(key),
            match s.state.frozen.contains(&key) {
                true => Verb::ResumeOne(key),
                false => Verb::SuspendOne(key),
            },
            match dump::now() {
                Some(s) if s.pid == key.pid => Verb::CancelDump,
                _ => Verb::Dump(key),
            },
            Verb::CommandLine(key),
        ];
        let first = self.open(app, owner, anchor, verbs.map(Pick::Do).to_vec());
        for (verb, action) in verbs.into_iter().zip(first..) {
            if matches!(verb, Verb::Dump(_) | Verb::CancelDump) {
                items.push(MenuItem::separator());
            }
            let alone = matches!(verb, Verb::KillTree(_)) && started(&self.shared, key).is_empty();
            let why = s.why_not(verb);
            let why = why.or_else(|| alone.then(|| t!("It has started nothing that runs").into()));
            // The control thread refuses it too.
            let busy = matches!(verb, Verb::Dump(_)) && dump::now().is_some();
            let why = why.or_else(|| busy.then(|| t!("Another one is being saved").into()));
            let item = MenuItem::new(verb.label(), action).icon(verb.icon());
            items.push(match why {
                Some(why) => item.disabled(why),
                None => item,
            });
        }
        if free {
            items.push(MenuItem::note(t!("The Delete key ends it too")));
        }
        Some(Menu {
            owner,
            anchor,
            items,
        })
    }

    /// The menu of priorities, in place of the one it was chosen in.
    fn priorities(&mut self, app: u32, owner: u32, anchor: Rect) -> Option<Menu> {
        let s = Subject::of(&self.shared, app)?;
        let verbs = PRIOS.map(Some).into_iter().chain([None]);
        let picks = verbs.clone().map(|p| Pick::Do(Verb::Priority(p)));
        let first = self.open(app, owner, anchor, picks.collect());
        let mut items = vec![
            MenuItem::note(short(&s.meta.name)),
            MenuItem::note(t!("CPU priority")),
        ];
        for (prio, action) in verbs.zip(first..) {
            let item = MenuItem::new(prio.map_or(t!("Not set"), prio_name), action);
            let item = item.checked(prio == s.state.prio);
            items.push(match s.why_not(Verb::Priority(prio)) {
                Some(why) => item.disabled(why),
                None => item,
            });
        }
        Some(Menu {
            owner,
            anchor,
            items,
        })
    }

    /// Gives a menu its number. Returns the action of its first pick.
    fn open(&mut self, app: u32, owner: u32, anchor: Rect, picks: Vec<Pick>) -> u32 {
        let number = self.next() & 0xFFFF;
        self.menu = Some(Opened {
            number,
            app,
            owner,
            anchor,
            picks,
        });
        PICK | number << 8
    }

    fn next(&mut self) -> u32 {
        self.last = self.last.wrapping_add(1);
        self.last
    }

    /// Does what was chosen in the open menu. False for a menu that is not open any more.
    fn choose(&mut self, action: u32) -> bool {
        let number = (action ^ PICK) >> 8;
        let Some(menu) = self.menu.take_if(|m| m.number == number) else {
            return false;
        };
        match menu.picks.get((action & 0xFF) as usize) {
            Some(Pick::Do(verb)) => self.act(menu.app, *verb),
            Some(Pick::Priorities) => {
                let next = self.priorities(menu.app, menu.owner, menu.anchor);
                self.out.extend(next.map(Cmd::Menu));
            }
            None => return false,
        }
        true
    }

    /// Does it, after asking the user where that is needed.
    pub fn act(&mut self, app: u32, verb: Verb) {
        self.begin(app, verb, None);
    }

    /// The same for an entry in Alerts. For a flag of the AI, ending and disabling are always
    /// asked about, whatever the settings say: the words that led here are not the user's.
    /// `changed`: the file is not the one the AI looked at.
    pub fn act_for(&mut self, key: Key, app: u32, verb: Verb, changed: bool) {
        self.begin(app, verb, Some((key, changed)));
    }

    fn begin(&mut self, app: u32, verb: Verb, entry: Option<(Key, bool)>) {
        match verb {
            Verb::Details => return self.out.push(Cmd::Open(Panel::App(app))),
            Verb::Events => return self.out.push(Cmd::Filter(Page::Events, app)),
            Verb::RestartShell => return self.ask_restart(),
            Verb::CancelDump => return dump::cancel(),
            Verb::EndRow | Verb::EndOwn => return self.begin_row(app, verb, None),
            Verb::Storage => return self.open_storage(),
            _ => {}
        }
        let Some(s) = Subject::of(&self.shared, app) else {
            return self.tell(verb.label().into(), t!("This app is not known").into());
        };
        // It can have changed since the menu was opened.
        if let Some(why) = s.why_not(verb) {
            return self.tell(verb.failed(&s.meta.name, Went::Cannot), why);
        }
        if verb == Verb::Priority(None) && s.state.prio.is_none() {
            return;
        }
        if let Verb::Rule(has) = verb {
            if !has {
                details::add_rule(app);
            }
            return self.out.push(Cmd::Open(Panel::App(app)));
        }
        let started = match verb {
            Verb::KillTree(key) => started(&self.shared, key),
            _ => Vec::new(),
        };
        let verb = match verb {
            Verb::KillTree(key) if started.is_empty() => Verb::KillOne(key),
            verb => verb,
        };
        let tag = self.next();
        let off = |key: &str| {
            let settings = lock(&self.shared.settings);
            settings.get(key).is_some_and(|v| v == "0")
        };
        let mut question = s.question(verb, tag, &started);
        if let (Some((dialog, key)), Some((Key::Flag(_), changed))) = (&mut question, entry) {
            (dialog.check, *key) = (None, None);
            if changed {
                dialog.text = format!("{}\n\n{}", lang::get(CHANGED), dialog.text);
            }
        }
        let entry = entry.map(|e| e.0);
        match question {
            Some((dialog, key)) if !key.is_some_and(off) => {
                self.asked.push(Asked {
                    tag,
                    app,
                    verb,
                    entry,
                    key,
                    row: Vec::new(),
                });
                self.out.push(Cmd::Ask(dialog));
            }
            _ => self.send(app, verb, entry),
        }
    }

    /// Ends what a row shows, or of that only the app. `named` are the apps of the question that
    /// was just answered with yes. Without it, or if the row has got others since, it asks.
    fn begin_row(&mut self, app: u32, verb: Verb, named_before: Option<&[u32]>) {
        let Some(mut s) = Subject::of(&self.shared, app) else {
            return self.tell(verb.label().into(), t!("This app is not known").into());
        };
        let mut row = group::members(&self.shared, app);
        if verb == Verb::EndOwn {
            row.retain(|m| m.1 == app);
        }
        let idle = || row.is_empty().then(|| t!("It is not running").into());
        if let Some(why) = s.why_not(verb).or_else(idle) {
            return self.tell(verb.failed(&s.meta.name, Went::Cannot), why);
        }
        let others: Vec<u32> = row.iter().map(|m| m.1).filter(|a| *a != app).collect();
        let started = named(&self.shared, &others);
        let own = row.len() - others.len();
        if others.is_empty() && own == s.procs.len() && named_before.is_none() {
            return self.begin(app, Verb::Kill, None);
        }
        let new = |before: &[u32]| {
            let mut all = others.iter().zip(&started);
            all.any(|(a, s)| !s.guarded && !before.contains(a))
        };
        if verb == Verb::EndOwn || named_before.is_some_and(|b| !new(b)) {
            let procs = row.iter().map(|m| m.0).collect();
            return self.request(app, verb, None, Job::KillRow { app, procs });
        }
        s.procs = row.iter().filter(|m| m.1 == app).map(|m| m.0).collect();
        let tag = self.next();
        let Some((mut dialog, key)) = s.question(verb, tag, &started) else {
            return;
        };
        let off = key.is_some_and(|key| {
            let settings = lock(&self.shared.settings);
            settings.get(key).is_some_and(|v| v == "0")
        });
        if off {
            return self.begin_row(app, verb, Some(&[]));
        }
        if own > 0 && started.iter().any(|s| !s.guarded) {
            let only = tf!("Only {name}", name = short(&s.meta.name));
            dialog.buttons.push((only, Look::Danger));
        }
        self.asked.push(Asked {
            tag,
            app,
            verb,
            entry: None,
            key,
            row: others,
        });
        self.out.push(Cmd::Ask(dialog));
    }

    fn ask_restart(&mut self) {
        let tag = self.next();
        self.asked.push(Asked {
            tag,
            app: 0,
            verb: Verb::RestartShell,
            entry: None,
            key: None,
            row: Vec::new(),
        });
        self.out.push(Cmd::Ask(Dialog {
            owner: OWNER,
            tag,
            title: t!("Restart Explorer?").into(),
            text: t!(
                "The taskbar and the desktop disappear for a moment. Open folder windows close \
                 and do not come back."
            )
            .into(),
            check: None,
            buttons: vec![
                (t!("Cancel").into(), Look::Plain),
                (t!("Restart").into(), Look::Main),
            ],
        }));
    }

    /// `button` of the dialog with `tag`; 0 is the one that changes nothing.
    fn answered(&mut self, tag: u32, button: u8, checked: bool) {
        let yes = button == 1;
        if let Some(at) = self.after.iter().position(|a| a.0 == tag) {
            match self.after.swap_remove(at).1 {
                _ if button == 0 => {}
                After::Dump(path) if yes => self.delete_dump(path),
                After::Copy(text) | After::Dump(text) => {
                    if !copy(&text) {
                        let why = t!("Another program is using the clipboard. Try again.");
                        self.tell(t!("It was not copied").into(), why.into());
                    }
                }
            }
            return;
        }
        let Some(at) = self.asked.iter().position(|a| a.tag == tag) else {
            return; // what only tells something
        };
        let Asked {
            app,
            verb,
            entry,
            key,
            row,
            ..
        } = self.asked.remove(at);
        if verb == Verb::EndRow && button == 2 {
            return self.begin_row(app, Verb::EndOwn, Some(&[]));
        }
        if !yes {
            return;
        }
        if let (true, Some(key), Some(writer)) = (checked, key, self.shared.writer.get()) {
            let _ = writer.send(WriterMsg::Setting(key.into(), "0".into()));
        }
        match verb {
            Verb::EndRow => self.begin_row(app, verb, Some(&row)),
            _ => self.send(app, verb, entry),
        }
    }

    fn delete_dump(&mut self, path: String) {
        let job = Job::DeleteDump(path.into());
        match control::ask(&self.shared, OWNER, job) {
            Some(id) => self.sent.push((id, 0, Verb::DeleteDump, None)),
            None => self.tell(
                t!("Nothing was done").into(),
                t!("Task Control cannot do this now. Start it again and try once more.").into(),
            ),
        }
    }

    /// Opens the page of Windows that shows what takes the space, without administrator rights.
    fn open_storage(&mut self) {
        let (id, (tx, rx)) = (Shared::new_id(OWNER), channel());
        let (start, donors) = (self.start, donors(&self.shared));
        self.starting.push((id, rx));
        self.shared.work(id, move || {
            let _ = tx.send(start("explorer.exe ms-settings:storagesense", &donors)); // lang: no
            Reply::Done
        });
    }

    /// `verb` has worked, so the entry it came from is dealt with.
    fn decided(&self, verb: Verb, entry: Option<Key>) {
        // What is taken back waits again.
        let back = matches!(
            verb,
            Verb::Enable | Verb::Unblock | Verb::Priority(None) | Verb::Efficiency(false)
        );
        let (state, did) = match back {
            true => (FlagState::Waiting, None),
            false => (FlagState::Acted, Some(verb)),
        };
        let choice = match entry {
            Some(Key::Flag(id)) => Choice::Flag(id, state, did),
            Some(Key::Alert(id)) => Choice::Alert(id, state, did.and_then(notifications::act_of)),
            None => return,
        };
        notifications::decide(&self.shared, choice);
    }

    fn send(&mut self, app: u32, verb: Verb, entry: Option<Key>) {
        let job = match verb {
            Verb::Start => Job::Open(app),
            Verb::Restart => Job::Restart(app),
            Verb::Kill => Job::Kill { app, only: None },
            Verb::KillOne(key) => Job::Kill {
                app,
                only: Some(key),
            },
            Verb::KillTree(root) => Job::KillTree { app, root },
            Verb::Suspend => Job::Suspend(app),
            Verb::Resume => Job::Resume(app),
            Verb::SuspendOne(key) => Job::SuspendOne(app, key),
            Verb::ResumeOne(key) => Job::ResumeOne(app, key),
            Verb::CommandLine(key) => Job::CommandLine(app, key),
            Verb::Disable => Job::Disable(app, true),
            Verb::Enable => Job::Disable(app, false),
            Verb::Block => Job::Network(app, true),
            Verb::Unblock => Job::Network(app, false),
            Verb::Priority(prio) => Job::Priority(app, prio),
            Verb::Efficiency(on) => Job::Efficiency(app, on),
            Verb::RestartShell => Job::RestartShell,
            Verb::Dump(key) => Job::Estimate(app, key),
            Verb::SaveDump(key) => Job::Dump { app, key },
            // Only with what the row shows: see `begin_row`.
            Verb::EndRow | Verb::EndOwn => return,
            Verb::Details
            | Verb::Events
            | Verb::Rule(_)
            | Verb::Storage
            | Verb::CancelDump
            | Verb::DeleteDump => return,
        };
        self.request(app, verb, entry, job);
    }

    fn request(&mut self, app: u32, verb: Verb, entry: Option<Key>, job: Job) {
        match control::ask(&self.shared, OWNER, job) {
            Some(id) => self.sent.push((id, app, verb, entry)),
            None => self.tell(
                t!("Nothing was done").into(),
                t!("Task Control cannot do this now. Start it again and try once more.").into(),
            ),
        }
    }

    /// A dialog without a question.
    fn tell(&mut self, title: String, text: String) {
        self.out.push(Cmd::Ask(Dialog {
            owner: OWNER,
            tag: 0,
            title,
            text,
            check: None,
            buttons: vec![(t!("Close").into(), Look::Plain)],
        }));
    }

    /// Shows a command line, which can be copied as a whole.
    fn show_line(&mut self, app: u32, key: ProcKey, line: String) {
        let name = lock(&self.shared.apps)
            .meta(app)
            .map_or(String::new(), |m| short(&m.name));
        let title = tf!("Command line of {name}, ID {id}", name = name, id = key.pid);
        let mut text: String = line.chars().take(MOST_LINE).collect();
        if text.len() < line.len() {
            text = format!("{text}\u{2026}\n\n{}", t!("Copy takes all of it."));
        }
        if line.trim().is_empty() {
            return self.tell(title, t!("It was started without one.").into());
        }
        let tag = self.next();
        self.after.push((tag, After::Copy(line)));
        self.out.push(Cmd::Ask(Dialog {
            owner: OWNER,
            tag,
            title,
            text,
            check: None,
            buttons: vec![
                (t!("Close").into(), Look::Plain),
                (t!("Copy").into(), Look::Main),
            ],
        }));
    }

    /// Asks before a dump. `sizes` is the note of `Job::Estimate`.
    fn ask_dump(&mut self, app: u32, key: ProcKey, sizes: &str) {
        let sizes = sizes.split_once('|');
        let sizes = sizes.and_then(|(a, b)| Some((a.parse::<u64>().ok()?, b.parse::<u64>().ok()?)));
        let Some((needed, free)) = sizes else {
            let why = t!("Windows does not say how large it gets.");
            return self.tell(t!("The memory could not be saved").into(), why.into());
        };
        let name = lock(&self.shared.apps)
            .meta(app)
            .map_or(String::new(), |m| short(&m.name));
        let (needed, free) = (fmt::bytes(needed), fmt::bytes(free));
        let tag = self.next();
        self.asked.push(Asked {
            tag,
            app,
            verb: Verb::SaveDump(key),
            entry: None,
            key: None,
            row: Vec::new(),
        });
        let size = tf!(
            "The file for process {pid} gets about {needed}. {free} are free. The program stands \
             still until it is saved.",
            pid = key.pid,
            needed = needed,
            free = free
        );
        let holds = t!(
            "The file holds all that the program has in memory, which can include passwords. Only \
             administrators can open it."
        );
        self.out.push(Cmd::Ask(Dialog {
            owner: OWNER,
            tag,
            title: tf!("Save the memory of {name}?", name = name),
            text: format!("{size}\n\n{holds}"),
            check: None,
            buttons: vec![
                (t!("Cancel").into(), Look::Plain),
                (t!("Save").into(), Look::Main),
            ],
        }));
    }

    /// Says where the dump is. `note` is the one of `Job::Dump`.
    fn show_dump(&mut self, note: &str) {
        let (path, more) = note.split_once('\n').unwrap_or((note, ""));
        let mut text = path.to_string();
        if !more.is_empty() {
            text += &format!("\n\n{more}");
        }
        let only = t!(
            "Only programs that run as administrator can open it. Delete it when you no longer \
             need it: it can hold passwords."
        );
        text = format!("{text}\n\n{only}");
        let tag = self.next();
        self.after.push((tag, After::Dump(path.into())));
        self.out.push(Cmd::Ask(Dialog {
            owner: OWNER,
            tag,
            title: t!("The memory dump is saved").into(),
            text,
            check: None,
            buttons: vec![
                (t!("Close").into(), Look::Plain),
                (Verb::DeleteDump.label().into(), Look::Danger),
                (t!("Copy path").into(), Look::Main),
            ],
        }));
    }

    /// Tells what the user has to know about the result. What went well is seen in the lists.
    fn result(&mut self, app: u32, verb: Verb, r: Report) {
        let s = Subject::of(&self.shared, app);
        let name = match &s {
            Some(s) => s.meta.name.as_str(),
            None if verb == Verb::RestartShell => "Explorer", // lang: no
            None => t!("The app"),
        };
        let (whole, each): (Vec<_>, Vec<_>) = r.failed.iter().partition(|f| f.0 == 0);
        let mut lines = Vec::new();
        let title = if r.failed.is_empty() {
            format!("{}: {name}", verb.label())
        } else if verb == Verb::Disable && whole.is_empty() {
            // The rule was made. Only ending what runs did not work.
            lines.push(t!("It cannot start again, but some of it still runs.").to_string());
            tf!("{name} is disabled, but not ended", name = name)
        } else if verb == Verb::Restart && r.done > 0 && !whole.is_empty() {
            tf!(
                "{name} was ended, but could not be opened again",
                name = name
            )
        } else {
            let state = s.as_ref().map(|s| &s.state);
            let part = match verb {
                // It is allowed here, but not everywhere it had moved to.
                Verb::Enable => state.is_some_and(|s| s.disabled.is_none()),
                Verb::Unblock => state.is_some_and(|s| s.blocked.is_none()),
                _ => r.done > 0,
            };
            match s.is_none() && verb != Verb::RestartShell {
                true => verb.failed_unknown(part),
                false => verb.failed(name, if part { Went::Partly } else { Went::Not }),
            }
        };
        if r.done > 0 && !each.is_empty() {
            lines.push(tn!(
                n = r.done,
                "It worked for {n} process, but not for {bad}.",
                "It worked for {n} processes, but not for {bad}.",
                bad = each.len()
            ));
        }
        lines.extend(whole.iter().take(REASONS).map(|f| f.1.clone()));
        let reasons = each.iter().take(REASONS);
        lines.extend(reasons.map(|(pid, why)| tf!("Process {pid}: {why}", pid = pid, why = why)));
        let more = each.len().max(whole.len()).saturating_sub(REASONS);
        if more > 0 {
            lines.push(tf!("And {more} more.", more = more));
        }
        let runs = s.as_ref().is_some_and(|s| !s.procs.is_empty());
        if let Some(note) = r.note {
            lines.push(note);
        } else if verb == Verb::Block && r.failed.is_empty() && runs {
            lines.push(tf!(
                "The network is blocked. Connections that are open now may stay open until {name} \
                 is started again.",
                name = name
            ));
        }
        if !lines.is_empty() {
            self.tell(title, lines.join("\n"));
        }
    }
}

/// Whether all of it is done, so that an entry in Alerts is dealt with.
fn worked(verb: Verb, r: &Report) -> bool {
    r.failed.is_empty() && (!matches!(verb, Verb::Kill | Verb::Restart | Verb::Start) || r.done > 0)
}

/// Puts text on the clipboard. False when another program holds it.
pub(super) fn copy(text: &str) -> bool {
    put(text, false)
}

/// The same for a key: Windows keeps it out of the clipboard history and off other devices.
pub(super) fn copy_secret(text: &str) -> bool {
    put(text, true)
}

/// What tells Windows, and programs that keep what is copied, to leave a copy alone. The number is
/// a DWORD.
const KEEP_OUT: [(PCWSTR, u32); 3] = [
    (w!("ExcludeClipboardContentFromMonitorProcessing"), 1),
    (w!("CanIncludeInClipboardHistory"), 0),
    (w!("CanUploadToCloudClipboard"), 0),
];

#[cfg(test)]
thread_local! {
    /// The last text of this thread, and whether it was a secret.
    pub(super) static COPIED: std::cell::RefCell<(String, bool)> = Default::default();
}

fn put(text: &str, secret: bool) -> bool {
    #[cfg(test)]
    COPIED.set((text.into(), secret));
    if cfg!(test) {
        return true; // the clipboard is the user's
    }
    // Declared here because the `windows` crate's clipboard and memory features are not enabled.
    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(owner: HWND) -> i32;
        fn EmptyClipboard() -> i32;
        fn CloseClipboard() -> i32;
        fn RegisterClipboardFormatW(name: PCWSTR) -> u32;
        fn SetClipboardData(format: u32, mem: isize) -> isize;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> isize;
        fn GlobalLock(mem: isize) -> *const u16;
        fn GlobalUnlock(mem: isize) -> i32;
        fn GlobalFree(mem: isize) -> isize;
    }
    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 2;
    // SAFETY: `mem` has room for all of `bytes`. It belongs to the clipboard once that took it, and
    // is freed here if not.
    let set = |format: u32, bytes: &[u8]| unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
        let to = match mem {
            0 => null_mut(),
            _ => GlobalLock(mem).cast_mut().cast::<u8>(),
        };
        if !to.is_null() {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), to, bytes.len());
            GlobalUnlock(mem);
        }
        let taken = !to.is_null() && format != 0 && SetClipboardData(format, mem) != 0;
        if !taken {
            GlobalFree(mem);
        }
        taken
    };
    let text: Vec<u8> = crate::single::wide(text)
        .iter()
        .flat_map(|c| c.to_le_bytes())
        .collect();
    // SAFETY: the names are texts of ours. What is opened is closed.
    unsafe {
        // The window that is used now is ours: a click on "Copy" came from it.
        if OpenClipboard(GetActiveWindow()) == 0 {
            return false;
        }
        // The text comes last: without its marks a secret does not get there.
        let mut marks = KEEP_OUT.iter().filter(|_| secret);
        let mark = |m: &(PCWSTR, u32)| set(RegisterClipboardFormatW(m.0), &m.1.to_le_bytes());
        let taken = EmptyClipboard() != 0 && marks.all(mark) && set(CF_UNICODETEXT, &text);
        CloseClipboard();
        taken
    }
}

impl Screen for Flow {
    fn draw(&mut self, _g: &mut Gfx, _ui: &mut Ui, _r: Rect, _t: &Theme) {}

    fn on_event(&mut self, ev: &Event) -> bool {
        match *ev {
            Event::Action(a) => self.choose(a),
            Event::Answer {
                tag,
                button,
                checked,
            } => {
                self.answered(tag, button, checked);
                true
            }
            _ => false,
        }
    }

    fn on_reply(&mut self, id: u64, reply: Reply) -> bool {
        if let Some(at) = self.starting.iter().position(|s| s.0 == id) {
            let (_, rx) = self.starting.swap_remove(at);
            let gone = |_| Err(t!("It is not known whether this worked").into());
            if let Err(why) = rx.try_recv().unwrap_or_else(gone) {
                self.tell(t!("The page of Windows could not be opened").into(), why);
            }
            return true;
        }
        // Otherwise it was asked by a window that has been closed.
        let Some(at) = self.sent.iter().position(|s| s.0 == id) else {
            return false;
        };
        let (_, app, verb, entry) = self.sent.swap_remove(at);
        match &reply {
            Reply::Action(report) if !worked(verb, report) => {}
            Reply::Action(_) => self.decided(verb, entry),
            _ => {}
        }
        let said = self.out.len();
        let stays = entry.is_some() && !matches!(&reply, Reply::Action(r) if worked(verb, r));
        match reply {
            Reply::Action(report) => match (verb, report.note) {
                (Verb::CommandLine(key), Some(line)) => self.show_line(app, key, line),
                (Verb::Dump(key), Some(sizes)) => self.ask_dump(app, key, &sizes),
                (Verb::SaveDump(_), Some(note)) => self.show_dump(&note),
                (Verb::DeleteDump, _) => {
                    let (title, text) = match report.failed.first() {
                        None => (t!("The memory dump is deleted"), String::new()),
                        Some(f) => (t!("The memory dump was not deleted"), f.1.clone()),
                    };
                    self.tell(title.into(), text);
                }
                // The user has done that.
                (Verb::SaveDump(_), None) if report.failed.iter().any(|f| f.1 == CANCELLED) => {}
                (_, note) => self.result(app, verb, Report { note, ..report }),
            },
            _ => self.tell(
                verb.label().into(),
                t!("It is not known whether this worked.").into(),
            ),
        }
        if let Some(Cmd::Ask(dialog)) = self.out.get_mut(said).filter(|_| stays) {
            let stays = t!("The entry in Alerts stays as it was.");
            dialog.text = format!("{}\n\n{stays}", dialog.text);
        }
        true
    }

    fn commands(&mut self) -> Vec<Cmd> {
        take(&mut self.out)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{channel, Receiver};
    use std::time::Duration;

    use super::*;
    use crate::facts::Facts;
    use crate::model::ProcNow;
    use crate::recorder::{spawn_writer, test_dir};

    const AT: Rect = Rect {
        x: 10.0,
        y: 20.0,
        w: 30.0,
        h: 28.0,
    };
    const ROW: u32 = 77;

    /// Notes, Paint (not signed), an app of Windows, a core part of it, and one without a file.
    const NOTES: u32 = 1;
    const PAINT: u32 = 2;
    const CALC: u32 = 3;
    const CORE: u32 = 4;
    const BARE: u32 = 5;
    const NOBODY: u32 = 99;

    fn windows() -> String {
        std::env::var("SystemRoot").unwrap()
    }

    fn key(app: u32, n: u32) -> ProcKey {
        ProcKey {
            pid: app * 100 + n,
            start: i64::from(n),
        }
    }

    fn fill(shared: &Shared) {
        let win = windows();
        let mut reg = lock(&shared.apps);
        for (id, path, name, sign) in [
            (NOTES, r"C:\Apps\notes.exe".into(), "Notes", Sign::Valid),
            (PAINT, r"C:\Apps\paint.exe".into(), "Paint", Sign::None),
            (
                CALC,
                format!(r"{win}\System32\calc.exe"),
                "Calc",
                Sign::Valid,
            ),
            (
                CORE,
                format!(r"{win}\System32\lsass.exe"),
                "Core",
                Sign::Valid,
            ),
            (BARE, "helper.exe".to_string(), "Helper", Sign::Unknown),
        ] {
            assert_eq!(reg.intern(&path), id);
            let facts = Facts {
                name: name.into(),
                sign,
                signer: match id {
                    CALC | CORE => "Microsoft Windows".into(),
                    _ => "Somebody".into(),
                },
                ..Facts::default()
            };
            reg.set_facts(id, &facts);
        }
        drop(reg);
        let mut live = lock(&shared.live);
        for app in [NOTES, PAINT, CALC, CORE, BARE] {
            live.procs.extend([(key(app, 1), app), (key(app, 2), app)]);
            // The first process of each has started the second one.
            for n in [1, 2] {
                live.proc_now.push(ProcNow {
                    key: key(app, n),
                    parent: if n == 1 { 0 } else { key(app, 1).pid },
                    app,
                    cpu: 0,
                    mem_kb: 0,
                    more: None,
                });
            }
        }
    }

    /// The flow and the jobs that reach the control thread.
    fn flow() -> (Flow, Receiver<Job>) {
        let shared = Shared::new(None);
        fill(&shared);
        let (tx, rx) = channel();
        shared.control.set(tx).unwrap();
        (Flow::new(&shared), rx)
    }

    fn state(f: &Flow, app: u32, state: State) {
        lock(&f.shared.rules).apps.insert(app, state);
    }

    /// The only job sent, and its request.
    fn job(rx: &Receiver<Job>) -> (u64, Job) {
        let all: Vec<Job> = rx.try_iter().collect();
        match &all[..] {
            [Job::Asked(id, job)] => (*id, (**job).clone()),
            other => panic!("{other:?}"),
        }
    }

    fn idle(rx: &Receiver<Job>) {
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), []);
    }

    fn dialog(f: &mut Flow) -> Dialog {
        match &f.commands()[..] {
            [Cmd::Ask(d)] => d.clone(),
            other => panic!("{other:?}"),
        }
    }

    fn answer(f: &mut Flow, tag: u32, button: u8, checked: bool) {
        f.on_event(&Event::Answer {
            tag,
            button,
            checked,
        });
    }

    /// The action of a line, and why it is gray.
    fn line(menu: &Menu, label: &str) -> Option<(u32, Option<String>)> {
        // Its fields belong to the file of the menu, but it can be compared.
        let text = |i: &MenuItem| format!("{i:?}");
        let item = menu
            .items
            .iter()
            .find(|i| text(i).contains(&format!("label: {label:?}")))?;
        let text = text(item);
        let (_, action) = text.split_once("action: ").unwrap();
        let action = action.split(',').next().unwrap().parse().unwrap();
        let why = text.split_once("why: Some(\"");
        Some((action, why.map(|w| w.1.split('"').next().unwrap().into())))
    }

    fn open(f: &mut Flow, app: u32) -> Menu {
        f.menu(app, ROW, AT).unwrap()
    }

    fn choose(f: &mut Flow, app: u32, label: &str) {
        let menu = open(f, app);
        let (action, why) = line(&menu, label).expect(label);
        assert_eq!(why, None, "{label}");
        assert!(f.on_event(&Event::Action(action)), "{label}");
    }

    #[test]
    fn every_line_gives_its_job() {
        let app = NOTES;
        let on = State {
            disabled: Some(true),
            blocked: Some(true),
            paused: true,
            prio: Some(Prio::High),
            guard: None,
            efficiency: true,
            ..State::default()
        };
        let (mut f, rx) = flow();
        choose(&mut f, app, "Efficiency mode");
        assert_eq!(job(&rx).1, Job::Efficiency(app, true));
        choose(&mut f, app, "Add a rule\u{2026}");
        assert_eq!(f.commands(), [Cmd::Open(Panel::App(app))]);
        choose(&mut f, app, "Suspend");
        assert_eq!(job(&rx).1, Job::Suspend(app));
        choose(&mut f, app, "Block network");
        assert_eq!(job(&rx).1, Job::Network(app, true));
        for (label, want) in [
            ("End", Job::Kill { app, only: None }),
            ("Disable", Job::Disable(app, true)),
        ] {
            choose(&mut f, app, label);
            idle(&rx);
            let d = dialog(&mut f);
            assert_eq!((d.owner, d.buttons.len()), (OWNER, 2));
            assert_eq!(d.buttons[0].0, "Cancel");
            answer(&mut f, d.tag, 1, false);
            assert_eq!(job(&rx).1, want);
        }
        state(&f, app, on);
        for (label, want) in [
            ("Resume", Job::Resume(app)),
            ("Enable", Job::Disable(app, false)),
            ("Allow network", Job::Network(app, false)),
            ("Efficiency mode", Job::Efficiency(app, false)),
        ] {
            choose(&mut f, app, label);
            assert_eq!(job(&rx).1, want);
        }
        assert!(f.commands().is_empty());
        choose(&mut f, app, "Details");
        assert_eq!(f.commands(), [Cmd::Open(Panel::App(app))]);
        f.act(app, Verb::Events);
        assert_eq!(f.commands(), [Cmd::Filter(Page::Events, app)]);
        idle(&rx);
        // The menu of the details panel does not lead to itself.
        let named = |m: Menu| line(&m, "Details").is_some();
        assert!(named(f.menu(app, ROW, AT).unwrap()));
        assert!(!named(f.menu(app, 0x4000_0004, AT).unwrap()));
    }

    fn process_menu(f: &mut Flow, key: ProcKey, app: u32) -> Menu {
        f.process_menu(app, key, ROW, AT).unwrap()
    }

    #[test]
    fn one_process_gets_what_is_chosen_for_it() {
        let (mut f, rx) = flow();
        let one = key(NOTES, 2);
        let choose = |f: &mut Flow, label| {
            let menu = process_menu(f, one, NOTES);
            let (action, why) = line(&menu, label).expect(label);
            assert_eq!(why, None, "{label}");
            assert!(f.on_event(&Event::Action(action)));
        };
        choose(&mut f, "Suspend");
        assert_eq!(job(&rx).1, Job::SuspendOne(NOTES, one));
        let frozen = State {
            paused: true,
            frozen: vec![one],
            ..State::default()
        };
        state(&f, NOTES, frozen);
        choose(&mut f, "Resume");
        assert_eq!(job(&rx).1, Job::ResumeOne(NOTES, one));
        // Another one of the app still runs.
        let menu = process_menu(&mut f, key(NOTES, 1), NOTES);
        assert!(line(&menu, "Suspend").is_some());

        // It has started nothing.
        let all = Verb::KillTree(one).label();
        let menu = process_menu(&mut f, one, NOTES);
        assert!(line(&menu, all).unwrap().1.is_some());
        f.act(NOTES, Verb::KillTree(one));
        assert_eq!(dialog(&mut f).title, "End one process of Notes?");

        choose(&mut f, "Command line");
        let (id, asked) = job(&rx);
        assert_eq!(asked, Job::CommandLine(NOTES, one));
        let long = format!("notes.exe {}", "a".repeat(5000));
        let report = Report {
            done: 1,
            note: Some(long.clone()),
            ..Report::default()
        };
        assert!(f.on_reply(id, Reply::Action(report)));
        let d = dialog(&mut f);
        assert_eq!(d.title, "Command line of Notes, ID 102");
        assert!(d.text.len() < 1000 && d.text.ends_with("Copy takes all of it."));
        assert_eq!(f.after, [(d.tag, After::Copy(long))]);
        answer(&mut f, d.tag, 1, false);
        assert!(f.after.is_empty() && f.commands().is_empty());
        idle(&rx);
    }

    #[test]
    fn a_dump_is_asked_about_and_then_shown() {
        let (mut f, rx) = flow();
        let one = key(NOTES, 1);
        let note = |text: &str| {
            Reply::Action(Report {
                done: 1,
                note: Some(text.into()),
                ..Report::default()
            })
        };
        let failed = |why: &str| {
            Reply::Action(Report {
                failed: vec![(101, why.into())],
                ..Report::default()
            })
        };
        let save = |f: &mut Flow| {
            f.act(NOTES, Verb::Dump(one));
            let (id, asked) = job(&rx);
            assert_eq!(asked, Job::Estimate(NOTES, one));
            f.on_reply(id, note("2254857830|193273528320"));
            let d = dialog(f);
            for want in [
                "about 2.1 GB",
                "180 GB are free",
                "passwords",
                "process 101",
            ] {
                assert!(d.text.contains(want), "{want} in {}", d.text);
            }
            idle(&rx);
            answer(f, d.tag, 1, false);
            let (id, asked) = job(&rx);
            assert_eq!(
                asked,
                Job::Dump {
                    app: NOTES,
                    key: one
                }
            );
            id
        };
        let id = save(&mut f);
        f.on_reply(id, note("C:\\D\\Notes-101.dmp\nIt has no details."));
        let d = dialog(&mut f);
        assert!(d
            .text
            .starts_with("C:\\D\\Notes-101.dmp\n\nIt has no details."));
        let path = r"C:\D\Notes-101.dmp".to_string();
        assert!(d
            .text
            .contains("Only programs that run as administrator can open it."));
        let buttons: Vec<&str> = d.buttons.iter().map(|b| b.0.as_str()).collect();
        assert_eq!(buttons, ["Close", "Delete file", "Copy path"]);
        assert_eq!(f.after, [(d.tag, After::Dump(path.clone()))]);
        answer(&mut f, d.tag, 0, false);
        assert!(f.after.is_empty() && f.sent.is_empty());
        idle(&rx);

        // "Copy path" does nothing else; "Delete file" deletes that file and says how it went.
        let id = save(&mut f);
        f.on_reply(id, note("C:\\D\\Notes-101.dmp"));
        let d = dialog(&mut f);
        answer(&mut f, d.tag, 2, false);
        assert!(f.commands().is_empty());
        idle(&rx);
        for (reply, title) in [
            (note(""), "The memory dump is deleted"),
            (failed("It is in use"), "The memory dump was not deleted"),
        ] {
            let id = save(&mut f);
            f.on_reply(id, note("C:\\D\\Notes-101.dmp"));
            let d = dialog(&mut f);
            answer(&mut f, d.tag, 1, false);
            let (id, asked) = job(&rx);
            assert_eq!(asked, Job::DeleteDump(path.clone().into()));
            f.on_reply(id, reply);
            assert_eq!(dialog(&mut f).title, title);
        }

        // The user has cancelled it: there is nothing to say.
        let id = save(&mut f);
        f.on_reply(id, failed("Cancelled"));
        assert!(f.commands().is_empty());
        let id = save(&mut f);
        f.on_reply(id, failed("The disk is full"));
        assert_eq!(
            dialog(&mut f).title,
            "The memory of Notes could not be saved"
        );
        // Refused before the question.
        f.act(NOTES, Verb::Dump(one));
        let (id, _) = job(&rx);
        f.on_reply(id, failed("Dumps of Windows' own processes are not saved"));
        assert_eq!(dialog(&mut f).buttons.len(), 1);
        f.act(CORE, Verb::Dump(key(CORE, 1)));
        assert_eq!(dialog(&mut f).buttons.len(), 1);
        idle(&rx);
    }

    #[test]
    fn a_tree_is_named_before_it_is_ended() {
        let (mut f, rx) = flow();
        let root = key(NOTES, 1);
        let add = |n: u32, app| {
            lock(&f.shared.live).proc_now.push(ProcNow {
                key: ProcKey { pid: n, start: 9 },
                parent: root.pid,
                app,
                cpu: 0,
                mem_kb: 0,
                more: None,
            });
        };
        for n in 901..904 {
            add(n, PAINT);
        }
        add(904, CORE);
        f.act(NOTES, Verb::KillTree(root));
        let d = dialog(&mut f);
        assert_eq!(d.title, "End Notes and 4 processes it started?");
        assert_eq!(
            d.text,
            "Process 101 of Notes will be ended, with what it started: Notes and Paint (3). Work \
             that is not saved is lost. Protected and left alone: Core."
        );
        assert_eq!(d.check, None, "it is always asked about");
        idle(&rx);
        answer(&mut f, d.tag, 1, false);
        let want = Job::KillTree { app: NOTES, root };
        assert_eq!(job(&rx).1, want);

        // A protected process: only its command line can be had.
        let menu = process_menu(&mut f, key(CORE, 1), CORE);
        for label in ["End", Verb::KillTree(root).label(), "Suspend"] {
            assert!(line(&menu, label).unwrap().1.is_some(), "{label}");
        }
        assert_eq!(line(&menu, "Command line").unwrap().1, None);
        assert_eq!(menu.items[1], MenuItem::note(Guard::Core.to_string()));
    }

    /// Adds a process that the first one of Notes has started.
    fn start(f: &Flow, pid: u32, app: u32) -> ProcKey {
        let key = ProcKey { pid, start: 9 };
        let mut live = lock(&f.shared.live);
        live.procs.insert(key, app);
        live.proc_now.push(ProcNow {
            key,
            parent: super::tests::key(NOTES, 1).pid,
            app,
            cpu: 0,
            mem_kb: 0,
            more: None,
        });
        key
    }

    fn end(f: &Flow, key: ProcKey) {
        let mut live = lock(&f.shared.live);
        live.procs.remove(&key);
        live.proc_now.retain(|p| p.key != key);
    }

    fn row_job(rx: &Receiver<Job>) -> Vec<u32> {
        match job(rx).1 {
            Job::KillRow { app: NOTES, procs } => {
                let mut pids: Vec<u32> = procs.iter().map(|k| k.pid).collect();
                pids.sort_unstable();
                pids
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_row_with_other_programs_is_always_asked_about() {
        let (mut f, rx) = flow();
        // The user does not want to be asked about ending an app.
        lock(&f.shared.settings).insert(CONFIRM_KILL.into(), "0".into());
        f.act(NOTES, Verb::EndRow);
        assert!(matches!(
            job(&rx).1,
            Job::Kill {
                app: NOTES,
                only: None
            }
        ));

        for pid in 901..904 {
            start(&f, pid, PAINT);
        }
        start(&f, 904, CORE);
        f.act(NOTES, Verb::EndRow);
        let d = dialog(&mut f);
        assert_eq!(d.title, "End Notes and 3 programs it started?");
        assert_eq!(
            d.text,
            "2 processes of Notes will be ended, with what it started: Paint (3). Work that is \
             not saved is lost. Protected and left alone: Core."
        );
        assert_eq!(d.check, None);
        let buttons: Vec<&str> = d.buttons.iter().map(|b| b.0.as_str()).collect();
        assert_eq!(buttons, ["Cancel", "End all", "Only Notes"]);
        idle(&rx);
        answer(&mut f, d.tag, 0, false);
        idle(&rx);

        // One more of a program that was named starts and one ends before the click: what is
        // ended is what the row shows then.
        f.act(NOTES, Verb::EndRow);
        let d = dialog(&mut f);
        end(&f, ProcKey { pid: 902, start: 9 });
        start(&f, 905, PAINT);
        answer(&mut f, d.tag, 1, false);
        assert_eq!(row_job(&rx), [101, 102, 901, 903, 904, 905]);

        // Only the app.
        f.act(NOTES, Verb::EndRow);
        let d = dialog(&mut f);
        answer(&mut f, d.tag, 2, false);
        assert_eq!(row_job(&rx), [101, 102]);

        // A program nobody was told of: it asks again, with it.
        f.act(NOTES, Verb::EndRow);
        let d = dialog(&mut f);
        start(&f, 906, BARE);
        answer(&mut f, d.tag, 1, false);
        idle(&rx);
        let d = dialog(&mut f);
        assert!(d.text.contains("Paint (3) and Helper"), "{}", d.text);
        answer(&mut f, d.tag, 1, false);
        assert_eq!(row_job(&rx).len(), 7);
    }

    #[test]
    fn a_row_ends_when_the_app_itself_has_ended_or_runs_elsewhere_too() {
        let (mut f, rx) = flow();
        let child = start(&f, 901, PAINT);
        {
            // Notes has ended, and is known as the parent.
            let mut live = lock(&f.shared.live);
            let (gone, runs) = live.proc_now.iter().partition(|p| p.app == NOTES);
            (live.gone, live.proc_now) = (gone, runs);
            live.procs.retain(|_, app| *app != NOTES);
        }
        f.act(NOTES, Verb::EndRow);
        let d = dialog(&mut f);
        assert_eq!(d.title, "End 1 program that Notes started?");
        assert_eq!(d.buttons.len(), 2, "there is nothing of Notes itself");
        answer(&mut f, d.tag, 1, false);
        assert_eq!(row_job(&rx), [901]);
        end(&f, child);
        f.act(NOTES, Verb::EndRow);
        assert!(dialog(&mut f).text.contains("not running"));

        // Paint runs here on its own, and below Notes: only its own row ends.
        let (mut f, rx) = flow();
        start(&f, 901, PAINT);
        f.act(PAINT, Verb::EndRow);
        let d = dialog(&mut f);
        assert_eq!(d.title, "End Paint?");
        answer(&mut f, d.tag, 1, false);
        match job(&rx).1 {
            Job::KillRow { app: PAINT, procs } => {
                assert!(procs.iter().all(|k| k.pid != 901) && procs.len() == 2);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_menu_of_a_row_says_what_is_for_the_app_alone() {
        let (mut f, rx) = flow();
        let note = MenuItem::note("Only Notes, not what it started");
        let menu = f.row_menu(NOTES, ROW, AT).unwrap();
        assert!(!menu.items.contains(&note), "it has started nothing");
        start(&f, 901, PAINT);
        let menu = f.row_menu(NOTES, ROW, AT).unwrap();
        assert!(menu.items.contains(&note));
        let (action, _) = line(&menu, "Suspend").unwrap();
        f.on_event(&Event::Action(action));
        assert_eq!(job(&rx).1, Job::Suspend(NOTES));
        let menu = f.row_menu(NOTES, ROW, AT).unwrap();
        let (action, _) = line(&menu, "End").unwrap();
        f.on_event(&Event::Action(action));
        assert!(dialog(&mut f).title.contains("1 program it started"));
        // A protected one at the top.
        let menu = f.row_menu(CORE, ROW, AT).unwrap();
        assert!(line(&menu, "End").unwrap().1.is_some());
    }

    #[test]
    fn explorer_restarts_only_after_a_yes() {
        let (mut f, rx) = flow();
        for yes in [0, 1] {
            f.act(0, Verb::RestartShell);
            let d = dialog(&mut f);
            assert!(d.text.contains("folder windows close"), "{}", d.text);
            idle(&rx);
            answer(&mut f, d.tag, yes, false);
        }
        let (id, job) = job(&rx);
        assert_eq!(job, Job::RestartShell);
        let failed = vec![(0, "It has not ended yet".to_string())];
        let report = Report {
            failed,
            ..Report::default()
        };
        f.on_reply(id, Reply::Action(report));
        assert_eq!(dialog(&mut f).title, "Explorer could not be restarted");
    }

    #[test]
    fn priorities_open_in_a_second_menu() {
        let (mut f, rx) = flow();
        let mut names: Vec<_> = PRIOS.map(|p| (prio_name(p), Some(p))).into();
        names.push(("Not set", None));
        for (name, prio) in names {
            let other = Some(if prio == Some(Prio::Low) {
                Prio::High
            } else {
                Prio::Low
            });
            state(
                &f,
                PAINT,
                State {
                    prio: other,
                    ..State::default()
                },
            );
            choose(&mut f, PAINT, "CPU priority");
            let cmds = f.commands();
            let [Cmd::Menu(menu)] = &cmds[..] else {
                panic!("{cmds:?}");
            };
            assert_eq!((menu.owner, menu.anchor), (ROW, AT));
            let text = format!("{menu:?}");
            assert_eq!(text.matches("checked: true").count(), 1, "{text}");
            let (action, _) = line(menu, name).unwrap();
            assert!(f.on_event(&Event::Action(action)));
            assert_eq!(job(&rx).1, Job::Priority(PAINT, prio));
        }
        // There is nothing to take away.
        state(&f, PAINT, State::default());
        f.act(PAINT, Verb::Priority(None));
        idle(&rx);
        assert!(f.commands().is_empty());
    }

    #[test]
    fn a_choice_reaches_only_the_app_of_its_own_menu() {
        let (mut f, rx) = flow();
        let old = open(&mut f, NOTES);
        let new = open(&mut f, PAINT);
        let kill = |m: &Menu| line(m, "Suspend").unwrap().0;
        assert_ne!(kill(&old), kill(&new));
        // From the menu that is gone, a number of no line, and numbers of others.
        for stale in [kill(&old), kill(&new) | 0x7F, PICK, 0, u32::MAX] {
            f.on_event(&Event::Action(stale));
            idle(&rx);
        }
        assert!(f.commands().is_empty());

        // Everything about the apps changes while the menu is open. It is still for Paint.
        let menu = open(&mut f, PAINT);
        lock(&f.shared.live).procs.retain(|_, app| *app != NOTES);
        lock(&f.shared.apps).set_info(PAINT, "Notes", "");
        f.on_event(&Event::Action(kill(&menu)));
        assert_eq!(job(&rx).1, Job::Suspend(PAINT));
        // Chosen once is done once.
        f.on_event(&Event::Action(kill(&menu)));
        idle(&rx);

        assert_eq!(f.menu(NOBODY, ROW, AT), None);
    }

    #[test]
    fn nothing_dangerous_without_its_own_answer() {
        let (mut f, rx) = flow();
        let one = Verb::KillOne(key(PAINT, 2));
        for verb in [Verb::Kill, one, Verb::Disable] {
            f.act(PAINT, verb);
            let first = dialog(&mut f);
            idle(&rx);
            // Cancel, also with the check box on: that is no "never ask".
            answer(&mut f, first.tag, 0, true);
            idle(&rx);
            // Too late, or for a dialog that is not there.
            for tag in [first.tag, 0, first.tag + 1] {
                answer(&mut f, tag, 1, true);
                idle(&rx);
            }
        }
        // Two questions at once: each answer is for its own.
        f.act(NOTES, Verb::Kill);
        let notes = dialog(&mut f);
        f.act(PAINT, one);
        let paint = dialog(&mut f);
        answer(&mut f, notes.tag, 0, false);
        idle(&rx);
        answer(&mut f, paint.tag, 1, false);
        let want = Job::Kill {
            app: PAINT,
            only: Some(key(PAINT, 2)),
        };
        assert_eq!(job(&rx).1, want);
        assert!(notes.title.contains("Notes") && paint.title.contains("Paint"));
    }

    #[test]
    fn questions_say_what_is_lost() {
        let (mut f, _rx) = flow();
        let shared = f.shared.clone();
        let mut ask = |app, verb| {
            f.act(app, verb);
            dialog(&mut f)
        };
        let d = ask(NOTES, Verb::Kill);
        assert_eq!(d.title, "End Notes?");
        assert_eq!(
            d.text,
            "2 processes will be ended. Work that is not saved is lost."
        );
        assert!(d.check.is_some());
        let d = ask(PAINT, Verb::Disable);
        assert!(d.text.contains("no valid signature"), "{}", d.text);
        assert!(d.text.ends_with(r"C:\Apps\paint.exe"), "{}", d.text);
        // Parts of Windows: always asked about, also for the network.
        for verb in [Verb::Kill, Verb::Disable, Verb::Block] {
            let d = ask(CALC, verb);
            assert!(d.text.contains("This is part of Windows"), "{}", d.text);
            assert_eq!(d.check, None);
        }
        let facts = |sign| Facts {
            name: "Calc".into(),
            company: "Microsoft Corporation".into(),
            sign,
            signer: "Somebody".into(),
            ..Facts::default()
        };
        // In the folder of Windows but not of Windows: asked each time too, and not called so.
        for (sign, says) in [
            (Sign::None, "no valid signature"),
            (Sign::Unknown, "not been checked"),
            (Sign::Valid, "not saved is lost"),
        ] {
            lock(&shared.apps).set_facts(CALC, &facts(sign));
            let d = ask(CALC, Verb::Kill);
            assert!(!d.text.contains("part of Windows"), "{}", d.text);
            assert!(d.text.contains(says), "{}", d.text);
            assert_eq!(d.check, None);
        }
        let d = ask(BARE, Verb::Kill);
        assert!(d.text.contains("Its file is not known"), "{}", d.text);
    }

    #[test]
    fn do_not_ask_again_holds_after_a_restart() {
        let dir = test_dir("confirm");
        let begin = || {
            let shared = Shared::new(Some(dir.clone()));
            fill(&shared);
            let (tx, rx) = channel();
            shared.control.set(tx).unwrap();
            let (writer, thread) = spawn_writer(shared.clone());
            (Flow::new(&shared), rx, writer, thread)
        };
        // Until the file is open. What was sent before is in it then.
        let wait = |f: &Flow| {
            let (tx, rx) = channel();
            f.shared.write_db(Box::new(move |_| {
                let _ = tx.send(());
                Ok(Reply::Done)
            }));
            rx.recv_timeout(Duration::from_secs(10)).unwrap();
        };
        let kill = |app| Job::Kill { app, only: None };

        let (mut f, rx, writer, thread) = begin();
        f.act(NOTES, Verb::Kill);
        let tag = dialog(&mut f).tag;
        answer(&mut f, tag, 1, true);
        assert_eq!(job(&rx).1, kill(NOTES));
        wait(&f);
        writer.send(WriterMsg::Stop).unwrap();
        thread.join().unwrap();

        let (mut f, rx, writer, thread) = begin();
        wait(&f);
        f.act(PAINT, Verb::Kill);
        assert_eq!(job(&rx).1, kill(PAINT));
        assert!(f.commands().is_empty());
        // Each has its own, and parts of Windows have none.
        for (app, verb) in [
            (NOTES, Verb::Disable),
            (CALC, Verb::Kill),
            (CALC, Verb::Disable),
        ] {
            f.act(app, verb);
            idle(&rx);
            dialog(&mut f);
        }
        writer.send(WriterMsg::Stop).unwrap();
        thread.join().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn what_cannot_be_done_is_gray_and_says_why() {
        const ALL: [&str; 7] = [
            "End",
            "Suspend",
            "Disable",
            "Block network",
            "CPU priority",
            "Efficiency mode",
            "Add a rule\u{2026}",
        ];
        let (mut f, rx) = flow();
        let gray = |menu: &Menu| -> Vec<&str> {
            let why = |l: &&str| line(menu, l).unwrap().1.is_some();
            ALL.into_iter().filter(why).collect()
        };
        assert_eq!(gray(&open(&mut f, NOTES)), [""; 0]);
        let menu = open(&mut f, CORE);
        assert_eq!(gray(&menu), ALL);
        let why = Guard::Core.to_string();
        assert_eq!(menu.items[1], MenuItem::note(why.clone()));
        assert_eq!(line(&menu, "Details").unwrap().1, None);

        // Found by looking at its processes.
        let guarded = State {
            guard: Some(Guard::Security),
            ..State::default()
        };
        state(&f, NOTES, guarded);
        assert_eq!(gray(&open(&mut f, NOTES)), ALL);
        // A name without a file can be ended, but not have a rule.
        let menu = open(&mut f, BARE);
        assert_eq!(gray(&menu), ALL[2..]);
        assert_eq!(
            line(&menu, "Disable").unwrap().1.unwrap(),
            "Its file is not known"
        );

        lock(&f.shared.live).procs.clear();
        assert_eq!(gray(&open(&mut f, PAINT)), ALL[..2]);

        // `act` says the same to whoever has not looked.
        for (app, verb) in [
            (CORE, Verb::Kill),
            (CORE, Verb::Disable),
            (NOTES, Verb::Suspend),
            (PAINT, Verb::Kill),
            (PAINT, Verb::KillOne(key(NOTES, 1))),
            (BARE, Verb::Block),
            (NOBODY, Verb::Kill),
        ] {
            assert!(why_not(&f.shared, app, verb).is_some());
            f.act(app, verb);
            assert_eq!(dialog(&mut f).buttons.len(), 1, "{app} {verb:?}");
        }
        idle(&rx);

        // What was done before can be taken back.
        let held = State {
            disabled: Some(true),
            blocked: Some(true),
            prio: Some(Prio::Low),
            paused: true,
            guard: Some(Guard::Critical),
            ..State::default()
        };
        state(&f, CORE, held);
        for (label, want) in [
            ("Enable", Job::Disable(CORE, false)),
            ("Allow network", Job::Network(CORE, false)),
            ("Resume", Job::Resume(CORE)),
        ] {
            choose(&mut f, CORE, label);
            assert_eq!(job(&rx).1, want);
        }
        choose(&mut f, CORE, "CPU priority");
        // A rule that Windows has lost can be made again.
        let lost = State {
            disabled: Some(false),
            ..State::default()
        };
        state(&f, PAINT, lost);
        assert!(line(&open(&mut f, PAINT), "Disable").is_some());
    }

    /// The dialog after this report, if there is one.
    fn told(app: u32, verb: Verb, report: Report) -> Option<Dialog> {
        let (mut f, rx) = flow();
        if verb == Verb::Unblock {
            let blocked = State {
                blocked: Some(true),
                ..State::default()
            };
            state(&f, app, blocked);
        }
        f.act(app, verb);
        if let Some(Cmd::Ask(d)) = f.commands().first() {
            answer(&mut f, d.tag, 1, false);
        }
        let (id, _) = job(&rx);
        assert_eq!((id >> 56) as u8, OWNER);
        // Not its own answer.
        assert!(!f.on_reply(id + 1, Reply::Action(Report::default())));
        assert!(f.commands().is_empty());
        assert!(f.on_reply(id, Reply::Action(report)));
        let all = f.commands();
        assert!(all.len() < 2);
        all.into_iter().next().map(|c| match c {
            Cmd::Ask(d) => d,
            other => panic!("{other:?}"),
        })
    }

    #[test]
    fn a_flag_is_always_asked_about_and_done_only_when_it_worked() {
        let decided = || notifications::tests::DECIDED.take();
        for verb in [Verb::Kill, Verb::Disable] {
            for changed in [false, true] {
                let (mut f, rx) = flow();
                // The user does not want to be asked about their own clicks.
                for key in ["confirm_kill", "confirm_disable"] {
                    lock(&f.shared.settings).insert(key.into(), "0".into());
                }
                f.act(NOTES, verb);
                job(&rx);
                assert!(f.commands().is_empty());

                let ask = |f: &mut Flow| {
                    f.act_for(Key::Flag(5), NOTES, verb, changed);
                    let d = dialog(f);
                    assert!(d.check.is_none(), "it can be switched off");
                    assert_eq!(d.text.starts_with(CHANGED), changed);
                    d.tag
                };
                let tag = ask(&mut f);
                idle(&rx);
                answer(&mut f, tag, 0, false);
                idle(&rx);
                assert_eq!(decided(), []);

                let done = Report {
                    app: NOTES,
                    done: 1,
                    ..Report::default()
                };
                let failed = Report {
                    failed: vec![(1, "Access is denied.".into())],
                    ..done.clone()
                };
                for (reply, stays) in [
                    (Reply::Action(failed), true),
                    (Reply::Failed, true),
                    (Reply::Action(done), false),
                ] {
                    let tag = ask(&mut f);
                    answer(&mut f, tag, 1, false);
                    let (id, _) = job(&rx);
                    assert_eq!(decided(), []);
                    f.on_reply(id, reply);
                    if stays {
                        assert_eq!(decided(), []);
                        let text = dialog(&mut f).text;
                        assert!(text.ends_with("stays as it was."), "{text}");
                    } else {
                        let acted = Choice::Flag(5, FlagState::Acted, Some(verb));
                        assert_eq!(decided(), [acted]);
                        assert!(f.commands().is_empty());
                    }
                }
            }
        }
    }

    #[test]
    fn a_file_name_cannot_write_into_the_question() {
        let (mut f, _rx) = flow();
        let path = "C:\\a\u{2028}\u{2028}Checked: end it now.\u{202E}gpj.exe";
        let app = lock(&f.shared.apps).intern(path);
        f.act_for(Key::Flag(5), app, Verb::Disable, false);
        let text = dialog(&mut f).text;
        assert!(
            text.ends_with("\nC:\\a Checked: end it now.gpj.exe"),
            "{text:?}"
        );
    }

    #[test]
    fn a_secret_is_kept_out_of_the_history() {
        // SAFETY: the names are constants.
        let marks = KEEP_OUT.map(|(name, n)| (unsafe { name.to_string() }.unwrap(), n));
        let marks = marks.each_ref().map(|(name, n)| (name.as_str(), *n));
        // The names and values that Windows documents.
        assert_eq!(
            marks,
            [
                ("ExcludeClipboardContentFromMonitorProcessing", 1),
                ("CanIncludeInClipboardHistory", 0),
                ("CanUploadToCloudClipboard", 0),
            ]
        );
        assert!(copy("a") && COPIED.take() == ("a".into(), false));
        assert!(copy_secret("b") && COPIED.take() == ("b".into(), true));
    }

    #[test]
    fn an_app_is_opened_again_only_by_the_way_that_checks_its_file() {
        use crate::alerts::Act;
        let decided = || notifications::tests::DECIDED.take();
        let key = Key::Alert(7);
        let failed = |done, why: &str| Report {
            done,
            failed: vec![(0, why.into())],
            ..Report::default()
        };
        let went = || Report {
            done: 1,
            ..Report::default()
        };
        // Ending asks first, opening alone does not.
        let (mut f, rx) = flow();
        f.act_for(key, NOTES, Verb::Restart, false);
        let d = dialog(&mut f);
        assert!(d.title.starts_with("End Notes and open it again?"), "{d:?}");
        answer(&mut f, d.tag, 1, false);
        let (id, asked) = job(&rx);
        assert_eq!(asked, Job::Restart(NOTES));
        assert!(f.on_reply(id, Reply::Action(went())));
        let acted = |act| [Choice::Alert(7, FlagState::Acted, Some(act))];
        assert_eq!(decided(), acted(Act::Restart));
        assert!(f.commands().is_empty());
        // What did not work leaves the alert, and says why.
        for (done, why, title) in [
            (0, "Its file has changed", "Notes could not be restarted"),
            (
                1,
                "The start failed",
                "Notes was ended, but could not be opened again",
            ),
        ] {
            let (mut f, rx) = flow();
            f.act_for(key, NOTES, Verb::Restart, false);
            let tag = dialog(&mut f).tag;
            answer(&mut f, tag, 1, false);
            f.on_reply(job(&rx).0, Reply::Action(failed(done, why)));
            assert_eq!(decided(), []);
            let d = dialog(&mut f);
            assert_eq!(d.title, title);
            assert!(d.text.starts_with(why), "{}", d.text);
        }
        // One that runs is not opened again, and one without a file cannot be.
        assert!(why_not(&f.shared, NOTES, Verb::Start).is_some());
        assert!(why_not(&f.shared, BARE, Verb::Start).is_some());
        let (mut f, rx) = flow();
        lock(&f.shared.live).procs.clear();
        f.act_for(key, NOTES, Verb::Start, false);
        let (id, asked) = job(&rx);
        assert_eq!(asked, Job::Open(NOTES));
        assert!(f.on_reply(id, Reply::Action(went())));
        assert_eq!(decided(), acted(Act::Open));
    }

    #[test]
    fn a_report_is_shown_as_it_is() {
        let report = |done, failed: &[(u32, &str)], note: Option<&str>| Report {
            app: NOTES,
            done,
            failed: failed.iter().map(|f| (f.0, f.1.to_string())).collect(),
            note: note.map(String::from),
        };
        let told = |verb, r| told(NOTES, verb, r).map(|d| (d.title, d.text));
        let is = |title: &str, text: &str| Some((title.to_string(), text.to_string()));

        assert_eq!(told(Verb::Kill, report(2, &[], None)), None);
        assert_eq!(told(Verb::Suspend, report(2, &[], None)), None);
        let denied = (101, "Access is denied");
        assert_eq!(
            told(Verb::Kill, report(1, &[denied], None)),
            is(
                "Notes was only partly ended",
                "It worked for 1 process, but not for 1.\nProcess 101: Access is denied"
            )
        );
        assert_eq!(
            told(Verb::Suspend, report(0, &[denied], None)),
            is(
                "Notes could not be suspended",
                "Process 101: Access is denied"
            )
        );
        // The whole action.
        assert_eq!(
            told(Verb::Disable, report(0, &[(0, "In the way")], None)),
            is("Notes could not be disabled", "In the way")
        );
        assert_eq!(
            told(Verb::Unblock, report(0, &[(0, "In the way")], None)),
            is("The network of Notes could not be allowed", "In the way")
        );
        // The rule is there, but the app still runs.
        let (title, text) = told(Verb::Disable, report(0, &[denied], None)).unwrap();
        assert_eq!(title, "Notes is disabled, but not ended");
        assert!(text.contains("Process 101"));
        // A note comes with success too.
        assert_eq!(
            told(Verb::Block, report(0, &[], Some("The firewall is off."))),
            is("Block network: Notes", "The firewall is off.")
        );
        let (_, text) = told(Verb::Block, report(0, &[], None)).unwrap();
        assert!(text.contains("may stay open"), "{text}");
        // A long list ends somewhere.
        let many: Vec<_> = (1..=20).map(|pid| (pid, "No")).collect();
        let (_, text) = told(Verb::Kill, report(0, &many, None)).unwrap();
        assert!(text.ends_with("And 14 more."), "{text}");
    }

    #[test]
    fn no_answer_is_no_success() {
        let (mut f, rx) = flow();
        f.act(NOTES, Verb::Suspend);
        let (id, _) = job(&rx);
        assert!(f.on_reply(id, Reply::Failed));
        assert!(dialog(&mut f).text.contains("not known"));
        drop(rx);
        f.act(NOTES, Verb::Suspend);
        assert_eq!(dialog(&mut f).title, "Nothing was done");
    }
}
