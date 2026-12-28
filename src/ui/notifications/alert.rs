//! What Task Control itself tells: what stands in the entry of an alert, and what its buttons do.

use crate::ai::{About, FlagState};
use crate::alerts::{Act, Alert, Cause};
use crate::apps::clean;
use crate::lang;
use crate::model::Measure;
use crate::recorder::lock;
use crate::ui::actions::{self, Verb};
use crate::ui::settings::Row;

use super::part::{fact, Button, Line, Part};
use super::picture::{self, Picture};
use super::*;

/// The only way to the engine. The tests have alerts of their own.
pub(super) mod engine {
    #[cfg(not(test))]
    pub use crate::alerts::{decide, list, quiet};
    #[cfg(test)]
    pub use crate::ui::notifications::tests::{list, quiet};
}

/// What a button of an alert does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum On {
    Act(Act),
    /// It was seen, and nothing more is to be done.
    Fine,
    Again,
    /// Takes back what was done.
    Undo,
    App,
    Events,
    Graph,
    /// Its details, which ask what it waits for.
    Waits,
    /// The details of the app that was busy when the game stuttered.
    Blamed,
    /// The drivers, where the stutter check can be started.
    Check,
}

const ONS: [On; 20] = [
    On::Act(Act::End),
    On::Act(Act::Restart),
    On::Act(Act::Open),
    On::Act(Act::LowerPriority),
    On::Act(Act::Disable),
    On::Act(Act::Block),
    On::Act(Act::SetLimit),
    On::Act(Act::Storage),
    On::Act(Act::Details),
    On::Act(Act::Later),
    On::Act(Act::Normal),
    On::Fine,
    On::Again,
    On::Undo,
    On::App,
    On::Events,
    On::Graph,
    On::Waits,
    On::Blamed,
    On::Check,
];

/// Letters of the name of another app in a button.
const SHORT: usize = 24;

/// What it is called in a button. The same thing has the same word everywhere, but some causes
/// need another one to make sense.
pub(super) fn label(act: Act, cause: Cause) -> &'static str {
    match (act, cause) {
        (Act::End, _) => t!("End", "verb"),
        (Act::Restart, _) => t!("End and open again"),
        (Act::Open, _) => t!("Open again"),
        (Act::LowerPriority, _) => t!("Lower priority", "verb"),
        (Act::Disable, _) => t!("Disable"),
        (Act::Block, _) => t!("Block network"),
        (Act::SetLimit, _) => t!("Set the limit"),
        (Act::Storage, _) => t!("Show what is large"),
        (Act::Details, Cause::DiskHealth | Cause::DiskFull) => t!("Show the disk"),
        (Act::Details, _) => t!("Details"),
        (Act::Later, Cause::NotResponding) => t!("Wait", "verb"),
        (Act::Later, _) => t!("Later"),
        (Act::Normal, Cause::Unsafe) => t!("Keep", "verb"),
        (Act::Normal, Cause::Restarted) => t!("OK"),
        (Act::Normal, Cause::Crash | Cause::DiskFull | Cause::DiskHealth | Cause::Stutter) => {
            t!("Don't tell me again")
        }
        (Act::Normal, _) => t!("It is normal"),
    }
}

/// What follows a click, in a few words.
fn follows(act: Act, cause: Cause) -> &'static str {
    match (act, cause) {
        (Act::End, _) => t!("End closes it. Work that is not saved there is lost."),
        (Act::Restart, _) => {
            t!("It is closed and started again. Work that is not saved there is lost.")
        }
        (Act::Open, _) => t!("It is started again, as from the Start menu."),
        (Act::LowerPriority, _) => t!("With a lower priority other programs go first."),
        (Act::Disable, _) => t!("Disabled, it cannot start until you enable it again."),
        (Act::Block, _) => t!("Blocked, it cannot use the network until you allow it again."),
        (Act::Storage, _) => t!("Windows shows what takes the space. Nothing is deleted."),
        (Act::Later, Cause::NotResponding) => {
            t!("Wait gives it time: many programs come back by themselves.")
        }
        (Act::Later, _) => t!("Later puts it aside, without another reminder."),
        (Act::Normal, Cause::Unsafe) => {
            t!("Keep leaves it alone and remembers that for this file.")
        }
        (Act::Normal, Cause::Restarted) => "",
        (Act::Normal, Cause::Crash | Cause::DiskFull | Cause::DiskHealth | Cause::Stutter) => "",
        (Act::Normal, _) => t!("With \"It is normal\" you are not told about this again."),
        (Act::SetLimit | Act::Details, _) => "",
    }
}

/// What goes through `actions::Flow`.
pub(super) fn verb(act: Act) -> Option<Verb> {
    match act {
        Act::End => Some(Verb::Kill),
        Act::Restart => Some(Verb::Restart),
        Act::Open => Some(Verb::Start),
        Act::LowerPriority => Some(Verb::Priority(Some(Prio::BelowNormal))),
        Act::Disable => Some(Verb::Disable),
        Act::Block => Some(Verb::Block),
        Act::SetLimit | Act::Storage | Act::Details | Act::Later | Act::Normal => None,
    }
}

/// The act that `verb` has carried out.
pub(in crate::ui) fn act_of(verb: Verb) -> Option<Act> {
    match verb {
        Verb::Kill => Some(Act::End),
        Verb::Restart => Some(Act::Restart),
        Verb::Start => Some(Act::Open),
        Verb::Priority(Some(_)) => Some(Act::LowerPriority),
        Verb::Disable => Some(Act::Disable),
        Verb::Block => Some(Act::Block),
        _ => None,
    }
}

/// What takes it back.
fn back(act: Act) -> Option<Verb> {
    match act {
        Act::LowerPriority => Some(Verb::Priority(None)),
        Act::Disable => Some(Verb::Enable),
        Act::Block => Some(Verb::Unblock),
        _ => None,
    }
}

/// What became of it.
pub(super) fn outcome(a: &Alert) -> &'static str {
    match (a.state, a.done) {
        (FlagState::Waiting | FlagState::Later, _) => "",
        (FlagState::Kept, _) => match a.cause {
            Cause::Restarted => t!("Seen"),
            Cause::Unsafe => t!("Kept"),
            Cause::Crash | Cause::DiskFull | Cause::DiskHealth | Cause::Stutter => {
                t!("Not told again")
            }
            _ => t!("Normal"),
        },
        (FlagState::Acted, Some(Act::End)) => t!("Ended"),
        (FlagState::Acted, Some(Act::Restart)) => t!("Reopened"),
        (FlagState::Acted, Some(Act::Open)) => t!("Opened again"),
        (FlagState::Acted, Some(Act::LowerPriority)) => t!("Lower priority", "state"),
        (FlagState::Acted, Some(Act::Disable)) => t!("Disabled"),
        (FlagState::Acted, Some(Act::Block)) => t!("Network blocked"),
        (FlagState::Acted, _) => t!("Seen"),
    }
}

/// The same right after the click, with what follows from it.
pub(super) fn settled(a: &Alert) -> &'static str {
    match (a.state, a.cause) {
        (FlagState::Later, Cause::NotResponding) => t!("You give it time"),
        (FlagState::Later, _) => t!("Put aside"),
        (FlagState::Kept, _) => t!("You will not be told again"),
        _ => outcome(a),
    }
}

pub(super) fn icon(cause: Cause) -> &'static str {
    match cause {
        Cause::Crash => "close_square",
        Cause::NotResponding => "moon_sleep",
        Cause::Cpu => "cpu",
        Cause::Memory => "database",
        Cause::Disk | Cause::DiskHealth => "ssd_round",
        Cause::DiskFull => "server_minimalistic",
        Cause::Upload => "global",
        Cause::Hot => "temperature",
        Cause::Restarted => "power",
        Cause::Unsafe => "shield",
        Cause::Stutter => "speedometer_middle",
    }
}

/// It can end by itself, so its row says whether it has.
pub(super) fn passes(cause: Cause) -> bool {
    matches!(
        cause,
        Cause::NotResponding
            | Cause::Cpu
            | Cause::Memory
            | Cause::Disk
            | Cause::Upload
            | Cause::Hot
    )
}

pub(super) fn button_id(alert: i64, on: On) -> u32 {
    let at = ONS.iter().position(|o| *o == on).unwrap_or(0) as u32;
    ALERT_BUTTONS + alert.rem_euclid(BUTTON_IDS) as u32 * 32 + at
}

/// The button of an alert that has this ID, whichever alert it is.
pub(super) fn on_of(id: u32) -> Option<On> {
    ONS.get((id % 32) as usize).copied()
}

/// "for 3 min", of what goes on.
pub(super) fn lasting(a: &Alert, now: i64) -> String {
    match (now - a.first).max(0) {
        // lang: no
        s @ ..60 => format!("{s} s"),
        s @ 60..3600 => format!("{} min", s / 60),
        s => format!("{} h", s / 3600),
    }
}

impl Notifications {
    /// It runs now, whatever it did before.
    fn runs(&self, app: Option<u32>) -> bool {
        let live = lock(&self.shared.live);
        app.is_some_and(|app| live.procs.values().any(|a| *a == app))
    }

    pub(super) fn alert_button(&self, a: &Alert, on: On, label: &'static str) -> Button {
        Button {
            id: button_id(a.id, on),
            label: label.into(),
            name: format!("{label}: {}", a.who()),
            enabled: true,
            main: false,
        }
    }

    /// For a game that stuttered: what leads on, in place of its own details.
    fn leads_on(&self, a: &Alert) -> Button {
        if !a.explained() {
            return self.alert_button(a, On::Check, t!("Find the driver"));
        }
        let apps = lock(&self.shared.apps);
        let Some(app) = blamed(a).and_then(|app| apps.meta(app)) else {
            // What helps against the heat, or a full memory, is said already.
            return self.alert_button(a, On::Act(Act::Details), t!("Details"));
        };
        let mut short = clean(&app.name, SHORT);
        if short.len() < app.name.len() {
            short.push('\u{2026}');
        }
        Button {
            label: tf!("Show {name}", name = short).into(),
            name: format!("{}: {}", tf!("Show {name}", name = app.name), a.name),
            ..self.alert_button(a, On::Blamed, "")
        }
    }

    pub(super) fn alert_card(&self, a: &Alert) -> Vec<Part> {
        let mut out = vec![Part::Why(a.why())];
        let decided = matches!(a.state, FlagState::Kept | FlagState::Acted);
        let back_again = a.cause == Cause::Crash && self.runs(a.app);
        if !decided && passes(a.cause) && !a.live {
            let since = when(&self.clock, a.last);
            out.push(Part::Over(tf!(
                "Over since {time}. Nothing needs to be done.",
                time = lower(&since)
            )));
        } else if !decided && back_again {
            out.push(Part::Over(t!("It is running again.").into()));
        }
        if decided {
            self.taken_back(a, &mut out);
        } else {
            self.alert_choices(a, back_again, &mut out);
        }
        let pts = self.pts.as_ref().filter(|p| p.0 == a.id);
        let picture = Picture::of(a, pts.map(|p| &p.1[..]), unix_now());
        let seen = picture.is_some();
        out.extend(picture.map(Part::Picture));
        let mut facts: Vec<Part> = a.facts.iter().map(stored).collect();
        if a.count > 1 {
            let first = lower(&when(&self.clock, a.first));
            let text = tf!("{n}, the first {time}", n = a.count, time = first);
            facts.push(fact(t!("Times", "how often"), text, None));
        }
        if let (Cause::Unsafe, Some(path)) = (a.cause, &a.path) {
            facts.push(fact(t!("File"), clean(path, PATH_MAX), None));
        }
        if !facts.is_empty() && !seen {
            out.push(Part::Space(12.0));
        }
        out.extend(facts);
        self.links(a, &mut out);
        out
    }

    fn links(&self, a: &Alert, out: &mut Vec<Part>) {
        let mut all = Vec::new();
        if a.app.is_some() && a.live && a.cause == Cause::NotResponding {
            all.push(self.alert_button(a, On::Waits, lang::get(crate::ui::details::QUESTION)));
        }
        if a.app.is_some() {
            all.push(self.alert_button(a, On::App, t!("App details")));
            all.push(self.alert_button(a, On::Events, t!("Its events")));
        }
        // What a drive reports and what is new on the PC is not seen there.
        let seen =
            passes(a.cause) || matches!(a.cause, Cause::Crash | Cause::Restarted | Cause::Stutter);
        if seen {
            all.push(self.alert_button(a, On::Graph, t!("That time on the graph")));
        }
        if all.is_empty() {
            return;
        }
        out.push(Part::Space(4.0));
        out.push(Part::Buttons(vec![all], Line::Quiet));
    }

    fn alert_choices(&self, a: &Alert, back_again: bool, out: &mut Vec<Part>) {
        let (mut act, mut leave) = (Vec::new(), Vec::new());
        let mut words: Vec<String> = Vec::new();
        // Seen is enough for what is past.
        let past = !a.live
            && (passes(a.cause)
                || matches!(a.cause, Cause::Crash | Cause::Restarted | Cause::Stutter));
        if past {
            leave.push(self.alert_button(a, On::Fine, t!("OK")));
        }
        for what in a.acts() {
            if what == Act::Open && back_again {
                continue;
            }
            // An "OK" to one of them must not keep the next one secret.
            if what == Act::Normal && a.cause == Cause::Restarted {
                continue;
            }
            // In the list of what was put aside there is no "Later".
            let aside = a.state != FlagState::Waiting || past;
            if what == Act::Later && aside {
                continue;
            }
            let mut b = match (what, a.cause) {
                (Act::Details, Cause::Stutter) => self.leads_on(a),
                _ => self.alert_button(a, On::Act(what), label(what, a.cause)),
            };
            let why = match (verb(what), a.app) {
                (Some(verb), Some(app)) => actions::why_not(&self.shared, app, verb),
                (Some(_), None) => Some(t!("The app is not known").into()),
                _ => None,
            };
            let follows = follows(what, a.cause);
            if let Some(why) = why {
                b.enabled = false;
                b.name = tf!("{button}, not possible: {why}", button = b.name, why = why);
                words.push(format!("{}: {why}.", b.label));
            } else if !follows.is_empty() && words.len() < 2 {
                words.push(follows.into());
            }
            // "Wait" is a decision like the others while it hangs.
            let leaves = matches!(what, Act::Later | Act::Normal);
            if leaves && !(what == Act::Later && a.cause == Cause::NotResponding) {
                leave.push(b);
            } else {
                act.push(b);
            }
        }
        let mut groups = vec![act, leave];
        groups.retain(|all| !all.is_empty());
        // What is recommended, if that can be done. For what is over it is to leave it.
        let over = past && passes(a.cause) || back_again;
        let main = groups.iter_mut().flatten();
        let main = main.enumerate().find(|(i, b)| match over {
            true => on_of(b.id) == Some(On::Fine),
            false => *i == 0,
        });
        if let Some((_, b)) = main.filter(|(_, b)| b.enabled) {
            b.main = true;
        }
        words.dedup();
        out.push(Part::Buttons(groups, Line::Full));
        if !words.is_empty() {
            out.push(Part::Hint(words.join(" ")));
        }
    }

    /// The buttons of what is decided.
    fn taken_back(&self, a: &Alert, out: &mut Vec<Part>) {
        let mut all = Vec::new();
        if let Some(undo) = self.undo(a) {
            let label = match undo {
                Verb::Enable => t!("Enable"),
                Verb::Unblock => t!("Allow network"),
                _ => t!("Usual priority"),
            };
            all.push(self.alert_button(a, On::Undo, label));
        }
        all.push(self.alert_button(a, On::Again, t!("Decide again")));
        out.push(Part::Buttons(vec![all], Line::Full));
        let hint = match (a.state, a.cause) {
            (FlagState::Kept, Cause::Unsafe) => t!("You are not asked about this file again."),
            (FlagState::Kept, _) => t!("You are not told about this again for this app."),
            _ => "",
        };
        if !hint.is_empty() && a.app.is_some() {
            out.push(Part::Hint(hint.into()));
        }
    }

    /// What takes back what was done, as long as that is still in force.
    fn undo(&self, a: &Alert) -> Option<Verb> {
        let verb = back(a.done.filter(|_| a.state == FlagState::Acted)?)?;
        let rules = lock(&self.shared.rules).apps.get(&a.app?).cloned()?;
        let holds = match verb {
            Verb::Enable => rules.disabled == Some(true),
            Verb::Unblock => rules.blocked == Some(true),
            _ => rules.prio.is_some(),
        };
        holds.then_some(verb)
    }

    /// Whether a decision that was just made can be taken back.
    pub(super) fn can_undo(&self, e: &Entry) -> bool {
        match e {
            Entry::Alert(a) => match (a.state, a.done) {
                (FlagState::Acted, Some(_)) => self.undo(a).is_some(),
                _ => true,
            },
            Entry::Flag(f) => match (f.state, f.verb) {
                (FlagState::Acted, Some(_)) => self.flag_undo(f).is_some(),
                _ => true,
            },
        }
    }

    pub(super) fn press_alert(&mut self, on: On, a: &Alert) {
        let decide = |state| Choice::Alert(a.id, state, None);
        let run = |s: &mut Self, app, verb| {
            s.out.push(Cmd::ActFor {
                key: Key::Alert(a.id),
                app,
                verb,
                changed: false,
            });
        };
        match on {
            On::Act(Act::Later) => self.choose(decide(FlagState::Later)),
            On::Act(Act::Normal) => self.choose(decide(FlagState::Kept)),
            On::Fine => self.choose(decide(FlagState::Acted)),
            On::Again => self.choose(decide(FlagState::Waiting)),
            On::Undo => match (self.undo(a), a.app) {
                (Some(verb), Some(app)) => run(self, app, verb),
                _ => self.choose(decide(FlagState::Waiting)),
            },
            On::Act(Act::SetLimit) => self.out.push(Cmd::Open(Panel::Setting(Row::Limits))),
            On::Act(Act::Storage) => self.out.push(Cmd::Act(0, Verb::Storage)),
            On::Act(Act::Details) => self.out.push(match (a.event, a.app, a.cause) {
                (_, _, Cause::DiskFull | Cause::DiskHealth) => Cmd::Go(Page::System),
                (Some(event), ..) => Cmd::Open(Panel::Event(event)),
                (_, Some(app), _) => Cmd::Open(Panel::App(app)),
                _ => Cmd::Go(Page::Events),
            }),
            On::Act(what) => {
                if let (Some(verb), Some(app)) = (verb(what), a.app) {
                    run(self, app, verb);
                }
            }
            On::Waits => {
                if let Some(app) = a.app {
                    crate::ui::details::ask_next(app);
                    self.out.push(Cmd::Open(Panel::App(app)));
                }
            }
            On::Blamed => self
                .out
                .extend(blamed(a).map(|app| Cmd::Open(Panel::App(app)))),
            // Only leads there: the check is started by the user, while the game runs. Without a name
            // all drivers are listed.
            On::Check => {
                let drivers = About::Driver(String::new());
                self.out.push(Cmd::Find(drivers, String::new()));
            }
            On::App => self.out.extend(a.app.map(|app| Cmd::Open(Panel::App(app)))),
            On::Events => self
                .out
                .extend(a.app.map(|app| Cmd::Filter(Page::Events, app))),
            On::Graph => {
                self.out.push(Cmd::Moment {
                    t: a.last,
                    measure: match a.cause {
                        // Where the frame rate is.
                        Cause::Stutter => Measure::Gpu,
                        _ => picture::measure(a.cause).unwrap_or(Measure::Cpu),
                    },
                });
                let row = a.app.map(|app| Cmd::Filter(Page::Monitor, app));
                self.out.extend(row);
            }
        }
    }
}

/// A fact as it was stored, in the language of the user.
fn stored((name, text): &(String, String)) -> Part {
    let line = format!("{name}: {text}");
    match lang::stored(&line).split_once(": ") {
        Some((name, text)) => fact(name, text, None),
        None => fact(name, text, None),
    }
}

/// The app that was busy when the game stuttered.
fn blamed(a: &Alert) -> Option<u32> {
    let app = a.usual.filter(|_| a.cause == Cause::Stutter)?;
    u32::try_from(app).ok()
}

/// `today, 14:30` for what `when` has given, or `today` for a day, inside a sentence. Names of months
/// stay as they are: only a date has a number in it.
pub(super) fn lower(when: &str) -> String {
    match when.split_once(", ") {
        Some((day, time)) if !day.contains(char::is_numeric) => {
            format!("{}, {time}", day.to_lowercase())
        }
        None if !when.contains(char::is_numeric) => when.to_lowercase(),
        _ => when.into(),
    }
}
