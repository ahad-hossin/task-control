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
use std::sync::Arc;

use crate::apps::{self, AppKind, AppMeta};
use crate::control::{self, guard_of, Guard, Job, Prio, Report, State};
use crate::facts::Sign;
use crate::model::ProcKey;
use crate::recorder::{lock, Reply, Shared, WriterMsg};
use crate::ui::dialog::{Dialog, Look};
use crate::ui::gfx::{Gfx, Rect};
use crate::ui::list;
use crate::ui::screens::{self, ready, Cmd, Page, Panel, Screen};
use crate::ui::theme::Theme;
use crate::ui::widgets::{Event, Menu, MenuItem, Ui};

pub const OWNER: u8 = 8;

/// Actions of the menu: this, the number of the menu from bit 8 on, and the line.
const PICK: u32 = (OWNER as u32) << 28;
/// Most reasons a dialog lists.
const REASONS: usize = 6;
/// Settings that are "0" once the user does not want to be asked again.
const CONFIRM_KILL: &str = "confirm_kill";
const CONFIRM_DISABLE: &str = "confirm_disable";

const PRIOS: [Prio; 5] = [
    Prio::Low,
    Prio::BelowNormal,
    Prio::Normal,
    Prio::AboveNormal,
    Prio::High,
];

pub fn prio_name(p: Prio) -> &'static str {
    match p {
        Prio::Low => "Low",
        Prio::BelowNormal => "Below normal",
        Prio::Normal => "Normal",
        Prio::AboveNormal => "Above normal",
        Prio::High => "High",
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Verb {
    /// All processes of the app.
    Kill,
    KillOne(ProcKey),
    Suspend,
    Resume,
    Disable,
    Enable,
    /// Its network.
    Block,
    Unblock,
    /// `None` lets go of the priority that was set.
    Priority(Option<Prio>),
    Details,
    Events,
    /// Of no app: ends the taskbar and desktop, and starts them again.
    RestartShell,
}

impl Verb {
    /// As in the menu.
    fn label(self) -> &'static str {
        match self {
            Verb::Kill | Verb::KillOne(_) => "End",
            Verb::Suspend => "Suspend",
            Verb::Resume => "Resume",
            Verb::Disable => "Disable",
            Verb::Enable => "Enable",
            Verb::Block => "Block network",
            Verb::Unblock => "Allow network",
            Verb::Priority(_) => "CPU priority",
            Verb::Details => "Details",
            Verb::Events => "Events",
            Verb::RestartShell => "Restart",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Verb::Kill | Verb::KillOne(_) => "close_square",
            Verb::Suspend => "pause",
            Verb::Resume | Verb::Enable => "play",
            Verb::Disable => "forbidden_circle",
            Verb::Block => "wi_fi_off",
            Verb::Unblock => "global",
            Verb::Priority(_) => "speedometer_middle",
            Verb::Details => "info_circle",
            Verb::Events => "bell",
            Verb::RestartShell => "restart",
        }
    }

    /// What it is done to, and what that then is: "Notes", "ended".
    fn outcome(self, name: &str) -> (String, &'static str) {
        let what = match self {
            Verb::KillOne(_) => format!("A process of {name}"),
            Verb::Block | Verb::Unblock => format!("The network of {name}"),
            Verb::Priority(_) => format!("The priority of {name}"),
            Verb::RestartShell => "Explorer".into(),
            _ => name.to_string(),
        };
        let done = match self {
            Verb::Kill | Verb::KillOne(_) => "ended",
            Verb::Suspend => "suspended",
            Verb::Resume => "resumed",
            Verb::Disable => "disabled",
            Verb::Enable => "enabled",
            Verb::Block => "blocked",
            Verb::Unblock => "allowed",
            Verb::Priority(_) => "changed",
            Verb::Details | Verb::Events => "opened",
            Verb::RestartShell => "restarted",
        };
        (what, done)
    }
}

/// An app as it is now.
struct Subject {
    meta: AppMeta,
    state: State,
    procs: Vec<ProcKey>,
}

impl Subject {
    fn of(shared: &Shared, app: u32) -> Option<Subject> {
        let meta = lock(&shared.apps).meta(app).cloned()?;
        let state = lock(&shared.rules).apps.get(&app).cloned();
        let live = lock(&shared.live);
        let mine = live.procs.iter().filter(|p| *p.1 == app);
        Some(Subject {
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
            return Some("Its file is not known".into());
        }
        Some(guard.to_string())
    }

    fn why_not(&self, verb: Verb) -> Option<String> {
        let idle = || self.procs.is_empty().then(|| "It is not running".into());
        match verb {
            Verb::Kill | Verb::Suspend => self.guard(false).or_else(idle),
            Verb::KillOne(key) => {
                let gone = !self.procs.contains(&key);
                let gone = gone.then(|| "This process has ended already".into());
                self.guard(false).or(gone)
            }
            Verb::Disable | Verb::Block => self.guard(true),
            Verb::Priority(Some(_)) => {
                // The rule is for a path.
                let bare = !self.meta.path.contains('\\');
                self.guard(false)
                    .or_else(|| self.guard(true).filter(|_| bare))
            }
            // What was done can be taken back whatever the app is now.
            Verb::Resume | Verb::Enable | Verb::Unblock | Verb::Priority(None) => None,
            Verb::Events => (!ready(Page::Events)).then(|| "There is no such page".into()),
            Verb::Details | Verb::RestartShell => None,
        }
    }

    /// True for what may belong to Windows: that is always asked about.
    fn windows(&self) -> bool {
        apps::kind(&self.meta.path, false) == AppKind::Windows
    }

    /// The question before `verb` and the setting that turns it off, if it can be turned off.
    fn question(&self, verb: Verb, tag: u32) -> Option<(Dialog, Option<&'static str>)> {
        let name = &self.meta.name;
        let windows = self.windows();
        let ends = format!("{} will be ended", count(self.procs.len()));
        let lost = "Work that is not saved is lost.";
        let (title, mut text, key) = match verb {
            Verb::Kill => (
                format!("End {name}?"),
                format!("{ends}. {lost}"),
                CONFIRM_KILL,
            ),
            Verb::KillOne(key) => (
                format!("End one process of {name}?"),
                format!("Process {} will be ended. {lost}", key.pid),
                CONFIRM_KILL,
            ),
            Verb::Disable => {
                let mut text = "It cannot start until you enable it again.".to_string();
                if !self.procs.is_empty() {
                    text += &format!(" {ends} now. {lost}");
                }
                if !self.meta.package.is_empty() {
                    text += " If Windows starts it anyway, it is ended at once.";
                }
                (format!("Disable {name}?"), text, CONFIRM_DISABLE)
            }
            Verb::Block if windows => (
                format!("Block the network of {name}?"),
                "It cannot use the network until you allow it again.".into(),
                "",
            ),
            _ => return None,
        };
        let path = &self.meta.path;
        let about = match self.meta.sign {
            _ if !path.contains('\\') => Some("Its file is not known. Its name is"),
            _ if windows => {
                Some("This is part of Windows. Without it, Windows may not work as it should.")
            }
            Sign::Valid => None,
            Sign::Unknown => Some("Its signature has not been checked yet. Its file is"),
            Sign::None | Sign::Bad => Some("It has no valid signature. Its file is"),
        };
        if let Some(about) = about {
            text += &format!("\n\n{about}\n{path}");
        }
        let key = (!windows).then_some(key);
        let dialog = Dialog {
            owner: OWNER,
            tag,
            title,
            text,
            check: key.map(|_| "Don't ask again"),
            buttons: vec![
                ("Cancel".into(), Look::Plain),
                (verb.label().into(), Look::Danger),
            ],
        };
        Some((dialog, key))
    }
}

/// Why `verb` cannot be done with `app` now, for a button that is gray then.
pub fn why_not(shared: &Shared, app: u32, verb: Verb) -> Option<String> {
    match Subject::of(shared, app) {
        Some(s) => s.why_not(verb),
        None => Some("This app is not known".into()),
    }
}

fn count(n: usize) -> String {
    let many = if n == 1 { "" } else { "es" };
    format!("{n} process{many}")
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
    /// The setting behind its check box.
    key: Option<&'static str>,
}

pub struct Flow {
    pub shared: Arc<Shared>,
    out: Vec<Cmd>,
    /// Number of the last menu or question.
    last: u32,
    menu: Option<Opened>,
    /// Questions without an answer.
    asked: Vec<Asked>,
    /// Requests to the control thread.
    sent: Vec<(u64, u32, Verb)>,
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
        }
    }

    /// The menu of `app`, for the widget `owner` at `anchor`.
    pub fn menu(&mut self, app: u32, owner: u32, anchor: Rect) -> Option<Menu> {
        // The button of an open row asks for the priorities alone.
        if owner == list::PRIORITY {
            return self.priorities(app, owner, anchor);
        }
        let s = Subject::of(&self.shared, app)?;
        let state = &s.state;
        let mut items = vec![MenuItem::note(short(&s.meta.name))];
        if let Some(why) = s.guard(false) {
            items.push(MenuItem::note(why));
        } else {
            if let Some(why) = s.guard(true) {
                items.push(MenuItem::note("Cannot be disabled or blocked"));
                items.push(MenuItem::note(why));
            }
            if s.procs.is_empty() {
                items.push(MenuItem::note("Not running"));
            }
        }
        let either = |on: bool, back: Verb, forth: Verb| Pick::Do(if on { back } else { forth });
        let mut picks = vec![
            Pick::Do(Verb::Kill),
            either(state.paused, Verb::Resume, Verb::Suspend),
            // A rule that Windows has lost can be made again.
            either(state.disabled == Some(true), Verb::Enable, Verb::Disable),
            either(state.blocked == Some(true), Verb::Unblock, Verb::Block),
            Pick::Priorities,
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
            let (verb, why) = match pick {
                Pick::Do(verb) => (verb, s.why_not(verb)),
                Pick::Priorities => {
                    let set = Verb::Priority(Some(Prio::Normal));
                    // One that is set can be taken away.
                    (set, s.why_not(set).filter(|_| state.prio.is_none()))
                }
            };
            let item = MenuItem::new(verb.label(), first + i as u32).icon(verb.icon());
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

    /// The menu of priorities, in place of the one it was chosen in.
    fn priorities(&mut self, app: u32, owner: u32, anchor: Rect) -> Option<Menu> {
        let s = Subject::of(&self.shared, app)?;
        let verbs = PRIOS.map(Some).into_iter().chain([None]);
        let picks = verbs.clone().map(|p| Pick::Do(Verb::Priority(p)));
        let first = self.open(app, owner, anchor, picks.collect());
        let mut items = vec![
            MenuItem::note(short(&s.meta.name)),
            MenuItem::note("CPU priority"),
        ];
        for (prio, action) in verbs.zip(first..) {
            let item = MenuItem::new(prio.map_or("Not set", prio_name), action);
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
        match verb {
            Verb::Details => return self.out.push(Cmd::Open(Panel::App(app))),
            Verb::Events => return self.out.push(Cmd::Filter(Page::Events, app)),
            Verb::RestartShell => return self.ask_restart(),
            _ => {}
        }
        let Some(s) = Subject::of(&self.shared, app) else {
            return self.tell(verb.label().into(), "This app is not known".into());
        };
        // It can have changed since the menu was opened.
        if let Some(why) = s.why_not(verb) {
            let (what, done) = verb.outcome(&s.meta.name);
            return self.tell(format!("{what} cannot be {done}"), why);
        }
        if verb == Verb::Priority(None) && s.state.prio.is_none() {
            return;
        }
        let tag = self.next();
        let off = |key: &str| {
            let settings = lock(&self.shared.settings);
            settings.get(key).is_some_and(|v| v == "0")
        };
        match s.question(verb, tag) {
            Some((dialog, key)) if !key.is_some_and(off) => {
                self.asked.push(Asked {
                    tag,
                    app,
                    verb,
                    key,
                });
                self.out.push(Cmd::Ask(dialog));
            }
            _ => self.send(app, verb),
        }
    }

    fn ask_restart(&mut self) {
        let tag = self.next();
        self.asked.push(Asked {
            tag,
            app: 0,
            verb: Verb::RestartShell,
            key: None,
        });
        self.out.push(Cmd::Ask(Dialog {
            owner: OWNER,
            tag,
            title: "Restart Explorer?".into(),
            text: "The taskbar and the desktop disappear for a moment. Open folder windows close \
                   and do not come back."
                .into(),
            check: None,
            buttons: vec![
                ("Cancel".into(), Look::Plain),
                ("Restart".into(), Look::Main),
            ],
        }));
    }

    fn answered(&mut self, tag: u32, yes: bool, checked: bool) {
        let Some(at) = self.asked.iter().position(|a| a.tag == tag) else {
            return; // what only tells something
        };
        let Asked { app, verb, key, .. } = self.asked.remove(at);
        if !yes {
            return;
        }
        if let (true, Some(key), Some(writer)) = (checked, key, self.shared.writer.get()) {
            let _ = writer.send(WriterMsg::Setting(key.into(), "0".into()));
        }
        self.send(app, verb);
    }

    fn send(&mut self, app: u32, verb: Verb) {
        let job = match verb {
            Verb::Kill => Job::Kill { app, only: None },
            Verb::KillOne(key) => Job::Kill {
                app,
                only: Some(key),
            },
            Verb::Suspend => Job::Suspend(app),
            Verb::Resume => Job::Resume(app),
            Verb::Disable => Job::Disable(app, true),
            Verb::Enable => Job::Disable(app, false),
            Verb::Block => Job::Network(app, true),
            Verb::Unblock => Job::Network(app, false),
            Verb::Priority(prio) => Job::Priority(app, prio),
            Verb::RestartShell => Job::RestartShell,
            Verb::Details | Verb::Events => return,
        };
        match control::ask(&self.shared, OWNER, job) {
            Some(id) => self.sent.push((id, app, verb)),
            None => self.tell(
                "Nothing was done".into(),
                "Task Control cannot do this now. Start it again and try once more.".into(),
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
            buttons: vec![("Close".into(), Look::Plain)],
        }));
    }

    /// Tells what the user has to know about the result. What went well is seen in the lists.
    fn result(&mut self, app: u32, verb: Verb, r: Report) {
        let s = Subject::of(&self.shared, app);
        let name = match &s {
            Some(s) => s.meta.name.as_str(),
            None if verb == Verb::RestartShell => "Explorer",
            None => "The app",
        };
        let (what, done) = verb.outcome(name);
        let (whole, each): (Vec<_>, Vec<_>) = r.failed.iter().partition(|f| f.0 == 0);
        let mut lines = Vec::new();
        let title = if r.failed.is_empty() {
            format!("{}: {name}", verb.label())
        } else if verb == Verb::Disable && whole.is_empty() {
            // The rule was made. Only ending what runs did not work.
            lines.push("It cannot start again, but some of it still runs.".to_string());
            format!("{name} is disabled, but not ended")
        } else {
            let state = s.as_ref().map(|s| &s.state);
            let part = match verb {
                // It is allowed here, but not everywhere it had moved to.
                Verb::Enable => state.is_some_and(|s| s.disabled.is_none()),
                Verb::Unblock => state.is_some_and(|s| s.blocked.is_none()),
                _ => r.done > 0,
            };
            if part {
                format!("{what} was only partly {done}")
            } else {
                format!("{what} could not be {done}")
            }
        };
        if r.done > 0 && !each.is_empty() {
            let (good, bad) = (count(r.done as usize), each.len());
            lines.push(format!("It worked for {good}, but not for {bad}."));
        }
        lines.extend(whole.iter().take(REASONS).map(|f| f.1.clone()));
        let reasons = each.iter().take(REASONS);
        lines.extend(reasons.map(|(pid, why)| format!("Process {pid}: {why}")));
        let more = each.len().max(whole.len()).saturating_sub(REASONS);
        if more > 0 {
            lines.push(format!("And {more} more."));
        }
        let runs = s.as_ref().is_some_and(|s| !s.procs.is_empty());
        if let Some(note) = r.note {
            lines.push(note);
        } else if verb == Verb::Block && r.failed.is_empty() && runs {
            lines.push(format!(
                "The network is blocked. Connections that are open now may stay open until {name} \
                 is started again."
            ));
        }
        if !lines.is_empty() {
            self.tell(title, lines.join("\n"));
        }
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
                self.answered(tag, button == 1, checked);
                true
            }
            _ => false,
        }
    }

    fn on_reply(&mut self, id: u64, reply: Reply) -> bool {
        // Otherwise it was asked by a window that has been closed.
        let Some(at) = self.sent.iter().position(|s| s.0 == id) else {
            return false;
        };
        let (_, app, verb) = self.sent.swap_remove(at);
        match reply {
            Reply::Action(report) => self.result(app, verb, report),
            _ => self.tell(
                verb.label().into(),
                "It is not known whether this worked.".into(),
            ),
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
                signer: "Somebody".into(),
                ..Facts::default()
            };
            reg.set_facts(id, &facts);
        }
        drop(reg);
        let mut live = lock(&shared.live);
        for app in [NOTES, PAINT, CALC, CORE, BARE] {
            live.procs.extend([(key(app, 1), app), (key(app, 2), app)]);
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
            ..State::default()
        };
        let (mut f, rx) = flow();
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
        const ALL: [&str; 5] = ["End", "Suspend", "Disable", "Block network", "CPU priority"];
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
