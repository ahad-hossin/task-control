//! Side panel with one event. E7.
//!
//! Widget IDs and actions from `0x5000_0000`, requests with owner 5: see `screens.rs`.
//!
//! It marks what it shows as read, also when it was opened from the graph.

use std::mem::take;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;

use crate::events::store;
use crate::events::{self, Kind, Stored};
use crate::facts::Sign;
use crate::model::Measure;
use crate::recorder::{lock, Reply, Shared};
use crate::ui::events::{subject, Clock, Subject};
use crate::ui::fmt;
use crate::ui::gfx::{Align, Font, Gfx, Rect};
use crate::ui::kit::{self, font, rect, Look};
use crate::ui::parts::{self, NAME, SMALL, TEXT};
use crate::ui::screens::{self, Cmd, Page, Panel, Screen, Title, TitleIcon};
use crate::ui::theme::Theme;
use crate::ui::widgets::{Event, Role, Ui, Widget};

pub fn open(shared: &Arc<Shared>, event: i64) -> Option<Box<dyn Screen>> {
    Some(Box::new(EventPanel {
        shared: shared.clone(),
        id: event,
        state: State::Reading,
        gen: None,
        asked: None,
        hold: false,
        app_opens: false,
        clock: Clock::now(),
        height: 0.0,
        out: Vec::new(),
    }))
}

const OWNER: u8 = 5;
const IDS: u32 = 0x5000_0000;
const WHEN: u32 = IDS + 0x100;
const SAYS: u32 = IDS + 0x101;
const GRAPH: u32 = IDS + 0x102;
const APP_HEAD: u32 = IDS + 0x103;
const APP: u32 = IDS + 0x104;
const FILE: u32 = IDS + 0x105;
const DETAIL_HEAD: u32 = IDS + 0x106;
const ABOUT_HEAD: u32 = IDS + 0x107;
const ABOUT: u32 = IDS + 0x108;
/// One for each line of the details.
const DETAIL: u32 = IDS + 0x1000;

/// Between two sections.
const GAP: f32 = 20.0;

enum State {
    Reading,
    Shown(Stored),
    /// Deleted, or never there.
    Gone,
    Failed,
}

struct EventPanel {
    shared: Arc<Shared>,
    id: i64,
    state: State,
    /// `events_gen` when `state` was asked for.
    gen: Option<u32>,
    asked: Option<(u64, u32)>,
    /// Nothing is asked before the next tick, after a failure.
    hold: bool,
    /// There is a panel for the app.
    app_opens: bool,
    clock: Clock,
    height: f32,
    out: Vec<Cmd>,
}

impl EventPanel {
    fn load(&mut self) {
        let gen = self.shared.events_gen.load(Relaxed);
        // One that is gone stays gone: its ID may be given to another event.
        let done = matches!(self.state, State::Gone) || self.gen == Some(gen);
        if self.hold || self.asked.is_some() || done {
            return;
        }
        let id = self.id;
        let job = Box::new(move |db: &mut crate::db::Db| {
            store::one(db.conn(), id).map(|s| Reply::Events(s.into_iter().collect()))
        });
        self.asked = self.shared.ask_db(OWNER, job).map(|id| (id, gen));
        if self.asked.is_none() {
            self.fail();
        }
    }

    fn fail(&mut self) {
        self.hold = true;
        if !matches!(self.state, State::Shown(_)) {
            self.state = State::Failed;
        }
    }

    /// Text over the whole width, which is a widget too. Returns where it ends.
    fn say(
        g: &mut Gfx,
        ui: &mut Ui,
        id: u32,
        (at, font): (Rect, Font),
        text: &str,
        t: &Theme,
    ) -> f32 {
        let h = g.paragraph(text, (at.x, at.y), at.w, font, Some(t.text));
        ui.add(Widget::new(id, Role::Text, Rect { h, ..at }, text));
        at.y + h
    }

    fn draw_event(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, s: &Stored, t: &Theme) -> f32 {
        let what = subject(&lock(&self.shared.apps), s);
        // What happened comes first and in one sentence, then when.
        let text = sentence(s, &what);
        let at = (rect(r.x, r.y + 12.0, r.w, 0.0), font(16, 500));
        let mut y = Self::say(g, ui, SAYS, at, &text, t) + 4.0;
        let when = when(&self.clock, s);
        let ink = Some(t.text_secondary);
        let h = g.paragraph(&when, (r.x, y), r.w, SMALL, ink);
        ui.add(Widget::new(WHEN, Role::Text, rect(r.x, y, r.w, h), when));
        y += h + 12.0;
        let w = kit::button_width(g, t!("Show on graph"));
        let at = rect(r.x, y, w, 28.0);
        kit::button(g, ui, GRAPH, at, t!("Show on graph"), Look::Plain, true, t);
        y += 28.0 + GAP;

        let head = |g: &mut Gfx, ui: &mut Ui, id: u32, y: f32, text: &str| {
            kit::heading(g, ui, id, rect(r.x, y, r.w, 20.0), text, t);
            y + 28.0
        };
        // What it means is what most people want to know next.
        let at = head(g, ui, ABOUT_HEAD, y, t!("What this means"));
        let place = (rect(r.x, at, r.w, 0.0), TEXT);
        y = Self::say(g, ui, ABOUT, place, s.ev.kind.about(), t) + GAP;

        if let Some((app, path)) = &what.app {
            let names = lock(&self.shared.apps);
            let by = names.meta(*app).map_or(String::new(), |m| match m.sign {
                Sign::None | Sign::Bad => t!("Unsigned").into(),
                _ => m.by().into(),
            });
            drop(names);
            let mut at = head(g, ui, APP_HEAD, y, t!("App"));
            // The ground of the row goes beyond the text.
            let row = rect(r.x, at, r.w, parts::ROW_H);
            if self.app_opens {
                parts::ground(g, ui, APP, row, false, t);
                let icon = rect(row.x + row.w - 16.0, row.y + 11.0, 14.0, 14.0);
                g.icon("alt_arrow_right", icon, t.text_secondary);
            }
            let by_w = g.text_width(&by, SMALL).ceil() + 1.0;
            let by_w = by_w.min(row.w * 0.4);
            let end = row.x + row.w - 28.0;
            let place = rect(end - by_w, row.y, by_w, row.h);
            g.text(&by, place, SMALL, t.text_secondary, Align::Right);
            let room = rect(row.x, row.y, (place.x - 12.0 - row.x).max(0.0), row.h);
            parts::app(g, ui, room, (*app, path, &what.name), (NAME, t.text), t);
            let mut widget = Widget::new(APP, Role::Text, row, what.name.clone());
            widget.value.clone_from(&by);
            if self.app_opens {
                widget.role = Role::Button;
                widget.action = APP;
                widget.name = tf!("Details of {name}", name = what.name);
            }
            ui.add(widget);
            at += row.h + 4.0;
            let h = g.paragraph(path, (r.x, at), r.w, SMALL, Some(t.text_secondary));
            let file = rect(r.x, at, r.w, h);
            ui.add(Widget::new(
                FILE,
                Role::Text,
                file,
                tf!("File: {path}", path = path),
            ));
            y = at + h + GAP;
        }
        if !s.ev.detail.is_empty() {
            y = self.draw_detail(g, ui, rect(r.x, y, r.w, 0.0), &s.ev, t);
        }
        y
    }

    /// The lines of `Event::detail`: label at the left, value beside it. Returns where it ends.
    fn draw_detail(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, ev: &events::Event, t: &Theme) -> f32 {
        let inner = r;
        // Whatever comes before the first ": " is a label, unless it is too long for one.
        // Stored in English: whether a line has a label is decided there.
        let shown: Vec<_> = ev
            .detail
            .lines()
            .map(|l| {
                let labeled = l.split_once(": ");
                let labeled = labeled.is_some_and(|(label, _)| label.chars().count() <= 24);
                (events::line(ev, l), labeled)
            })
            .collect();
        let lines: Vec<_> = shown
            .iter()
            .map(|(l, labeled)| match l.split_once(": ") {
                Some(split) if *labeled => split,
                _ => ("", l.as_ref()),
            })
            .collect();
        let labels = lines.iter().map(|l| g.text_width(l.0, SMALL).ceil() + 1.0);
        let label_w = labels.fold(0.0, f32::max).min(inner.w * 0.45);
        let place = |label: &str| match label {
            "" => (inner.x, inner.w),
            _ => (inner.x + label_w + 16.0, inner.w - label_w - 16.0),
        };
        let heights: Vec<f32> = lines
            .iter()
            .map(|l| g.paragraph(l.1, (0.0, 0.0), place(l.0).1, SMALL, None))
            .collect();
        let at = rect(inner.x, r.y, inner.w, 20.0);
        kit::heading(g, ui, DETAIL_HEAD, at, t!("Details"), t);
        let mut y = r.y + 28.0;
        for (i, ((label, value), h)) in lines.iter().zip(&heights).enumerate() {
            // As high as the first line of the value.
            let at = rect(inner.x, y, label_w, 18.0);
            g.text(label, at, SMALL, t.text_secondary, Align::Left);
            let (x, w) = place(label);
            g.paragraph(value, (x, y), w, SMALL, Some(t.text));
            let name = match *label {
                "" => value.to_string(),
                label => format!("{label}: {value}"),
            };
            let at = rect(inner.x, y, inner.w, *h);
            ui.add(Widget::new(DETAIL + i as u32, Role::Text, at, name));
            y += h + 6.0;
        }
        y + 10.0
    }
}

impl Screen for EventPanel {
    fn draw(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        self.load();
        let end = match &self.state {
            State::Shown(s) => self.draw_event(g, ui, r, s, t),
            other => {
                let state = match other {
                    State::Gone => (t!("This event was deleted."), ""),
                    State::Failed => (
                        t!("This event cannot be read now"),
                        t!("It is tried again by itself."),
                    ),
                    _ => (t!("Reading the event\u{2026}"), ""),
                };
                let at = rect(r.x, r.y, r.w, 160.0);
                parts::say(g, ui, SAYS, at, state, None, t);
                at.y + at.h
            }
        };
        self.height = end - r.y;
    }

    fn on_event(&mut self, ev: &Event) -> bool {
        match *ev {
            Event::Tick => {
                self.hold = false;
                let clock = Clock::now();
                let turned = clock != self.clock;
                self.clock = clock;
                let gen = self.shared.events_gen.load(Relaxed);
                turned || self.gen != Some(gen) && !matches!(self.state, State::Gone)
            }
            Event::Action(action) => {
                let State::Shown(s) = &self.state else {
                    return false;
                };
                match (action, s.app) {
                    (GRAPH, app) => {
                        self.out.push(Cmd::Moment {
                            t: s.ev.t,
                            measure: measure(s),
                        });
                        // Its row is shown also when the list would leave it out.
                        let row = app.map(|app| Cmd::Filter(Page::Monitor, app));
                        self.out.extend(row);
                    }
                    (APP, Some(app)) => self.out.push(Cmd::Open(Panel::App(app))),
                    _ => return false,
                }
                true
            }
            _ => false,
        }
    }

    fn on_reply(&mut self, id: u64, reply: Reply) -> bool {
        let Some((_, gen)) = self.asked.take_if(|a| a.0 == id) else {
            return false;
        };
        let Reply::Events(new) = reply else {
            self.fail();
            return true;
        };
        self.gen = Some(gen);
        // After "Clear all" the IDs start again, and another event can have this one.
        let same = |s: &Stored| match &self.state {
            State::Shown(old) => {
                (old.ev.t, old.ev.kind, &old.ev.key) == (s.ev.t, s.ev.kind, &s.ev.key)
            }
            _ => true,
        };
        self.state = match new.into_iter().next().filter(same) {
            Some(s) => {
                if !s.read {
                    store::mark_read(&self.shared, Some(self.id));
                }
                let panel = s.app.map(Panel::App);
                self.app_opens = panel.is_some_and(|p| screens::panel(&p, &self.shared).is_some());
                State::Shown(s)
            }
            None => State::Gone,
        };
        true
    }

    fn commands(&mut self) -> Vec<Cmd> {
        take(&mut self.out)
    }

    fn title(&self) -> Title {
        match &self.state {
            State::Shown(s) => Title {
                icon: TitleIcon::Icon(s.ev.kind.icon()),
                text: s.ev.kind.title().into(),
            },
            _ => Title {
                icon: TitleIcon::Icon("history"),
                text: t!("Event").into(),
            },
        }
    }

    fn height(&self) -> f32 {
        self.height
    }
}

/// `Today, 14:30:05`, or from when to when.
fn when(clock: &Clock, s: &Stored) -> String {
    let (t, until) = (s.ev.t, s.ev.until);
    let time = |t: i64| fmt::axis_time(t, 0);
    let (day, last) = (clock.day_of(t), clock.day_of(until));
    let mut out = format!("{day}, {}", time(t));
    if until > t {
        let mut to = time(until);
        if last != day {
            to = format!("{last}, {to}");
        }
        out = tf!("{from} to {to}", from = out, to = to);
    }
    if s.ev.n > 1 {
        // The time between is not all use.
        out = format!("{out}, {}", tf!("{n} times", n = s.ev.n));
    } else if until > t {
        out += &format!(" ({})", span(until - t));
    }
    out
}

/// The two largest units.
fn span(secs: i64) -> String {
    let (d, h, m, s) = (secs / 86_400, secs / 3600 % 24, secs / 60 % 60, secs % 60);
    // lang: no
    match (d, h, m) {
        (0, 0, 0) => format!("{s} s"),
        (0, 0, _) if s == 0 || m >= 10 => format!("{m} min"),
        (0, 0, _) => format!("{m} min {s} s"),
        (0, _, _) => format!("{h} h {m} min"),
        _ => format!("{d} d {h} h"),
    }
}

/// What happened, in one sentence.
fn sentence(s: &Stored, what: &Subject) -> String {
    let item = match s.ev.subject.as_str() {
        "" => what.name.as_str(),
        item => item,
    };
    let name = match what.name.as_str() {
        "" => t!("An unknown app"),
        name => name,
    };
    // Of what was added by an app, both are named.
    let with = |text: &str| match &what.app {
        Some(_) if !item.is_empty() && item != what.name => format!("{text}: {item} ({name})."),
        _ if item.is_empty() => format!("{text}."),
        _ => format!("{text}: {item}."),
    };
    match s.ev.kind {
        Kind::NewApp => tf!("{name} ran for the first time.", name = name),
        Kind::AppUpdated => tf!("{name} was updated.", name = name),
        Kind::Camera => tf!("{name} used the camera.", name = name),
        Kind::Mic => tf!("{name} used the microphone.", name = name),
        Kind::Location => tf!("{name} asked for the location of this PC.", name = name),
        Kind::StartupAdded => with(t!("This starts with Windows from now on")),
        Kind::StartupChanged => with(t!("What starts with Windows was changed")),
        Kind::ServiceAdded => with(t!("A service was added")),
        Kind::ServiceRemoved => with(t!("A service was removed")),
        Kind::DriverAdded => with(t!("A driver was added")),
        Kind::DriverRemoved => with(t!("A driver was removed")),
        Kind::Hosts => t!("The hosts file of Windows was changed.").into(),
        Kind::ExtAdded => with(t!("A browser extension was added")),
        Kind::ExtPermissions => with(t!("A browser extension asks for more permissions")),
        Kind::TempHigh => with(t!("A part of this PC got too hot")),
        Kind::TempOk => with(t!("A part of this PC is cool enough again")),
        Kind::Slow if what.name.is_empty() => t!("The PC was almost fully busy.").into(),
        Kind::Slow => tf!(
            "The PC was almost fully busy, most of all with {name}.",
            name = name
        ),
        Kind::Crash => tf!("{name} ended because of an error.", name = name),
        Kind::Hang => tf!("{name} did not react any more and was closed.", name = name),
        Kind::Start => t!("Windows was started.").into(),
        Kind::Shutdown => t!("Windows was shut down or restarted.").into(),
        Kind::Sleep => t!("The PC went to sleep.").into(),
        Kind::Wake => t!("The PC woke up.").into(),
        Kind::Unexpected => t!("Windows ended without shutting down.").into(),
        Kind::DiskHealth => with(t!("A drive reports a problem")),
        Kind::AppRemoved => with(t!("An app was uninstalled")),
        Kind::RuleActed => with(t!("A rule of yours acted")),
        Kind::Stutter => with(t!("The PC was checked for stutter")),
    }
}

/// The graph that tells most about it.
fn measure(s: &Stored) -> Measure {
    let key = s.ev.key.to_lowercase();
    match s.ev.kind {
        Kind::TempHigh | Kind::TempOk => Measure::Temp,
        Kind::DiskHealth => Measure::Disk,
        Kind::Slow if key.starts_with("mem") => Measure::Mem,
        Kind::Slow if key.starts_with("disk") => Measure::Disk,
        _ => Measure::Cpu,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::on_db;
    use crate::ui::events::tests::{contrast, event, noon, picture, sample, Bench};
    use crate::ui::theme::{resolve, Accent, Mode};

    fn bench(name: &str, evs: Vec<crate::events::Event>, id: i64) -> Bench {
        let mut b = Bench::new(name, evs);
        b.screen = open(&b.shared, id).unwrap();
        b
    }

    #[test]
    fn shows_an_event_and_marks_it() {
        let mut e = event(Kind::Slow, noon(), Some(2), "Chatter");
        e.key = "mem".into();
        e.until = e.t + 125;
        e.detail =
            "Highest: 97%\nand: no label: here\nhttps://example.com/ is no label either".into();
        let mut b = bench("panel", vec![e], 1);
        b.frame();
        assert!(b.names(Role::Text)[0].starts_with("Reading"));
        assert_eq!(b.screen.title().text, "Event");
        b.settle();
        let says = b.names(Role::Text);
        for text in [
            "The PC was almost fully busy, most of all with Chatter.",
            r"File: C:\Apps\chat.exe",
            "Highest: 97%",
            "https://example.com/ is no label either",
            Kind::Slow.about(),
        ] {
            assert!(says.iter().any(|s| s == text), "{text}: {says:?}");
        }
        assert!(says[1].contains("12:00:00 to 12:02:05 (2 min 5 s)"));
        assert_eq!(b.screen.title().text, "Slowdown");
        assert!(b.screen.height() > 300.0);
        assert_eq!(crate::events::unread(&b.shared), 0);
        let moment = Cmd::Moment {
            t: noon(),
            measure: Measure::Mem,
        };
        let row = Cmd::Filter(Page::Monitor, 2);
        assert_eq!(b.press("Show on graph"), [moment, row]);
    }

    #[test]
    fn an_event_that_is_cleared_does_not_become_another() {
        let mut b = bench("panel-gone", vec![event(Kind::Hang, 1000, None, "a")], 1);
        b.settle();
        assert_eq!(
            b.names(Role::Text)[0],
            "a did not react any more and was closed."
        );
        store::clear(&b.shared);
        b.put(vec![event(Kind::Crash, 2000, None, "b")]);
        on_db(&b.shared, |_| ()).unwrap();
        for _ in 0..2 {
            b.settle();
            assert_eq!(b.names(Role::Text), ["This event was deleted."]);
        }
        // The new one was not looked at.
        assert_eq!(crate::events::unread(&b.shared), 1);
        let mut b = bench("panel-none", Vec::new(), 7);
        b.settle();
        assert_eq!(b.names(Role::Text), ["This event was deleted."]);
    }

    #[test]
    fn unknown_apps_and_failures() {
        let mut b = bench(
            "panel-app",
            vec![event(Kind::Camera, 1000, Some(99), "")],
            1,
        );
        b.frame();
        let id = 5 << 56; // of another question
        assert!(!b.screen.on_reply(id, Reply::Failed));
        b.settle();
        let says = b.names(Role::Text);
        assert_eq!(says[0], "An unknown app used the camera.");
        assert!(!says.contains(&"App".into()));

        let shared = Shared::new(None);
        let mut b = Bench::new("panel-off", Vec::new());
        b.screen = open(&shared, 1).unwrap();
        b.frame();
        assert!(b.names(Role::Text)[0].starts_with("This event cannot be read"));
    }

    #[test]
    fn every_kind_has_a_sentence() {
        for kind in Kind::ALL {
            for (name, item) in [("", ""), ("", "It"), ("App", "It")] {
                let s = Stored {
                    id: 1,
                    ev: event(kind, 0, None, item),
                    app: None,
                    read: true,
                };
                let what = Subject {
                    name: if name.is_empty() { item } else { name }.into(),
                    by: String::new(),
                    item: false,
                    unsigned: false,
                    app: (!name.is_empty()).then(|| (1, String::new())),
                };
                let text = sentence(&s, &what);
                assert!(text.ends_with('.') && !text.contains(": ."), "{text}");
                assert!(!text.starts_with(' ') && !text.contains("()"), "{text}");
            }
        }
    }

    #[test]
    fn spans() {
        for (secs, text) in [
            (9, "9 s"),
            (60, "1 min"),
            (61, "1 min 1 s"),
            (661, "11 min"),
            (3660, "1 h 1 min"),
            (90_000, "1 d 1 h"),
        ] {
            assert_eq!(span(secs), text);
        }
    }

    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn event_panel_visual() {
        let now = crate::ui::events::unix_now();
        let (default, smallest) = ((853.0, 959.0), (640.0, 600.0));
        let mut page = Bench::new("pic-page", sample(now));
        page.settle();
        let light = resolve(Mode::Light, Accent::Teal);
        let dark = resolve(Mode::Dark, Accent::Teal);
        for (name, t, zoom, size) in [
            ("light", &light, 100, default),
            ("dark", &dark, 150, default),
            ("contrast", &contrast(), 100, default),
            ("small", &light, 100, smallest),
        ] {
            for id in [2, 3, 14] {
                let mut b = bench("pic-panel", sample(now), id);
                b.settle();
                let name = format!("panel-{name}-{id}");
                picture(&name, &mut page, Some(&mut b), size, zoom, t);
            }
        }
    }
}
