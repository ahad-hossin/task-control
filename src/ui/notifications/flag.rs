//! What an AI has flagged: what stands in its entry, and who asks to look.
//!
//! What the AI says stands in a block of its own, named "From your AI" and never mixed with what
//! Task Control knows itself. Right before anything is done the file is read once more.

use crate::ai::{About, Client, Flag, FlagState, Level, Suggest};
use crate::apps::{self, clean, fold, AppMeta};
use crate::control::{guard_of, Guard};
use crate::events::{Group, Kind};
use crate::facts::{self, Sign};
use crate::recorder::lock;
use crate::system::startup;
use crate::ui::actions::{self, Verb};
use crate::ui::apps::{used, Used, ACTIVITIES};
use crate::ui::events::unix_now;

use super::part::{fact, Button, Line, Part};
use super::*;

/// What the file of an entry is now, compared with when it was flagged.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum File {
    Same,
    Changed,
    Gone,
    Unknown,
}

/// What a look at the file has found.
#[derive(Clone, PartialEq, Debug)]
pub(super) struct Seen {
    pub flag: i64,
    pub file: File,
    pub sign: Sign,
    pub signer: String,
    pub sha256: Option<[u8; 32]>,
    /// It is among what starts with Windows, and on. `None`: Windows did not say.
    pub starts: Option<bool>,
}

/// Reads the whole file, so only on a thread of its own.
pub(super) fn look(flag: &Flag) -> Seen {
    let mut seen = Seen {
        flag: flag.id,
        file: File::Unknown,
        sign: Sign::Unknown,
        signer: String::new(),
        sha256: None,
        starts: None,
    };
    let Some(path) = flag.subject.path.as_deref() else {
        return seen;
    };
    match crate::open::look(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => seen.file = File::Gone,
        Err(_) => {}
        Ok(_) => {
            let facts = facts::read(path);
            seen.file = match (flag.subject.sha256, facts.sha256) {
                (Some(then), Some(now)) if then == now => File::Same,
                (Some(_), Some(_)) => File::Changed,
                _ => File::Unknown,
            };
            (seen.sign, seen.signer, seen.sha256) = (facts.sign, facts.signer, facts.sha256);
        }
    }
    if matches!(flag.about, About::App(_)) {
        let all = startup::list().ok();
        seen.starts = all.map(|all| {
            let mine = |i: &startup::Item| {
                let file = i.file.as_ref().map(|f| fold(&f.to_string_lossy()));
                i.enabled && file == Some(fold(path))
            };
            all.iter().any(mine)
        });
    }
    seen
}

/// What Task Control itself says about a file, in a sentence, and whether that is a warning.
/// `app`: it is about the program itself, and not about something that is started through it.
pub(super) fn verdict(meta: &AppMeta, guard: Option<Guard>, app: bool) -> (String, bool) {
    let signer = clean(&meta.signer, 100);
    let valid = meta.sign == Sign::Valid;
    let microsoft = [
        "Microsoft Windows",
        "Microsoft Windows Publisher",
        "Microsoft Corporation",
    ];
    let microsoft = valid && microsoft.contains(&meta.signer.as_str());
    let defender = microsoft && meta.path.contains(r"\Windows Defender");
    // The folder alone is no proof of who made a file.
    let windows = !apps::is_file_path(&meta.path) || apps::under(&meta.path, apps::windows_dir());
    let file = meta.path.rsplit('\\').next().unwrap_or_default();
    let host = windows && apps::runs_others(&meta.path);
    let fine = |s: &str| (s.to_string(), false);
    match (guard, meta.sign) {
        _ if host && !app => (
            format!(
                "It is started through {file}, a part of Windows that runs what others give it. \
                 So the signature of that file says nothing about this."
            ),
            true,
        ),
        (Some(Guard::Own), _) => fine("This is Task Control itself."),
        (Some(Guard::Security), _) => fine("This is security software. It protects your PC."),
        (Some(_), _) if defender => fine("This is part of Windows and protects your PC."),
        (Some(Guard::Core | Guard::Critical | Guard::NoPath), _) if !host => {
            fine("This is part of Windows, and Windows does not work without it.")
        }
        _ if windows && microsoft => {
            let more = match host {
                true => " But it runs what other programs give it, so see what has started it.",
                false => "",
            };
            (
                format!("This is part of Windows, signed by {signer}.{more}"),
                false,
            )
        }
        _ if valid && meta.signer.contains("Hardware Compatibility") => {
            fine("Microsoft has signed it for the company that made it. It is not part of Windows.")
        }
        _ if valid && signer.is_empty() => fine("Its app package has a valid signature."),
        _ if valid => (
            format!("Signed by {signer}. That says who made it, not what it does."),
            false,
        ),
        (_, Sign::None) if windows => (
            "It lies in the folder of Windows, but nobody has signed it.".into(),
            true,
        ),
        (_, Sign::None) => {
            fine("Nobody has signed it, so its maker is not known. That is common for small tools.")
        }
        (_, Sign::Bad) => (
            "Its signature is not valid. The file may have been changed after it was signed."
                .into(),
            true,
        ),
        _ => fine("Its signature could not be checked."),
    }
}

pub(super) fn level_name(level: Level) -> &'static str {
    match level {
        Level::Look => "Worth a look",
        Level::Suspicious => "Suspicious",
        Level::Dangerous => "Dangerous",
    }
}

fn suggestion(s: Suggest) -> &'static str {
    match s {
        Suggest::Nothing => "",
        Suggest::End => "It suggests: End.",
        Suggest::Disable => "It suggests: Disable.",
        Suggest::Block => "It suggests: Block network.",
    }
}

/// What became of an entry, for its row.
pub(super) fn outcome(f: &Flag) -> &'static str {
    match (f.state, f.verb) {
        (FlagState::Acted, Some(Suggest::End)) => "Ended",
        (FlagState::Acted, Some(Suggest::Disable)) => "Disabled",
        (FlagState::Acted, Some(Suggest::Block)) => "Network blocked",
        (FlagState::Acted, _) => "Dealt with",
        (FlagState::Kept, _) => "Kept",
        (FlagState::Waiting | FlagState::Later, _) => "",
    }
}

/// The kind of the event a flag is about: our key begins with its number.
pub(super) fn event_kind(f: &Flag) -> Option<Kind> {
    let number = f.subject.key.split_once(':')?.0.parse::<u8>().ok()?;
    Kind::ALL.into_iter().find(|k| *k as u8 == number)
}

/// Icon, and what it is if it is no app.
pub(super) fn sort_of(f: &Flag) -> (&'static str, &'static str) {
    match f.about {
        About::App(_) => ("widget", ""),
        About::Startup(_) => ("power", "Starts with Windows"),
        About::Service(_) => ("server_square", "Service"),
        About::Driver(_) => ("cpu", "Driver"),
        About::Event(_) => event_kind(f).map_or(("history", "Event"), |k| (k.icon(), k.title())),
    }
}
pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// What a button of an entry does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(super) enum Do {
    End,
    Disable,
    Block,
    Enable,
    Unblock,
    Keep,
    Later,
    Again,
    Done,
    Show,
    Event,
    Details,
    Events,
    CopyPath,
    CopyHash,
}

pub(super) const DOS: [Do; 15] = [
    Do::End,
    Do::Disable,
    Do::Block,
    Do::Enable,
    Do::Unblock,
    Do::Keep,
    Do::Later,
    Do::Again,
    Do::Done,
    Do::Show,
    Do::Event,
    Do::Details,
    Do::Events,
    Do::CopyPath,
    Do::CopyHash,
];

impl Do {
    fn label(self) -> &'static str {
        match self {
            Do::End => "End",
            Do::Disable => "Disable",
            Do::Block => "Block network",
            Do::Enable => "Enable",
            Do::Unblock => "Allow network",
            Do::Keep => "Keep",
            Do::Later => "Later",
            Do::Again => "Decide again",
            Do::Done => "I have dealt with it",
            Do::Show => "Show in System",
            Do::Event => "Open event",
            Do::Details => "App details",
            Do::Events => "Its events",
            Do::CopyPath | Do::CopyHash => "Copy",
        }
    }

    pub fn verb(self) -> Option<Verb> {
        match self {
            Do::End => Some(Verb::Kill),
            Do::Disable => Some(Verb::Disable),
            Do::Block => Some(Verb::Block),
            Do::Enable => Some(Verb::Enable),
            Do::Unblock => Some(Verb::Unblock),
            _ => None,
        }
    }
}

pub(super) fn button_id(flag: i64, what: Do) -> u32 {
    BUTTONS + flag.rem_euclid(BUTTON_IDS) as u32 * 16 + what as u32
}

impl Notifications {
    pub(super) fn press_flag(&mut self, what: Do, f: &Flag, id: u32) {
        let flag = |state| Choice::Flag(f.id, state, None);
        match what {
            Do::End | Do::Disable | Do::Block => {
                self.acting = what.verb();
                self.look();
            }
            // Taking back needs no look at the file.
            Do::Enable | Do::Unblock => {
                if let (Some(app), Some(verb)) = (app_of(f), what.verb()) {
                    self.out.push(Cmd::ActFor {
                        key: Key::Flag(f.id),
                        app,
                        verb,
                        changed: false,
                    });
                }
            }
            Do::Keep => self.choose(flag(FlagState::Kept)),
            Do::Later => self.choose(flag(FlagState::Later)),
            Do::Again => self.choose(flag(FlagState::Waiting)),
            Do::Done => self.choose(flag(FlagState::Acted)),
            Do::Show => {
                let name = f.subject.name.clone();
                self.out.push(Cmd::Find(f.about.clone(), name));
            }
            Do::Event => {
                if let About::Event(event) = f.about {
                    self.out.push(Cmd::Open(Panel::Event(event)));
                }
            }
            Do::Details => {
                let app = f.subject.app.map(|app| Cmd::Open(Panel::App(app)));
                self.out.extend(app);
            }
            Do::Events => {
                let app = f.subject.app.map(|app| Cmd::Filter(Page::Events, app));
                self.out.extend(app);
            }
            Do::CopyPath | Do::CopyHash => {
                let text = match what {
                    Do::CopyPath => f.subject.path.clone(),
                    _ => self.hash(f).map(|h| hex(&h)),
                };
                if actions::copy(&text.unwrap_or_default()) {
                    self.copied = Some((id, 3));
                } else {
                    self.message = "It was not copied: another program is using the clipboard. \
                                    Try again."
                        .into();
                }
            }
        }
    }

    /// What takes back what was done, as long as that is still in force.
    pub(super) fn flag_undo(&self, f: &Flag) -> Option<Verb> {
        let rules = lock(&self.shared.rules).apps.get(&app_of(f)?).cloned()?;
        match f.verb.filter(|_| f.state == FlagState::Acted)? {
            Suggest::Disable if rules.disabled == Some(true) => Some(Verb::Enable),
            Suggest::Block if rules.blocked == Some(true) => Some(Verb::Unblock),
            _ => None,
        }
    }

    /// Of the file as it is now, or as it was when it was flagged.
    fn hash(&self, f: &Flag) -> Option<[u8; 32]> {
        let now = self.seen.as_ref().and_then(|s| s.sha256);
        now.or(f.subject.sha256)
    }

    // --- What an entry says ---

    fn button(&self, f: &Flag, what: Do, name: impl Into<String>, enabled: bool) -> Button {
        let id = button_id(f.id, what);
        let copied = self.copied.is_some_and(|c| c.0 == id);
        Button {
            id,
            label: if copied { "Copied" } else { what.label() }.into(),
            name: match copied {
                true => "Copied".into(),
                false => name.into(),
            },
            enabled,
            main: false,
        }
    }

    /// The file of the open entry is being read.
    fn looking(&self) -> bool {
        self.asked.iter().any(|a| a.2 == Ask::Look)
    }

    pub(super) fn flag_card(&self, f: &Flag) -> Vec<Part> {
        let name = &f.subject.name;
        let client = self.ais.iter().find(|c| c.id == f.client);
        let who = match client {
            Some(c) => format!("From your AI, {}", clean(&c.name, 60)),
            None => "From your AI".into(),
        };
        let mut out = vec![
            Part::Ai {
                who,
                level: f.level,
                reason: f.reason.clone(),
                evidence: f.evidence.clone(),
                suggests: suggestion(f.suggest),
            },
            Part::Head("What Task Control knows"),
        ];
        self.own_facts(f, &mut out);
        let mut quiet = Vec::new();
        if matches!(f.about, About::Event(_)) {
            quiet.push(self.button(f, Do::Event, "Open event", true));
        }
        if f.subject.app.is_some() {
            quiet.push(self.button(f, Do::Details, format!("Details of {name}"), true));
            quiet.push(self.button(f, Do::Events, format!("Events of {name}"), true));
        }
        if !quiet.is_empty() {
            out.push(Part::Buttons(vec![quiet], Line::Quiet));
        }
        self.choices(f, &mut out);
        out
    }

    fn own_facts(&self, f: &Flag, out: &mut Vec<Part>) {
        let known = f
            .subject
            .app
            .and_then(|app| lock(&self.shared.apps).meta(app).cloned());
        let app = app_of(f);
        let path = f.subject.path.clone().unwrap_or_default();
        let mut meta = known.clone().unwrap_or_default();
        if app.is_none() || known.is_none() {
            meta.path.clone_from(&path);
        }
        let seen = self.seen.as_ref();
        if let Some(seen) = seen.filter(|s| s.sign != Sign::Unknown) {
            (meta.sign, meta.signer) = (seen.sign, seen.signer.clone());
        }
        let file = seen.map(|s| s.file);
        // Of a file that is gone and never was checked there is nothing to say.
        let blank = meta.path.is_empty() || file == Some(File::Gone) && meta.sign == Sign::Unknown;
        if let About::Event(_) = f.about {
            // The app is only what the event belongs to, such as the browser of an extension.
            let what = event_kind(f).map_or("", |k| k.about());
            if !what.is_empty() {
                out.push(Part::Verdict(what.into(), false));
            }
            if let Some(meta) = &known {
                let by = meta.by();
                let text = match by.is_empty() {
                    true => meta.name.clone(),
                    false => format!("{}, {by}", meta.name),
                };
                out.push(fact("App", clean(&text, NAME_MAX), None));
            }
        } else if !blank {
            let state = app.and_then(|app| lock(&self.shared.rules).apps.get(&app)?.guard);
            let guard = guard_of(&meta, true).or(state).filter(|_| app.is_some());
            let (words, warns) = match seen {
                None if meta.sign == Sign::Unknown && guard.is_none() && self.looking() => {
                    ("Reading its file\u{2026}".into(), false)
                }
                _ => verdict(&meta, guard, app.is_some()),
            };
            out.push(Part::Verdict(words, warns));
        }
        match file {
            Some(File::Changed) => out.push(Part::Verdict(actions::CHANGED.into(), true)),
            Some(File::Gone) => out.push(Part::Verdict("The file is gone.".into(), true)),
            _ => {}
        }
        if let Some(app) = app {
            let running = lock(&self.shared.live)
                .procs
                .values()
                .filter(|a| **a == app)
                .count();
            let text = match running {
                0 => "Not now".into(),
                1 => "Yes, 1 process".into(),
                n => format!("Yes, {n} processes"),
            };
            out.push(fact("Running", text, None));
            let rules = lock(&self.shared.rules)
                .apps
                .get(&app)
                .cloned()
                .unwrap_or_default();
            let force: Vec<&str> = [
                (rules.disabled == Some(true), "Disabled"),
                (rules.blocked == Some(true), "Network blocked"),
            ]
            .into_iter()
            .filter(|r| r.0)
            .map(|r| r.1)
            .collect();
            if !force.is_empty() {
                out.push(fact("Your rules", force.join(", "), None));
            }
            if meta.first_seen > 0 {
                let day = self.clock.day_of(meta.first_seen);
                out.push(fact("First seen", day, None));
            }
            let starts = match seen.map(|s| s.starts) {
                None if self.looking() => "Reading\u{2026}",
                Some(Some(true)) => "Yes",
                Some(Some(false)) => "No",
                _ => "Not known",
            };
            out.push(fact("Starts with Windows", starts, None));
            let last = lock(&self.shared.activity).get(&app).copied();
            let last = self.has_used(last.unwrap_or_default());
            out.push(fact("Has used", last, None));
        }
        if !path.is_empty() {
            let copy = self.button(f, Do::CopyPath, "Copy path", true);
            out.push(fact("File", clean(&path, PATH_MAX), Some(copy)));
        } else if app.is_some() {
            out.push(fact("File", "Not known", None));
        }
        if let Some(hash) = self.hash(f) {
            let copy = self.button(f, Do::CopyHash, "Copy SHA-256 hash", true);
            let short = format!("{}\u{2026}", hex(&hash[..12]));
            out.push(fact("SHA-256", short, Some(copy)));
        }
        if file == Some(File::Unknown) {
            out.push(fact("Changed since", "Not known", None));
        }
    }

    /// `Network now, Microphone yesterday`.
    fn has_used(&self, last: [i64; 4]) -> String {
        let now = unix_now();
        let all = last.into_iter().zip(ACTIVITIES);
        let all = all.filter_map(|(last, (_, name))| match used(last, now) {
            Used::Never => None,
            Used::Now => Some(format!("{name}: now")),
            _ => Some(format!(
                "{name}: {}",
                self.clock.day_of(last).to_lowercase()
            )),
        });
        let all: Vec<String> = all.collect();
        match all.is_empty() {
            true => "No network, microphone, camera or location so far".into(),
            false => all.join(", "),
        }
    }

    fn choices(&self, f: &Flag, out: &mut Vec<Part>) {
        let name = &f.subject.name;
        let of = |what: Do| self.button(f, what, format!("{}: {name}", what.label()), true);
        let app = app_of(f);
        let rules = app.and_then(|app| lock(&self.shared.rules).apps.get(&app).cloned());
        let rules = rules.unwrap_or_default();
        if matches!(f.state, FlagState::Kept | FlagState::Acted) {
            let mut all = Vec::new();
            match self.flag_undo(f) {
                Some(Verb::Enable) => all.push(of(Do::Enable)),
                Some(_) => all.push(of(Do::Unblock)),
                None => {}
            }
            let back = !all.is_empty();
            all.push(of(Do::Again));
            out.push(Part::Buttons(vec![all], Line::Full));
            out.push(Part::Hint(match (f.state, f.verb) {
                (FlagState::Kept, _) => {
                    "You kept this. Your AI can flag it again only when something about it has changed \
                     or cannot be checked."
                        .into()
                }
                (_, Some(Suggest::End)) => {
                    "You ended this. That cannot be taken back; start it again if you need it."
                        .into()
                }
                _ if back => "After you take it back, this waits again.".into(),
                _ => "Decide again puts it back to what waits.".into(),
            }));
            return;
        }
        let gone = self.seen.as_ref().is_some_and(|s| s.file == File::Gone);
        let leave = |later: bool| {
            let mut all = vec![of(Do::Keep)];
            if later && f.state == FlagState::Waiting && !gone {
                all.push(of(Do::Later));
            }
            all
        };
        let this = match f.about {
            About::App(_) => " for this file",
            _ => "",
        };
        let keep = format!("Keep leaves it alone and remembers that{this}.");
        let hint = match f.state {
            _ if gone => "Keep leaves it as it is and moves this to Decided.".into(),
            FlagState::Later => keep,
            _ => format!("{keep} Later puts it aside, without another reminder."),
        };
        let Some(app) = app else {
            let (show, words) = match f.about {
                About::Startup(_) => (true, "You can switch it off in System."),
                About::Service(_) => (true, "In System you see what it does, and can stop it."),
                About::Driver(_) => (
                    true,
                    "Task Control removes no drivers, as that can keep Windows from starting. If \
                     you do not want it, uninstall the program it came with.",
                ),
                _ => match event_kind(f) {
                    Some(k) if k.group() == Group::Browser => {
                        (false, "An extension is removed in the browser itself.")
                    }
                    Some(Kind::Hosts) => (false, "Task Control does not change the hosts file."),
                    _ => (false, ""),
                },
            };
            let mut act = Vec::new();
            if show {
                act.push(of(Do::Show));
            }
            act.push(of(Do::Done));
            out.push(Part::Buttons(vec![act, leave(true)], Line::Full));
            let words = match words {
                "" => hint,
                words => format!("{words}\n{hint}"),
            };
            out.push(Part::Hint(words));
            return;
        };
        let mut act = Vec::new();
        let mut whys: Vec<(&str, String)> = Vec::new();
        for what in [Do::End, Do::Disable, Do::Block] {
            let Some(verb) = what.verb() else { continue };
            let why = actions::why_not(&self.shared, app, verb);
            // A file that is gone cannot start again, but what runs of it can be ended.
            if gone && (what != Do::End || why.is_some()) {
                continue;
            }
            let why = why.or_else(|| match what {
                Do::Disable if rules.disabled == Some(true) => Some("It is disabled".into()),
                Do::Block if rules.blocked == Some(true) => Some("It is blocked".into()),
                _ => None,
            });
            let mut b = of(what);
            b.enabled = why.is_none() && self.acting.is_none();
            if let Some(why) = why {
                b.name = format!("{}, not possible: {why}", b.name);
                whys.push((what.label(), why));
            }
            act.push(b);
        }
        let mut groups = vec![act, leave(true)];
        groups.retain(|all| !all.is_empty());
        out.push(Part::Buttons(groups, Line::Full));
        let mut words = Vec::new();
        if self.acting.is_some() {
            words.push("Reading the file once more\u{2026}".to_string());
        }
        // Protected in every way is said once.
        if whys.len() == 3 && whys.iter().all(|w| w.1 == whys[0].1) {
            let why = &whys[0].1;
            words.push(format!("Cannot be ended, disabled or blocked. {why}."));
        } else {
            words.extend(whys.iter().map(|(what, why)| format!("{what}: {why}.")));
        }
        words.push(hint);
        out.push(Part::Hint(words.join("\n")));
    }

    /// A client that wants to look for the first time, or from another program than before.
    pub(super) fn client_card(&self, c: &Client) -> Vec<Part> {
        let id = |part| client_id(c.id, part);
        let button = |part, label: &'static str| Button {
            id: id(part),
            label: label.into(),
            name: format!("{label}: {}", clean(&c.name, 60)),
            enabled: self.allowing.is_none(),
            main: false,
        };
        let signed = match (&c.signer, c.sha256) {
            (Some(by), _) => {
                let by = clean(by, 100);
                // PowerShell, Python and the like: whoever wrote the script has no signature.
                match c.path.as_deref().is_some_and(apps::runs_others) {
                    true => (
                        format!(
                            "The program is signed by {by}. But it runs what others give it, so \
                             that does not say who asks."
                        ),
                        true,
                    ),
                    false => (format!("The program is signed by {by}."), false),
                }
            }
            (None, Some(_)) => ("The program has no valid signature.".into(), true),
            (None, None) => ("The program could not be checked.".into(), true),
        };
        let path = match &c.path {
            Some(path) => clean(path, PATH_MAX),
            None => "Not known".into(),
        };
        vec![
            Part::Verdict(signed.0, signed.1),
            fact("Program", path, None),
            Part::Buttons(
                vec![vec![
                    button(ALLOW, "Allow"),
                    button(REFUSE, "Don't allow"),
                ]],
                Line::Full,
            ),
            Part::Hint(
                "It could then read what runs here and flag things for you. It can change nothing. \
                 Allow it only if this is the AI you have set up."
                    .into(),
            ),
            Part::Buttons(vec![vec![button(SEES, "What it can see")]], Line::Quiet),
        ]
    }
}

/// The app that can be acted on. An event may only name the app it belongs to.
pub(super) fn app_of(f: &Flag) -> Option<u32> {
    match f.about {
        About::App(app) => Some(app),
        _ => None,
    }
}
