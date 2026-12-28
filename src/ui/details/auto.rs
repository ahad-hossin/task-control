//! The automatic rule of the app. A card of the details panel: one sentence whose parts are
//! chosen, and what the rule does now. Nothing is made until "Set rule" is pressed.

use std::cell::Cell;
use std::sync::atomic::Ordering::Relaxed;

use super::{date, Part, Press, Seen, CARD_IDS, CARD_ID_STEP, OWNER, SLOTS};
use crate::control::auto::{Auto, Of, Then};
use crate::control::{self, Job};
use crate::model::{Entry, A_CPU, A_DISK_R, A_DISK_W, A_MEM, A_NET_RX, A_NET_TX};
use crate::recorder::{lock, Reply};
use crate::ui::apps::unix_now;
use crate::ui::fmt;
use crate::ui::gfx::Rect;
use crate::ui::screens::{ready, Cmd, Page};
use crate::ui::widgets::{Menu, MenuItem};

const OF: u32 = CARD_IDS + SLOTS[1] * CARD_ID_STEP;
const LIMIT: u32 = OF + 1;
const TIME: u32 = OF + 2;
const THEN: u32 = OF + 3;
const SET: u32 = OF + 4;
const CANCEL: u32 = OF + 5;
const REMOVE: u32 = OF + 6;
const EVENTS: u32 = OF + 7;
/// The lines of the menu of each of the first four, plus its number times `STEP`.
const PICKS: u32 = OF + 0x100;
const STEP: u32 = 0x10;

const KINDS: [Of; 4] = [Of::Cpu, Of::Memory, Of::Disk, Of::Network];
const TIMES: [u16; 5] = [1, 5, 10, 30, 60];
const THENS: [Then; 3] = [Then::Tell, Then::Lower, Then::Efficiency];
/// What "Add a rule" begins with.
const FIRST: Auto = Auto {
    of: Of::Cpu,
    limit: 2500,
    minutes: 10,
    then: Then::Tell,
};

/// In the unit of `Auto::limit`.
fn limits(of: Of) -> &'static [u32] {
    match of {
        Of::Cpu => &[1000, 2500, 5000, 7500],
        Of::Memory => &[1 << 10, 2 << 10, 4 << 10, 8 << 10, 16 << 10],
        Of::Disk => &[5 << 10, 20 << 10, 50 << 10, 100 << 10],
        Of::Network => &[1 << 10, 5 << 10, 10 << 10, 50 << 10],
    }
}

fn capital(text: &str) -> String {
    let mut all = text.chars();
    let first = all.next().into_iter().flat_map(char::to_uppercase);
    first.chain(all).collect()
}

thread_local! {
    /// The app that "Add a rule" was chosen for, until its panel has taken it.
    static NEW: Cell<Option<u32>> = const { Cell::new(None) };
}

/// The panel of this app begins with a new rule. For the thread of the window.
pub fn add_rule(app: u32) {
    NEW.set(Some(app));
}

#[derive(Default)]
pub(super) struct Card {
    /// The rule that is being made.
    draft: Option<Auto>,
    /// What is measured now, for the rule that is there.
    now: Option<String>,
    resting: bool,
    asked: Option<u64>,
    trouble: Option<String>,
}

impl Card {
    /// What the sentence says. `true` for one that is only being made.
    fn shown(&self, d: &Seen) -> Option<(Auto, bool)> {
        let new = (NEW.get() == Some(d.app)).then_some(FIRST);
        match (d.state.auto, self.draft.or(new)) {
            (Some(rule), _) => Some((rule, false)),
            (None, draft) => draft.map(|r| (r, true)),
        }
    }

    fn ask(&mut self, d: &Seen, rule: Option<Auto>) {
        self.asked = control::ask(d.shared, OWNER, Job::Auto(d.app, rule));
        self.trouble = (self.asked.is_none()).then(|| t!("Task Control is not ready").into());
    }

    fn change(&mut self, d: &Seen, rule: Auto) {
        match d.state.auto {
            Some(_) => self.ask(d, Some(rule)),
            None => self.draft = Some(rule),
        }
    }

    /// What the rule does now, and why.
    fn status(&self, d: &Seen, rule: Auto) -> Part {
        let now = self.now.clone().unwrap_or(t!("not known").into());
        let text = match d.state.acting {
            Some(a) => {
                let long_ago = unix_now() - a.since > 43_200;
                let since = match long_ago {
                    true => date(Some(a.since)),
                    false => {
                        let time = fmt::axis_time(a.since, 86_400);
                        let amount = rule.of.amount(a.value);
                        tf!(
                            "{time}, when it used {amount}",
                            time = time,
                            amount = amount
                        )
                    }
                };
                match rule.then {
                    Then::Tell => tf!("Over the limit since {since}", since = since),
                    _ => tf!("Acting since {since}", since = since),
                }
            }
            None if self.resting => t!("Rests while recording is paused").into(),
            None if d.procs.is_empty() => t!("Waits until the app runs").into(),
            None => tf!("Watching, now {now}", now = now),
        };
        let mut more = Vec::new();
        if ready(Page::Events) {
            let name = t!("Events of this app");
            more.push(Press::new(EVENTS, t!("Events"), name, true));
        }
        Part::Line("pulse", text, Err(more))
    }

    /// What will happen, for whoever wonders about the choice.
    fn meaning(d: &Seen, rule: Auto) -> String {
        let under = rule.of.amount(rule.limit.into());
        let end = tf!(
            "Everything is as before once it has been under {under} {time} or more.",
            under = under,
            time = rule.time()
        );
        match rule.then {
            Then::Tell => t!("You get a notification. Nothing about the app is changed.").into(),
            _ if d.state.efficiency => t!(
                "Efficiency mode is on for this app already, so this changes nothing until you \
                 turn it off."
            )
            .into(),
            Then::Lower => {
                let first = t!("Other apps go first when the processor is busy.");
                format!("{first} {end}")
            }
            Then::Efficiency => {
                let slower = t!("It runs slower and saves power.");
                let low = t!("Another program that it starts meanwhile may keep a low priority.");
                format!("{slower} {end} {low}")
            }
        }
    }

    fn menu(owner: u32, anchor: Rect, rule: Auto) -> Menu {
        let first = PICKS + (owner - OF) * STEP;
        let item = |(i, (text, on)): (u32, (String, bool))| {
            MenuItem::new(capital(&text), first + i).checked(on)
        };
        let all: Vec<(String, bool)> = match owner {
            OF => {
                let one = |k: Of| (k.name().into(), k == rule.of);
                KINDS.map(one).into()
            }
            LIMIT => {
                let one = |&limit| (Auto { limit, ..rule }.over(), limit == rule.limit);
                limits(rule.of).iter().map(one).collect()
            }
            TIME => {
                let one = |minutes| (Auto { minutes, ..rule }.time(), minutes == rule.minutes);
                TIMES.map(one).into()
            }
            _ => {
                let one = |then: Then| (then.name().into(), then == rule.then);
                THENS.map(one).into()
            }
        };
        Menu {
            owner,
            anchor,
            items: (0..).zip(all).map(item).collect(),
        }
    }

    /// The rule with line `i` of the menu of `owner`.
    fn picked(owner: u32, i: usize, rule: Auto) -> Option<Auto> {
        Some(match owner {
            OF => {
                let of = *KINDS.get(i)?;
                let same = of == rule.of;
                let limit = if same { rule.limit } else { limits(of)[1] };
                Auto { of, limit, ..rule }
            }
            LIMIT => Auto {
                limit: *limits(rule.of).get(i)?,
                ..rule
            },
            TIME => Auto {
                minutes: *TIMES.get(i)?,
                ..rule
            },
            _ => Auto {
                then: *THENS.get(i)?,
                ..rule
            },
        })
    }
}

fn measured(d: &Seen, rule: Auto) -> Option<String> {
    let live = lock(&d.shared.live);
    let net = rule.of == Of::Network;
    if live.now.is_empty() || net && live.unknown.net {
        return None;
    }
    let of = |e: &Entry| match rule.of {
        Of::Disk => fmt::rate(e.v[A_DISK_R] + e.v[A_DISK_W]),
        Of::Network => fmt::rate(e.v[A_NET_RX] + e.v[A_NET_TX]),
        Of::Cpu => fmt::pct(e.v[A_CPU]),
        Of::Memory => fmt::bytes(e.v[A_MEM] << 10),
    };
    let none = Entry::default();
    let mine = live.now.iter().find(|e| e.id == d.app);
    Some(of(mine.unwrap_or(&none)))
}

impl super::Card for Card {
    fn tick(&mut self, d: &Seen) -> bool {
        let new = NEW.take() == Some(d.app);
        if new && d.state.auto.is_none() {
            self.draft = Some(FIRST);
        }
        let now = d.state.auto.and_then(|rule| measured(d, rule));
        let resting = d.shared.paused.load(Relaxed);
        let changed = (&self.now, self.resting) != (&now, resting);
        (self.now, self.resting) = (now, resting);
        new || changed && d.state.auto.is_some()
    }

    fn parts(&self, d: &Seen) -> Vec<Part> {
        let Some((rule, new)) = self.shown(d) else {
            return Vec::new();
        };
        let word = |text: &str| (0, text.to_string(), String::new());
        let choice = |id, what: &str, text: String| {
            let said = format!("{what}: {text}");
            (id, text, said)
        };
        let remove = Press::new(REMOVE, t!("Remove"), t!("Remove the automatic rule"), true);
        let mut out = vec![
            match new {
                true => Part::Head(t!("New rule").into(), None),
                false => Part::Head(t!("Automatic rule").into(), Some(remove)),
            },
            Part::Choices(vec![
                word(t!("When", "rule")),
                choice(OF, t!("What is watched"), rule.of.name().into()),
                word(t!("is", "rule")),
                choice(LIMIT, t!("Limit"), rule.over()),
                choice(TIME, t!("For how long"), rule.time()),
                word(t!("then", "rule")),
                choice(THEN, t!("What happens"), rule.then.name().into()),
            ]),
            Part::Words(Card::meaning(d, rule), true),
        ];
        if new {
            let ready = self.asked.is_none() && d.guards.1.is_none();
            out.push(Part::Buttons(vec![
                Press::new(SET, t!("Set rule"), t!("Set rule"), ready),
                Press::new(CANCEL, t!("Cancel"), t!("Cancel the new rule"), true),
            ]));
        } else {
            out.insert(2, self.status(d, rule));
        }
        if let Some(why) = &self.trouble {
            out.push(Part::Words(why.clone(), false));
        }
        out
    }

    fn action(&mut self, a: u32, at: Rect, d: &Seen, out: &mut Vec<Cmd>) -> bool {
        if !(OF..OF + CARD_ID_STEP).contains(&a) {
            return false;
        }
        let Some((rule, new)) = self.shown(d) else {
            return true;
        };
        match a {
            OF..=THEN => out.push(Cmd::Menu(Card::menu(a, at, rule))),
            SET if new && self.asked.is_none() => self.ask(d, Some(rule)),
            CANCEL => {
                NEW.set(None);
                (self.draft, self.trouble) = (None, None);
            }
            REMOVE => self.ask(d, None),
            EVENTS => out.push(Cmd::Filter(Page::Events, d.app)),
            PICKS.. => {
                let (owner, i) = (OF + (a - PICKS) / STEP, (a - PICKS) % STEP);
                let picked = Card::picked(owner, i as usize, rule);
                if let Some(rule) = picked.filter(|r| *r != rule) {
                    self.change(d, rule);
                }
            }
            _ => {}
        }
        true
    }

    fn reply(&mut self, id: u64, r: &Reply) -> bool {
        if self.asked != Some(id) {
            return false;
        }
        self.asked = None;
        self.trouble = match r {
            Reply::Action(r) if r.failed.is_empty() => {
                self.draft = None;
                r.note.clone()
            }
            Reply::Action(r) => {
                let why = r.failed[0].1.trim_end_matches('.');
                Some(tf!("The rule was not changed. {why}.", why = why))
            }
            _ => Some(t!("It is not known whether this worked.").into()),
        };
        true
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering::Release;
    use std::sync::mpsc::{channel, Receiver};
    use std::sync::Arc;

    use super::super::KILL;
    use super::*;
    use crate::control::auto::Acting;
    use crate::control::{Guard, Prio, Report, State};
    use crate::recorder::Shared;
    use crate::ui::actions::{Flow, Verb};
    use crate::ui::apps;
    use crate::ui::gallery::{desk, frame_with, themes, Front, DEFAULT, SMALLEST};
    use crate::ui::gfx::Gfx;
    use crate::ui::kit::rect;
    use crate::ui::monitor::Monitor;
    use crate::ui::screens::{Panel, Screen};
    use crate::ui::theme::{resolve, Accent, Color, Mode};
    use crate::ui::widgets::{Event, Role, Ui};

    /// The browser of the made-up PC.
    const APP: u32 = 1;

    fn pc() -> (Arc<Shared>, Receiver<Job>) {
        let shared = desk(true);
        let (tx, rx) = channel();
        shared.control.set(tx).unwrap();
        (shared, rx)
    }

    fn panel(shared: &Arc<Shared>) -> Box<dyn Screen> {
        crate::ui::details::open(shared, APP).unwrap()
    }

    fn put(shared: &Shared, state: State) {
        lock(&shared.rules).apps.insert(APP, state);
        shared.rules_gen.fetch_add(1, Release);
    }

    fn drawn(p: &mut Box<dyn Screen>) -> Ui {
        let mut g = Gfx::offscreen(500, 1600, 96.0).unwrap();
        let mut ui = Ui::default();
        let t = resolve(Mode::Light, Accent::Teal);
        g.begin(t.panel);
        ui.begin();
        p.draw(&mut g, &mut ui, rect(16.0, 60.0, 468.0, 1500.0), &t);
        assert!(!g.end());
        ui
    }

    /// The texts and [buttons] of the card, from its heading on.
    fn said(p: &mut Box<dyn Screen>) -> Vec<String> {
        let ui = drawn(p);
        let heads = ["New rule", "Automatic rule"];
        let all = ui.widgets.iter();
        let from = all.skip_while(|w| !heads.contains(&w.name.as_str()));
        let to = from.take_while(|w| !w.name.starts_with("Processes") && w.id != KILL);
        let name = |w: &crate::ui::widgets::Widget| match (w.role, w.enabled) {
            (Role::Button, true) => format!("[{}]", w.name),
            (Role::Button, false) => format!("[{}: off]", w.name),
            _ => w.name.clone(),
        };
        to.map(name).collect()
    }

    fn sent(rx: &Receiver<Job>) -> Option<(u64, Job)> {
        rx.try_iter().find_map(|j| match j {
            Job::Asked(id, job) if matches!(*job, Job::Auto(..)) => Some((id, *job)),
            _ => None,
        })
    }

    fn press(p: &mut Box<dyn Screen>, a: u32) -> Vec<Cmd> {
        drawn(p);
        assert!(p.on_event(&Event::Action(a)));
        p.commands()
    }

    /// The places of the lines with a check mark.
    fn checked(menu: &Menu) -> Vec<usize> {
        let all = menu.items.iter().enumerate();
        let on = all.filter(|(_, item)| **item == (*item).clone().checked(true));
        on.map(|(i, _)| i).collect()
    }

    /// Chooses the line that begins with `text` in the menu of `owner`.
    fn choose(p: &mut Box<dyn Screen>, owner: u32, text: &str) {
        let [Cmd::Menu(menu)] = &press(p, owner)[..] else {
            panic!("no menu");
        };
        assert!(menu.owner == owner && menu.anchor.w > 0.0);
        assert_eq!(checked(menu).len(), 1);
        let mut g = Gfx::offscreen(800, 600, 96.0).unwrap();
        let mut ui = Ui::default();
        g.begin(Color(0));
        menu.draw(
            &mut g,
            &mut ui,
            (800.0, 600.0),
            &resolve(Mode::Light, Accent::Teal),
        );
        g.end();
        let line = ui.widgets.iter().find(|w| w.name.starts_with(text));
        p.on_event(&Event::Action(line.expect(text).action));
    }

    #[test]
    fn a_rule_is_only_made_when_it_is_set() {
        let (shared, rx) = pc();
        let mut p = panel(&shared);
        assert_eq!(said(&mut p), [""; 0], "nothing without being asked for");
        // From the menu of the panel that is open already.
        let mut flow = Flow::new(&shared);
        flow.act(APP, Verb::Rule(false));
        assert_eq!(flow.commands(), [Cmd::Open(Panel::App(APP))]);
        let all = said(&mut p);
        let sentence = [
            "New rule",
            "[What is watched: CPU]",
            "[Limit: over 25%]",
            "[For how long: for 10 minutes]",
            "[What happens: tell me]",
        ];
        assert_eq!(all[..5], sentence);
        assert_eq!(all[6..8], ["[Set rule]", "[Cancel the new rule]"]);
        press(&mut p, CANCEL);
        assert!(said(&mut p).is_empty());

        // Or in one that opens now.
        flow.act(APP, Verb::Rule(false));
        let mut p = panel(&shared);
        choose(&mut p, OF, "Memory");
        choose(&mut p, LIMIT, "Over 8 GB");
        choose(&mut p, TIME, "For 1 hour");
        choose(&mut p, THEN, "Lower");
        assert_eq!(sent(&rx), None, "not before it is set");
        press(&mut p, SET);
        let rule = Auto {
            of: Of::Memory,
            limit: 8 << 10,
            minutes: 60,
            then: Then::Lower,
        };
        let (id, job) = sent(&rx).unwrap();
        assert_eq!(job, Job::Auto(APP, Some(rule)));
        assert!(said(&mut p).contains(&"[Set rule: off]".into()));
        // Refused: the sentence stays and says why.
        let failed = vec![(0, Guard::Core.to_string())];
        let report = Report {
            failed,
            ..Report::default()
        };
        assert!(p.on_reply(id, Reply::Action(report)));
        let why = "The rule was not changed. This is a core part of Windows.";
        assert_eq!(said(&mut p)[8], why);
        press(&mut p, SET);
        let (id, _) = sent(&rx).unwrap();
        let auto = Some(rule);
        put(
            &shared,
            State {
                auto,
                ..State::default()
            },
        );
        assert!(p.on_reply(id, Reply::Action(Report::default())));
        p.on_event(&Event::QueryDone);
        let all = said(&mut p);
        assert_eq!(all[0], "Automatic rule");
        assert!(
            all.iter().any(|t| t.starts_with("Watching, now ")),
            "{all:?}"
        );
        assert!(!all.iter().any(|t| t.contains("Set rule")));

        // A rule that is there changes with each choice.
        choose(&mut p, THEN, "Tell me");
        let then = Then::Tell;
        let job = sent(&rx).unwrap().1;
        assert_eq!(job, Job::Auto(APP, Some(Auto { then, ..rule })));
        choose(&mut p, THEN, "Lower");
        assert_eq!(sent(&rx), None, "it has that");
        press(&mut p, REMOVE);
        assert_eq!(sent(&rx).unwrap().1, Job::Auto(APP, None));
        let events = Cmd::Filter(Page::Events, APP);
        assert_eq!(press(&mut p, EVENTS), [events]);
    }

    #[test]
    fn it_says_what_it_does_now() {
        let (shared, _rx) = pc();
        let mut p = panel(&shared);
        let auto = Some(Auto {
            then: Then::Lower,
            ..FIRST
        });
        let state = State {
            auto,
            ..State::default()
        };
        let status = |p: &mut Box<dyn Screen>, state: State| {
            put(&shared, state);
            p.on_event(&Event::Tick);
            let all = said(p);
            let at = all.iter().position(|t| t == "[Events of this app]");
            all[at.unwrap() - 1].clone()
        };
        assert!(status(&mut p, state.clone()).starts_with("Watching, now "));
        let since = unix_now() - 60;
        let acts = State {
            acting: Some(Acting { since, value: 3100 }),
            ..state.clone()
        };
        let text = status(&mut p, acts);
        assert!(
            text.starts_with("Acting since ") && text.ends_with(", when it used 31%"),
            "{text}"
        );
        shared.paused.store(true, Relaxed);
        assert_eq!(
            status(&mut p, state.clone()),
            "Rests while recording is paused"
        );
        shared.paused.store(false, Relaxed);
        lock(&shared.live).unknown.net = true;
        let of = Of::Network;
        let net = State {
            auto: Some(Auto { of, ..FIRST }),
            ..state.clone()
        };
        assert_eq!(status(&mut p, net), "Watching, now not known");
        lock(&shared.live).procs.retain(|_, app| *app != APP);
        assert_eq!(status(&mut p, state), "Waits until the app runs");
    }

    #[test]
    fn the_ids_of_the_card_are_its_own() {
        const { assert!(PICKS + 4 * STEP < OF + CARD_ID_STEP && OF > CARD_IDS) };
        for rule in KINDS.map(|of| Auto {
            of,
            limit: limits(of)[1],
            ..FIRST
        }) {
            for owner in [OF, LIMIT, TIME, THEN] {
                let menu = Card::menu(owner, Rect::default(), rule);
                assert!(Card::picked(owner, menu.items.len(), rule).is_none());
                let same = |i: &usize| Card::picked(owner, *i, rule) == Some(rule);
                let all = 0..menu.items.len();
                assert_eq!(all.clone().filter(same).collect::<Vec<_>>(), checked(&menu));
                for i in all {
                    let picked = Card::picked(owner, i, rule).unwrap();
                    assert_eq!(Auto::unpack(picked.pack()), Some(picked));
                }
            }
        }
    }

    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn rules_visual() {
        let mut all = themes().to_vec();
        all.push(("contrast", apps::tests::contrast()));
        for (theme, t) in all {
            let (shared, _rx) = pc();
            let mut m = Monitor::new(shared.clone());
            m.on_event(&Event::QueryDone);
            let mut shot = |name: &str, p: &mut Box<dyn Screen>, size, zoom, front: Front| {
                p.on_event(&Event::Tick);
                let name = format!("rules-{name}-{theme}");
                frame_with(&name, Page::Monitor, &mut m, Some(p), size, zoom, &t, front);
            };
            let mut flow = Flow::new(&shared);
            let more = rect(700.0, 144.0, 100.0, 52.0);
            let menu = flow.menu(APP, 0x4000_0004, more);
            let front = Front {
                menu,
                ..Front::default()
            };
            shot("menu", &mut panel(&shared), DEFAULT, 100, front);
            add_rule(APP);
            let mut p = panel(&shared);
            shot("new", &mut p, DEFAULT, 100, Front::default());
            shot("new-small", &mut p, SMALLEST, 150, Front::default());
            let state = State {
                auto: Some(Auto {
                    then: Then::Lower,
                    ..FIRST
                }),
                acting: Some(Acting {
                    since: unix_now() - 1800,
                    value: 3100,
                }),
                prio: Some(Prio::High),
                ..State::default()
            };
            put(&shared, state.clone());
            let mut p = panel(&shared);
            shot("acts", &mut p, DEFAULT, 100, Front::default());
            let both = State {
                efficiency: true,
                acting: None,
                auto: Some(Auto {
                    of: Of::Network,
                    limit: 50 << 10,
                    minutes: 60,
                    then: Then::Efficiency,
                }),
                ..state
            };
            put(&shared, both);
            shot("both", &mut p, DEFAULT, 100, Front::default());
            shot("both-small", &mut p, SMALLEST, 150, Front::default());
        }
    }
}
