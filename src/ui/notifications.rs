//! The page "Alerts": what waits for a decision of the user. T8.
//!
//! Widget IDs and actions from `0xC000_0000`, requests with owner 12: see `screens.rs`.
//!
//! One list for what Task Control finds itself (`alert.rs`) and what the user's AI has flagged
//! (`flag.rs`). Nothing is done but by a button here and, where something can be lost, the
//! question of `actions::Flow` after it.

mod alert;
mod flag;
mod foot;
pub(super) mod part;
mod picture;

use std::mem::take;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use windows::Win32::UI::Input::KeyboardAndMouse::{
    VIRTUAL_KEY, VK_DOWN, VK_END, VK_HOME, VK_NEXT, VK_PRIOR, VK_UP,
};

use crate::ai::{flags, Client, ClientState, Flag, FlagState, Level};
use crate::alerts::{Act, Alert, Quiet};
use crate::apps::clean;
use crate::control::Prio;
use crate::db::Db;
use crate::recorder::{lock, Notice, Reply, Shared};
use crate::ui::actions::Verb;
use crate::ui::ai_panel;
use crate::ui::events::{unix_now, Clock};
use crate::ui::fmt;
use crate::ui::gfx::{Align, Gfx, Rect};
use crate::ui::graph::Pt;
use crate::ui::kit::{self, edge, faded, font, rect, Look};
use crate::ui::parts::{self, INDENT, MARGIN, NAME, SMALL, TEXT};
use crate::ui::screens::{Cmd, Page, Panel, Screen};
use crate::ui::scroll::Scroll;
use crate::ui::theme::Theme;
use crate::ui::widgets::{Event, Role, Ui, Widget};

pub(super) use alert::act_of;
use alert::{engine, On};
use flag::{app_of, look, sort_of, File, Seen, DOS};
pub(super) use foot::NOTIFY;
use part::{draw_level, Card};

pub const READY: bool = true;

pub fn open(shared: &Arc<Shared>) -> Option<Box<dyn Screen>> {
    Some(Box::new(Notifications::new(shared)))
}

const OWNER: u8 = 12;
const IDS: u32 = 0xC000_0000;
const HEAD: u32 = IDS + 0x100;
/// The card or line about the user's AI.
const YOUR_AI: u32 = IDS + 0x101;
const NOTE: u32 = IDS + 0x102;
const BAR: u32 = IDS + 0x103;
const ABOUT_AI: u32 = IDS + 0x104;
const MESSAGE: u32 = IDS + 0x105;
/// Takes back the decision that was just made.
const UNDO: u32 = IDS + 0x106;
const ALL: u32 = IDS + 0x107;
const TRAY: u32 = IDS + 0x108;
const TO_EVENTS: u32 = IDS + 0x109;
/// Plus the group.
const GROUPS: u32 = IDS + 0x110;
/// Four texts.
const WATCH: u32 = IDS + 0x120;
/// The texts of the open entry.
const TEXTS: u32 = IDS + 0x200;
/// 32 for each client: `ALLOW`, `REFUSE`, and from `CLIENT_TEXTS` its texts.
const CLIENTS: u32 = IDS + 0x1_0000;
const ALLOW: u32 = 0;
const REFUSE: u32 = 1;
const SEES: u32 = 2;
const CLIENT_TEXTS: u32 = 8;
/// The buttons of an entry: 16 for each flag, so that a click never reaches another flag.
const BUTTONS: u32 = IDS + 0x100_0000;
const BUTTON_IDS: i64 = 0x10_0000;
/// The row of a flag has this plus its ID.
/// The same for alerts, 32 for each.
const ALERT_BUTTONS: u32 = IDS + 0x200_0000;
const ALERT_ROWS: u32 = IDS + 0x400_0000;
const ALERT_ROW_IDS: i64 = 0x400_0000;
/// The row of a flag has this plus its ID.
const ROWS: u32 = IDS + 0x800_0000;
const ROW_IDS: i64 = 0x800_0000;

const ROW_H: f32 = 44.0;
const PAD: f32 = 16.0;
/// Room at the right in an open entry.
const SIDE: f32 = 8.0;
/// So many of those decided are listed at first.
const FEW: usize = 5;
const NAME_MAX: usize = 200;
const PATH_MAX: usize = 1000;

/// One entry of the page.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Flag(i64),
    Alert(i64),
}

/// What the user decides, here or in the panel "Your AI".
#[derive(Clone, PartialEq, Debug)]
pub(super) enum Choice {
    Flag(i64, FlagState, Option<Verb>),
    Alert(i64, FlagState, Option<Act>),
    Allow(i64),
    Refuse(i64),
    Remove(i64),
}

/// The only way from a click to `ai::decide` and `alerts::decide`.
pub(super) fn decide(shared: &Arc<Shared>, choice: Choice) {
    #[cfg(test)]
    {
        let _ = shared;
        tests::DECIDED.with_borrow_mut(|all| all.push(choice));
    }
    #[cfg(not(test))]
    {
        use crate::ai::decide;
        match choice {
            Choice::Flag(id, state, verb) => decide::flag(shared, id, state, verb),
            Choice::Alert(id, state, act) => engine::decide(shared, id, state, act),
            Choice::Allow(id) => decide::allow(shared, id),
            Choice::Refuse(id) => decide::refuse(shared, id),
            Choice::Remove(id) => decide::remove(shared, id),
        }
    }
}

/// What the strip over another page says, and what it offers beside "Show".
#[derive(Clone, PartialEq, Debug)]
pub(super) struct Strip {
    pub text: String,
    /// The entry it is about.
    pub key: Option<Key>,
    pub act: Option<(&'static str, u32, Verb)>,
}

pub(super) fn strip(notice: &Notice) -> Option<Strip> {
    let (text, key, act) = match notice {
        Notice::Flags(0 | 1) => (t!("Your AI flagged something").into(), None, None),
        Notice::Flags(n) => {
            let text = tf!("{n} flags of your AI wait for you", n = n);
            (text, None, None)
        }
        Notice::AiAsks(name) => {
            let text = tf!(
                "{name} wants to look at this PC",
                name = ai_panel::client_name(name)
            );
            (text, None, None)
        }
        Notice::Alert(new) => {
            let act = new.act.zip(new.app);
            let act = act.and_then(|(act, app)| {
                Some((alert::label(act, new.cause), app, alert::verb(act)?))
            });
            (new.title.clone(), Some(Key::Alert(new.id)), act)
        }
        _ => return None,
    };
    Some(Strip { text, key, act })
}

/// The highest ID of an alert that was told outside the page.
const TOLD: &str = "alerts_told";

/// The title of `a` as a tray notification can show it: a long name of an app gives way, and what
/// happened stays.
fn short_title(a: &Alert) -> String {
    let title = |a: &Alert| clean(&a.title(), NAME_MAX);
    let mut a = a.clone();
    let (mut out, mut name) = (title(&a), a.name.clone());
    while out.encode_utf16().count() > super::BALLOON.0 && name.pop().is_some() {
        a.name = format!("{}\u{2026}", name.trim_end());
        out = title(&a);
    }
    out
}

/// Tells the worst of the alerts that are new since the last time. Runs on the writer thread.
pub(super) fn tell_new(shared: &Shared, db: &mut Db) -> rusqlite::Result<()> {
    let told = db.get_setting(TOLD)?;
    let told = told.and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
    let mut new = engine::list(db.conn())?;
    new.retain(|a| a.id > told && a.state == FlagState::Waiting);
    let Some(last) = new.iter().map(|a| a.id).max() else {
        return Ok(());
    };
    db.set_setting(TOLD, &last.to_string())?;
    // What is over already is no news.
    new.retain(|a| a.live || !alert::passes(a.cause));
    new.sort_by_key(|a| (std::cmp::Reverse(a.level as u8), std::cmp::Reverse(a.last)));
    if let Some(a) = new.first() {
        shared.notify(Notice::Alert(Box::new(crate::recorder::NewAlert {
            id: a.id,
            cause: a.cause,
            title: short_title(a),
            // The tray notification takes as much of it as Windows shows.
            text: clean(&a.why(), 1000),
            app: a.app,
            act: a.acts().first().copied(),
            more: new.len() as u32 - 1,
        })));
    }
    Ok(())
}

/// The worst that waits about `app`: for its details. Runs on the writer thread.
pub(super) fn about_app(db: &mut Db, app: u32) -> rusqlite::Result<Option<(Key, String)>> {
    if cfg!(test) {
        return Ok(None); // the engine of the tests has no database
    }
    let mut all: Vec<Entry> = engine::list(db.conn())?
        .into_iter()
        .map(Entry::Alert)
        .collect();
    all.extend(flags::list(db.conn())?.into_iter().map(Entry::Flag));
    all.retain(|e| e.app() == Some(app) && e.state() == FlagState::Waiting);
    let worst = all.iter().max_by_key(|e| (e.level() as u8, e.time()));
    Ok(worst.map(|e| (e.key(), clean(&e.title(), NAME_MAX))))
}

/// `Today, 14:30`.
fn when(clock: &Clock, t: i64) -> String {
    format!("{}, {}", clock.day_of(t), fmt::axis_time(t, 86_400))
}

#[derive(Clone, PartialEq, Debug)]
enum Entry {
    Flag(Flag),
    Alert(Alert),
}

impl Entry {
    fn key(&self) -> Key {
        match self {
            Entry::Flag(f) => Key::Flag(f.id),
            Entry::Alert(a) => Key::Alert(a.id),
        }
    }

    fn state(&self) -> FlagState {
        match self {
            Entry::Flag(f) => f.state,
            Entry::Alert(a) => a.state,
        }
    }

    fn level(&self) -> Level {
        match self {
            Entry::Flag(f) => f.level,
            Entry::Alert(a) => a.level,
        }
    }

    /// When it was noticed last.
    fn time(&self) -> i64 {
        match self {
            Entry::Flag(f) => f.made,
            Entry::Alert(a) => a.last,
        }
    }

    fn decided(&self) -> Option<i64> {
        match self {
            Entry::Flag(f) => f.decided,
            Entry::Alert(a) => a.decided,
        }
    }

    fn live(&self) -> bool {
        matches!(self, Entry::Alert(a) if a.live)
    }

    /// The app it is about, not one that it only belongs to.
    fn app(&self) -> Option<u32> {
        match self {
            Entry::Flag(f) => app_of(f),
            Entry::Alert(a) => a.app,
        }
    }

    fn path(&self) -> Option<&str> {
        match self {
            Entry::Flag(f) => f.subject.path.as_deref(),
            Entry::Alert(a) => a.path.as_deref(),
        }
    }

    /// What happened, in one line.
    fn title(&self) -> String {
        match self {
            Entry::Flag(f) => tf!("Your AI flagged {name}", name = f.subject.name),
            Entry::Alert(a) => a.title(),
        }
    }

    fn outcome(&self) -> &'static str {
        match self {
            Entry::Flag(f) => flag::outcome(f),
            Entry::Alert(a) => alert::outcome(a),
        }
    }

    fn section(&self) -> Section {
        match self.state() {
            FlagState::Waiting => Section::Waiting,
            FlagState::Later => Section::Later,
            FlagState::Kept | FlagState::Acted => Section::Decided,
        }
    }

    /// As it is stored after `state` was chosen.
    fn set(&mut self, state: FlagState, now: i64) {
        let done = matches!(state, FlagState::Kept | FlagState::Acted).then_some(now);
        match self {
            Entry::Flag(f) => (f.state, f.verb, f.decided) = (state, None, done),
            Entry::Alert(a) => (a.state, a.done, a.decided) = (state, None, done),
        }
    }
}

fn row_id(key: Key) -> u32 {
    match key {
        Key::Flag(id) => ROWS + id.rem_euclid(ROW_IDS) as u32,
        Key::Alert(id) => ALERT_ROWS + id.rem_euclid(ALERT_ROW_IDS) as u32,
    }
}

// --- The page ---

/// What is stored.
#[derive(Clone, Default, PartialEq, Debug)]
struct Stored {
    flags: Vec<Flag>,
    alerts: Vec<Alert>,
    clients: Vec<Client>,
    quiet: Quiet,
}

/// The answer to the request with the same number in `asked`.
enum Got {
    Stored(u64, Stored),
    Seen(u64, Seen),
    /// Of the alert with this ID.
    Picture(u64, i64, Vec<Pt>),
}

/// `flags_gen` and `alerts_gen`.
type Gens = (u32, u32);

/// What a request was for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ask {
    /// With the numbers at that time.
    Stored(Gens),
    Look,
    Picture,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Section {
    Waiting,
    Later,
    Decided,
}

/// What stands on the page, from top to bottom.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Item {
    /// Nothing waits.
    Well,
    Watch,
    Heading(Section, usize),
    /// Place in `clients`.
    Client(usize),
    /// Place in `all`.
    Entry(usize),
    /// Shows all of those decided, or only the latest.
    More(usize),
    Foot,
}

struct Placed {
    item: Item,
    top: f32,
    /// Of the row alone, without `card`.
    row_h: f32,
    /// What stands below the row, or all of a client.
    card: Card,
    h: f32,
}

struct Notifications {
    shared: Arc<Shared>,
    all: Vec<Entry>,
    /// Those that wait for a yes.
    clients: Vec<Client>,
    /// Every client.
    ais: Vec<Client>,
    quiet: Quiet,
    /// What the entries belong to.
    loaded: Option<Gens>,
    /// Request ID, our own number for it, and what it is.
    asked: Vec<(u64, u64, Ask)>,
    turn: u64,
    failed: bool,
    /// Nothing is asked before the next tick, after a failure.
    hold: bool,
    /// There is something newer than `loaded` says.
    stale: bool,
    /// Nobody has looked at the page meanwhile, so it may be put in order.
    fresh: bool,
    from: Receiver<Got>,
    to: Sender<Got>,
    /// The entry that shows everything, and what a look at its file has found.
    open: Option<Key>,
    /// The entry to open once it is known.
    wanted: Option<Key>,
    seen: Option<Seen>,
    /// The values of the open alert, with its ID.
    pts: Option<(i64, Vec<Pt>)>,
    /// What to do with the open entry once its file has been read again.
    acting: Option<Verb>,
    /// The one that was just decided. It keeps its place in this group and says what became of
    /// it, until the user goes on.
    settled: Option<(Key, Section)>,
    /// The client the user has allowed, as it was on the screen.
    allowing: Option<Client>,
    /// The copy button that was used, and for how many ticks it says so.
    copied: Option<(u32, u8)>,
    /// Every one of those decided is listed.
    every: bool,
    message: String,
    /// Ticks since the page was last drawn.
    unseen: u32,
    scroll: Scroll,
    view: Rect,
    focus: Option<u32>,
    grab: Option<u32>,
    /// The widget to scroll to.
    reveal: Option<u32>,
    clock: Clock,
    out: Vec<Cmd>,
}

impl Notifications {
    fn new(shared: &Arc<Shared>) -> Notifications {
        let (to, from) = channel();
        Notifications {
            shared: shared.clone(),
            all: Vec::new(),
            clients: Vec::new(),
            ais: Vec::new(),
            quiet: Quiet::default(),
            loaded: None,
            asked: Vec::new(),
            turn: 0,
            stale: false,
            fresh: true,
            failed: false,
            hold: false,
            from,
            to,
            open: None,
            wanted: None,
            seen: None,
            pts: None,
            acting: None,
            settled: None,
            allowing: None,
            copied: None,
            every: false,
            message: String::new(),
            unseen: 0,
            scroll: Scroll::default(),
            view: Rect::default(),
            focus: None,
            grab: None,
            reveal: None,
            clock: Clock::now(),
            out: Vec::new(),
        }
    }

    // --- Data ---

    fn gens(&self) -> Gens {
        let s = &self.shared;
        (s.flags_gen.load(Relaxed), s.alerts_gen.load(Relaxed))
    }

    fn load(&mut self) {
        let gens = self.gens();
        let asking = self.asked.iter().any(|a| matches!(a.2, Ask::Stored(_)));
        if self.hold || asking || self.loaded == Some(gens) && !self.stale {
            return;
        }
        self.stale = false;
        self.ask(Ask::Stored(gens), |to, turn, db| {
            let stored = Stored {
                flags: flags::list(db.conn())?,
                alerts: engine::list(db.conn())?,
                clients: crate::ai::clients::list(db.conn())?,
                quiet: engine::quiet(db.conn())?,
            };
            let _ = to.send(Got::Stored(turn, stored));
            Ok(())
        });
    }

    /// Has the writer thread run `read`, which sends what it finds.
    fn ask(
        &mut self,
        what: Ask,
        read: impl FnOnce(Sender<Got>, u64, &mut Db) -> rusqlite::Result<()> + Send + 'static,
    ) {
        self.turn += 1;
        let turn = self.turn;
        let id = if cfg!(test) {
            // The tests answer themselves.
            Some(Shared::new_id(OWNER))
        } else {
            let to = self.to.clone();
            let job = Box::new(move |db: &mut Db| read(to, turn, db).map(|()| Reply::Done));
            self.shared.ask_db(OWNER, job)
        };
        match (id, what) {
            (Some(id), _) => self.asked.push((id, turn, what)),
            (None, Ask::Stored(_)) => (self.failed, self.hold) = (true, true),
            (None, _) => {}
        }
    }

    /// What was sent to the writer just now is in the answer to the next question.
    fn load_again(&mut self) {
        self.asked.retain(|a| !matches!(a.2, Ask::Stored(_)));
        self.stale = true;
        self.load();
    }

    fn take_stored(&mut self, new: Stored) {
        let looks = !take(&mut self.fresh) && self.unseen <= 1;
        // Nothing moves while somebody looks: what waits keeps its place, and new ones follow.
        let old: Vec<Entry> = take(&mut self.all);
        let asks = |c: &&Client| c.state == ClientState::Asked;
        self.clients = new.clients.iter().filter(asks).cloned().collect();
        self.ais = new.clients;
        self.quiet = new.quiet;
        let alerts = new.alerts.into_iter().map(Entry::Alert);
        self.all = new
            .flags
            .into_iter()
            .map(Entry::Flag)
            .chain(alerts)
            .collect();
        for e in &mut self.all {
            let Entry::Flag(f) = e else { continue };
            f.reason = clean(&f.reason, 600);
            f.evidence = f.evidence.iter().map(|s| clean(s, 200)).collect();
            f.evidence.retain(|s| !s.is_empty());
            f.subject.name = clean(&f.subject.name, NAME_MAX);
            if f.subject.name.is_empty() {
                f.subject.name = t!("something without a name").into();
            }
        }
        if looks {
            // What was done through `Flow` is known only now.
            for e in &self.all {
                let was = old.iter().find(|o| o.key() == e.key()).map(Entry::section);
                let Some(was) = was.filter(|w| *w < e.section()) else {
                    continue;
                };
                if self.open == Some(e.key()) {
                    self.settled = Some((e.key(), was));
                }
            }
        } else {
            self.settled = None;
        }
        let known = |k: Key| self.all.iter().any(|e| e.key() == k);
        self.settled = self.settled.filter(|s| known(s.0));
        let old: Vec<Key> = match looks {
            true => old.iter().map(Entry::key).collect(),
            false => Vec::new(),
        };
        self.arrange(&old);
        let gone = |k: Key| {
            let settled = self.settled.is_some_and(|s| s.0 == k);
            self.entry(k).is_none() || settled
        };
        if self.open.is_some_and(gone) {
            if self.settled.map(|s| s.0) == self.open {
                self.grab = self.open.map(|k| self.neighbor(k));
            }
            self.show(None);
        }
        if let Some(key) = self.wanted.take().filter(|k| self.entry(*k).is_some()) {
            self.show(Some(key));
            self.reveal = Some(row_id(key));
        } else if self.open.is_none() && old.is_empty() {
            self.show_first();
        } else if self.opened().is_some_and(Entry::live) {
            self.ask_picture();
        }
        if let Some(shown) = self.allowing.take() {
            match self.clients.iter().find(|c| c.id == shown.id) {
                Some(now) if same_caller(now, &shown) => self.choose(Choice::Allow(shown.id)),
                _ => {
                    self.message = t!(
                        "Another program has come with this key meanwhile, so nothing was allowed. \
                         Look at it again."
                    )
                    .into();
                }
            }
        }
    }

    /// The group an entry stands in. One that was just decided stays where it was.
    fn group_of(&self, e: &Entry) -> Section {
        let settled = self.settled.filter(|s| s.0 == e.key());
        settled.map_or(e.section(), |s| s.1)
    }

    /// Puts the entries in order; `old` are those that keep their place.
    fn arrange(&mut self, old: &[Key]) {
        let mut all = take(&mut self.all);
        all.sort_by_cached_key(|e| {
            let place = old.iter().position(|k| *k == e.key());
            let group = self.group_of(e);
            let settled = self.settled.is_some_and(|s| s.0 == e.key());
            let time = -e.decided().unwrap_or(e.time());
            match group {
                // The worst first, of those what goes on now, and then the newest.
                Section::Waiting => (
                    group,
                    place.unwrap_or(old.len()),
                    9 - e.level() as i64,
                    !e.live(),
                    -e.time(),
                ),
                _ if settled => (group, place.unwrap_or(0), 0, false, time),
                _ => (group, usize::MAX, 0, false, time),
            }
        });
        self.all = all;
    }

    fn entry(&self, key: Key) -> Option<&Entry> {
        self.all.iter().find(|e| e.key() == key)
    }

    fn opened(&self) -> Option<&Entry> {
        self.open.and_then(|k| self.entry(k))
    }

    fn show(&mut self, key: Option<Key>) {
        if self.open == key {
            return;
        }
        (self.open, self.seen, self.acting) = (key, None, None);
        self.asked.retain(|a| matches!(a.2, Ask::Stored(_)));
        if key.is_some() {
            // The user goes on.
            self.settled = None;
            let keys: Vec<Key> = self.all.iter().map(Entry::key).collect();
            self.arrange(&keys);
        }
        match self.opened() {
            Some(Entry::Flag(f)) if f.subject.path.is_some() => self.look(),
            Some(Entry::Alert(_)) => self.ask_picture(),
            _ => {}
        }
    }

    fn show_first(&mut self) {
        let waits = self.all.first().filter(|e| e.section() == Section::Waiting);
        // What asks to be let in comes first.
        if let Some(key) = waits.map(Entry::key).filter(|_| self.clients.is_empty()) {
            self.show(Some(key));
        }
    }

    /// Reads the file of the open entry.
    fn look(&mut self) {
        let Some(Entry::Flag(flag)) = self.opened().cloned() else {
            return;
        };
        let id = Shared::new_id(OWNER);
        self.turn += 1;
        let turn = self.turn;
        self.asked.retain(|a| a.2 != Ask::Look);
        self.asked.push((id, turn, Ask::Look));
        if cfg!(test) {
            return;
        }
        let to = self.to.clone();
        self.shared.work(id, move || {
            let _ = to.send(Got::Seen(turn, look(&flag)));
            Reply::Done
        });
    }

    /// Reads the values of the open alert, if it has a picture.
    fn ask_picture(&mut self) {
        let Some(Entry::Alert(a)) = self.opened().cloned() else {
            return;
        };
        if picture::measure(a.cause).is_none() || self.asked.iter().any(|q| q.2 == Ask::Picture) {
            return;
        }
        let devices = lock(&self.shared.live).details.devices.clone();
        self.ask(Ask::Picture, move |to, turn, db| {
            let pts = picture::read(db, &a, unix_now(), &devices)?;
            let _ = to.send(Got::Picture(turn, a.id, pts));
            Ok(())
        });
    }

    fn take_seen(&mut self, seen: Seen) {
        let key = Key::Flag(seen.flag);
        if self.open != Some(key) {
            return;
        }
        let changed = seen.file == File::Changed;
        self.seen = Some(seen);
        let app = self.opened().and_then(Entry::app);
        if let (Some(app), Some(verb)) = (app, self.acting.take()) {
            self.out.push(Cmd::ActFor {
                key,
                app,
                verb,
                changed,
            });
        }
    }

    // --- Actions ---

    fn choose(&mut self, choice: Choice) {
        decide(&self.shared, choice.clone());
        match choice {
            Choice::Flag(id, state, _) => self.settle(Key::Flag(id), state),
            Choice::Alert(id, state, _) => self.settle(Key::Alert(id), state),
            Choice::Allow(id) | Choice::Refuse(id) | Choice::Remove(id) => {
                self.clients.retain(|c| c.id != id);
                self.grab = Some(self.all.first().map_or(YOUR_AI, |e| row_id(e.key())));
            }
        }
        self.load_again();
    }

    /// Shows a decision as it will be stored.
    fn settle(&mut self, key: Key, state: FlagState) {
        let Some(at) = self.all.iter().position(|e| e.key() == key) else {
            return;
        };
        let was = self.group_of(&self.all[at]);
        self.all[at].set(state, unix_now());
        let keys: Vec<Key> = self.all.iter().map(Entry::key).collect();
        if state == FlagState::Waiting {
            self.settled = None;
            self.arrange(&keys);
            self.show(Some(key));
            (self.grab, self.reveal) = (Some(row_id(key)), Some(row_id(key)));
        } else {
            self.settled = Some((key, was));
            self.arrange(&keys);
            self.show(None);
            self.grab = Some(self.neighbor(key));
        }
    }

    /// What gets the focus when the entry `key` is decided.
    fn neighbor(&self, key: Key) -> u32 {
        let waits = |e: &&Entry| e.section() == Section::Waiting && e.key() != key;
        let at = self.all.iter().position(|e| e.key() == key).unwrap_or(0);
        let after = self.all[at.min(self.all.len())..].iter().find(waits);
        let next = after.or_else(|| self.all.iter().find(waits));
        let undo = self.entry(key).is_some_and(|e| self.can_undo(e));
        let none = if undo { UNDO } else { YOUR_AI };
        next.map_or(none, |e| row_id(e.key()))
    }

    fn take_back(&mut self) {
        let settled = self.settled.and_then(|s| self.entry(s.0)).cloned();
        match settled {
            Some(Entry::Alert(a)) => self.press_alert(On::Undo, &a),
            Some(Entry::Flag(f)) => match (self.flag_undo(&f), app_of(&f)) {
                (Some(verb), Some(app)) => self.out.push(Cmd::ActFor {
                    key: Key::Flag(f.id),
                    app,
                    verb,
                    changed: false,
                }),
                _ => self.choose(Choice::Flag(f.id, FlagState::Waiting, None)),
            },
            None => {}
        }
    }

    fn act(&mut self, action: u32) -> bool {
        self.message.clear();
        match action {
            YOUR_AI => self.out.push(Cmd::Open(Panel::Ai)),
            TO_EVENTS => self.out.push(Cmd::Go(Page::Events)),
            TRAY => self.switch_notify(),
            UNDO => self.take_back(),
            ALL => {
                self.every = !self.every;
                self.grab = Some(ALL);
            }
            ALERT_ROWS.. => {
                let row = self
                    .all
                    .iter()
                    .map(Entry::key)
                    .find(|k| row_id(*k) == action);
                let Some(key) = row else {
                    return false;
                };
                let key = (self.open != Some(key)).then_some(key);
                self.show(key);
                self.reveal = Some(action);
            }
            ALERT_BUTTONS.. => {
                let on = alert::on_of(action);
                let mine = |a: &Alert| on.is_some_and(|on| alert::button_id(a.id, on) == action);
                match (on, self.opened().cloned()) {
                    (Some(on), Some(Entry::Alert(a))) if mine(&a) => self.press_alert(on, &a),
                    _ => return false,
                }
            }
            BUTTONS.. => {
                let what = DOS.get((action % 16) as usize).copied();
                let mine = |f: &Flag| what.is_some_and(|w| flag::button_id(f.id, w) == action);
                match (what, self.opened().cloned()) {
                    (Some(what), Some(Entry::Flag(f))) if mine(&f) => {
                        self.press_flag(what, &f, action);
                    }
                    _ => return false,
                }
            }
            CLIENTS.. => {
                let n = action - CLIENTS;
                let asks = self
                    .clients
                    .iter()
                    .find(|c| client_id(c.id, n % 32) == action);
                let Some(client) = asks.cloned() else {
                    return false;
                };
                match n % 32 {
                    // Only for the program that was on the screen: another may have come since.
                    ALLOW => {
                        self.allowing = Some(client);
                        self.load_again();
                    }
                    REFUSE => self.choose(Choice::Refuse(client.id)),
                    SEES => self.out.push(Cmd::Open(Panel::Ai)),
                    _ => return false,
                }
            }
            _ => return false,
        }
        true
    }
    // --- Layout ---

    fn items(&self) -> Vec<Item> {
        let mut out = Vec::new();
        let of = |section| {
            let mine = move |i: &usize| self.group_of(&self.all[*i]) == section;
            (0..self.all.len()).filter(mine).map(Item::Entry)
        };
        let calm = self.waiting() == 0;
        if calm {
            out.push(Item::Well);
        }
        out.extend((0..self.clients.len()).map(Item::Client));
        out.extend(of(Section::Waiting));
        for section in [Section::Later, Section::Decided] {
            if section == Section::Decided && calm {
                out.push(Item::Watch);
            }
            let all: Vec<Item> = of(section).collect();
            if all.is_empty() {
                continue;
            }
            out.push(Item::Heading(section, all.len()));
            let few = section == Section::Decided && !self.every && all.len() > FEW + 1;
            let n = if few { FEW } else { all.len() };
            out.extend(&all[..n]);
            if section == Section::Decided && all.len() > FEW + 1 {
                out.push(Item::More(all.len()));
            }
        }
        out.push(Item::Foot);
        out
    }

    /// How many wait for the user.
    fn waiting(&self) -> usize {
        let waits = |e: &&Entry| e.section() == Section::Waiting;
        self.all.iter().filter(waits).count() + self.clients.len()
    }

    /// Where everything stands for the width `w`, and how high all of it is.
    fn layout(&self, g: &mut Gfx, w: f32, t: &Theme) -> (Vec<Placed>, f32) {
        let mut top = 0.0;
        let mut out: Vec<Placed> = Vec::new();
        let whole = rect(0.0, 0.0, w, 0.0);
        for item in self.items() {
            let mut parts = Vec::new();
            let row_h = match item {
                Item::Well => self.well(g, None, whole, t),
                Item::Watch => self.watch(g, None, whole, t),
                Item::Foot => {
                    // At the foot of the page, unless that is further down.
                    let h = self.foot(g, None, whole, t);
                    top = f32::max(top, self.view.h - h - PAD);
                    h
                }
                Item::Heading(..) => {
                    top += if top > 0.0 { 12.0 } else { 0.0 };
                    parts::ROW_H
                }
                Item::More(_) => parts::ROW_H,
                Item::Client(i) => {
                    parts = self.client_card(&self.clients[i]);
                    ROW_H
                }
                Item::Entry(i) => {
                    let e = &self.all[i];
                    if self.open == Some(e.key()) {
                        parts = match e {
                            Entry::Flag(f) => self.flag_card(f),
                            Entry::Alert(a) => self.alert_card(a),
                        };
                    }
                    ROW_H
                }
            };
            let mut h = row_h;
            let mut card = Vec::new();
            for part in parts {
                let high = part.draw(g, None, 0, rect(0.0, 0.0, w - INDENT - SIDE, 0.0), t);
                h += part.gap() + high;
                card.push((part, high));
            }
            if !card.is_empty() {
                h += PAD + 4.0;
            }
            out.push(Placed {
                item,
                top,
                row_h,
                card,
                h,
            });
            top += h;
        }
        (out, top + PAD)
    }

    /// Top and bottom of the widget `id`.
    fn place_of(&self, all: &[Placed], id: u32) -> Option<(f32, f32)> {
        for p in all {
            let whole = Some((p.top, p.top + p.h));
            match p.item {
                Item::Entry(i) if row_id(self.all[i].key()) == id => return whole,
                Item::Entry(i) if id == UNDO => {
                    if self.settled.is_some_and(|s| s.0 == self.all[i].key()) {
                        return whole;
                    }
                }
                Item::Foot if [YOUR_AI, TRAY].contains(&id) => return whole,
                Item::More(_) if id == ALL => return whole,
                Item::Watch if id == TO_EVENTS => return whole,
                _ => {}
            }
            let mut y = p.top + p.row_h;
            for (part, h) in &p.card {
                y += part.gap();
                if part.has(id) {
                    return Some((y - 8.0, y + h + 8.0));
                }
                y += h;
            }
        }
        None
    }

    // --- Drawing ---

    /// What stays in place while the rest scrolls.
    fn draw_head(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let text = match self.waiting() {
            // Said by the page itself.
            0 => String::new(),
            n => tn!(
                n,
                "One thing waits for your decision",
                "{n} things wait for your decision"
            ),
        };
        let mut y = r.y;
        if !text.is_empty() {
            let line = rect(r.x, r.y, r.w, parts::SEARCH_H);
            g.text(&text, line, font(16, 600), t.text, Align::Left);
            ui.add(Widget::new(HEAD, Role::Text, line, text));
            y += parts::SEARCH_H + 4.0;
        }
        if !self.message.is_empty() {
            let h = g.paragraph(&self.message, (r.x, y + 4.0), r.w, NAME, Some(t.text));
            let at = rect(r.x, y + 4.0, r.w, h);
            ui.add(Widget::new(MESSAGE, Role::Text, at, self.message.clone()));
            y += h + 12.0;
        }
        y
    }

    /// The row of an entry that was just decided: what became of it, and the way back.
    fn draw_settled(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, e: &Entry, t: &Theme) {
        let words = match e {
            Entry::Alert(a) => alert::settled(a),
            Entry::Flag(f) if f.state == FlagState::Later => t!("Put aside"),
            Entry::Flag(_) => e.outcome(),
        };
        let mut end = r.x + r.w;
        if self.can_undo(e) {
            let undo = t!("Undo");
            let w = kit::button_width(g, undo);
            let at = rect(end - w, r.y + 8.0, w, 28.0);
            kit::button(g, ui, UNDO, at, undo, Look::Plain, true, t);
            if let Some(w) = ui.widgets.last_mut() {
                w.name = format!("{undo}: {}, {words}", e.title());
            }
            end -= w + 12.0;
        }
        let w = g.text_width(words, NAME).ceil() + 1.0;
        g.text(
            words,
            rect(end - w, r.y, w, r.h),
            NAME,
            t.text,
            Align::Right,
        );
        end -= w + 12.0;
        let mid = parts::snap(g, r.y + r.h / 2.0 - 9.0);
        g.icon("check", rect(r.x - 1.0, mid, 18.0, 18.0), t.accent);
        let title = e.title();
        let line = rect(r.x + INDENT, r.y, (end - r.x - INDENT).max(0.0), r.h);
        g.text(&title, line, TEXT, t.text_secondary, Align::Left);
        let at = rect(r.x, r.y, end + 12.0 + w - r.x, r.h);
        ui.add(Widget::new(
            row_id(e.key()),
            Role::Text,
            at,
            format!("{title}: {words}"),
        ));
    }

    fn draw_entry(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, e: &Entry, t: &Theme) {
        if self.settled.is_some_and(|s| s.0 == e.key()) {
            return self.draw_settled(g, ui, r, e, t);
        }
        let id = row_id(e.key());
        let open = self.open == Some(e.key());
        let decided = e.section() == Section::Decided;
        if !open {
            parts::ground(g, ui, id, r, false, t);
        }
        let (icon, kind) = match e {
            Entry::Flag(f) => sort_of(f),
            Entry::Alert(a) => (alert::icon(a.cause), ""),
        };
        let mid = r.y + r.h / 2.0;
        // When it was noticed, for how long it goes on, or what became of it.
        let time = match e {
            Entry::Alert(a) if a.live && !decided => {
                tf!("Now, for {time}", time = alert::lasting(a, unix_now()))
            }
            Entry::Alert(a) if !decided && alert::passes(a.cause) => {
                tf!(
                    "Over, {time}",
                    time = alert::lower(&when(&self.clock, a.last))
                )
            }
            _ => when(
                &self.clock,
                e.decided().filter(|_| decided).unwrap_or(e.time()),
            ),
        };
        let live = e.live() && !decided;
        let (look, ink) = match live {
            true => (font(13, 600), t.text),
            false => (SMALL, t.text_secondary),
        };
        let time_w = g.text_width(&time, look).ceil() + 1.0;
        let mut end = r.x + r.w - time_w;
        g.text(&time, rect(end, r.y, time_w, r.h), look, ink, Align::Right);
        if live {
            end -= 14.0;
            g.rrect(
                rect(end, mid - 4.0, 8.0, 8.0),
                4.0,
                Some(t.return_live),
                None,
            );
        }
        end -= 12.0;
        let became = e.outcome();
        if !became.is_empty() {
            let w = g.text_width(became, SMALL).ceil() + 1.0;
            g.text(
                became,
                rect(end - w, r.y, w, r.h),
                SMALL,
                t.text,
                Align::Right,
            );
            end -= w + 12.0;
        }
        // Said only of what is more than worth a look.
        let level = match e {
            _ if decided || e.level() == Level::Look => "",
            // Open, the block of the AI says it.
            Entry::Flag(_) if open => "",
            Entry::Flag(f) => flag::level_name(f.level),
            Entry::Alert(a) if a.level == Level::Dangerous => t!("Serious"),
            Entry::Alert(_) => "",
        };
        if !level.is_empty() {
            let w = parts::mark_width(g, level);
            draw_level(g, (end - w, mid), e.level(), level, t);
            end -= w + 12.0;
        }
        let kind_w = match kind {
            "" => 0.0,
            kind => g.text_width(kind, SMALL).ceil() + 9.0,
        };
        let weight = match e.section() {
            Section::Waiting => 600,
            Section::Later | Section::Decided => 400,
        };
        let title = e.title();
        let room = rect(r.x, r.y, (end - r.x - kind_w).max(40.0), r.h);
        let look = (font(14, weight), t.text);
        match e.app() {
            Some(app) => {
                let path = e.path().unwrap_or_default();
                parts::app(g, ui, room, (app, path, ""), look, t);
            }
            None => {
                let at = rect(room.x, parts::snap(g, mid - 8.0), 16.0, 16.0);
                g.icon(icon, at, t.text);
            }
        };
        let w = g.text_width(&title, look.0).ceil() + 1.0;
        let at = rect(room.x + INDENT, room.y, w.min(room.w - INDENT), room.h);
        parts::lines(g, &title, at, look.0, look.1);
        let x = at.x + at.w;
        if kind_w > 0.0 {
            let at = rect(x + 8.0, r.y, kind_w - 8.0, r.h);
            g.text(kind, at, SMALL, t.text_secondary, Align::Left);
        }
        let mut spoken = title;
        for part in [kind, level, became, &time] {
            if !part.is_empty() {
                spoken += ", ";
                spoken += part;
            }
        }
        let at = if open { r } else { parts::row(r) };
        ui.add(Widget {
            action: id,
            selected: open,
            ..Widget::new(id, Role::ListItem, at, spoken)
        });
        if let Some(w) = ui.widgets.last_mut() {
            w.expanded = Some(open); // `add` takes it for that of a menu
        }
    }

    fn draw_client(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, c: &Client, t: &Theme) {
        let time = when(&self.clock, c.last.unwrap_or(c.made));
        let time_w = g.text_width(&time, SMALL).ceil() + 1.0;
        let at = rect(r.x + r.w - time_w, r.y, time_w, r.h);
        g.text(&time, at, SMALL, t.text_secondary, Align::Right);
        let mid = r.y + r.h / 2.0;
        g.icon("user", rect(r.x, mid - 9.0, 18.0, 18.0), t.text);
        let text = tf!(
            "{name} wants to look at this PC",
            name = ai_panel::client_name(&c.name)
        );
        let line = rect(r.x + INDENT, r.y, at.x - 12.0 - r.x - INDENT, r.h);
        g.text(&text, line, font(14, 600), t.text, Align::Left);
        let id = client_id(c.id, CLIENT_TEXTS);
        ui.add(Widget::new(id, Role::Text, r, format!("{text}, {time}")));
    }

    fn draw_items(&self, g: &mut Gfx, ui: &mut Ui, all: &[Placed], t: &Theme) {
        let view = self.view;
        let off = view.y - self.scroll.y;
        for p in all {
            let y = parts::snap(g, p.top + off);
            // Tab has to find what stands at the end, wherever the page is scrolled to.
            let always = matches!(p.item, Item::Foot | Item::More(_));
            if !always && (y + p.h <= view.y || y >= view.y + view.h) {
                continue;
            }
            let side = if p.card.is_empty() { 0.0 } else { SIDE };
            let row = rect(view.x, y, view.w - side, p.row_h);
            if !p.card.is_empty() {
                let at = rect(
                    view.x - parts::BLEED,
                    y,
                    view.w + parts::BLEED + 5.0,
                    p.h - 4.0,
                );
                g.rrect(at, 12.0, Some(faded(t.text, 0.04)), edge(t));
            }
            let texts = match p.item {
                Item::Well => {
                    self.well(g, Some(ui), row, t);
                    continue;
                }
                Item::Watch => {
                    self.watch(g, Some(ui), row, t);
                    continue;
                }
                Item::Foot => {
                    self.foot(g, Some(ui), row, t);
                    continue;
                }
                Item::More(n) => {
                    let text = match self.every {
                        true => t!("Show fewer").into(),
                        false => tf!("Show all {n}", n = n),
                    };
                    let w = parts::plain_width(g, &text);
                    let at = rect(row.x + INDENT - 8.0, row.y + 4.0, w, 28.0);
                    parts::plain(g, ui, ALL, at, &text, None, text.clone(), t);
                    continue;
                }
                Item::Heading(section, n) => {
                    let name = match section {
                        Section::Waiting => t!("Waiting", "for a decision"),
                        Section::Later => t!("Later"),
                        Section::Decided => t!("Decided"),
                    };
                    parts::group(g, row, name, &n.to_string(), t);
                    let id = GROUPS + section as u32;
                    ui.add(Widget::new(id, Role::Text, row, format!("{name}, {n}")));
                    continue;
                }
                Item::Client(i) => {
                    let c = &self.clients[i];
                    self.draw_client(g, ui, row, c, t);
                    client_id(c.id, CLIENT_TEXTS + 1)
                }
                Item::Entry(i) => {
                    self.draw_entry(g, ui, row, &self.all[i], t);
                    TEXTS
                }
            };
            let mut y = y + p.row_h;
            for ((part, h), id) in p.card.iter().zip(texts..) {
                y += part.gap();
                let at = rect(view.x + INDENT, y, view.w - INDENT - SIDE, 0.0);
                part.draw(g, Some(ui), id, at, t);
                y += h;
            }
        }
    }

    // --- Keys ---

    fn key(&mut self, vk: VIRTUAL_KEY) -> bool {
        let settled = self.settled.map(|s| s.0);
        let shown = self.items().into_iter().filter_map(|i| match i {
            Item::Entry(i) => Some(self.all[i].key()).filter(|k| Some(*k) != settled),
            _ => None,
        });
        let rows: Vec<u32> = shown.map(row_id).collect();
        let on_page = self.focus.is_none_or(|id| id >> 28 == IDS >> 28);
        let here = rows.iter().position(|id| Some(*id) == self.focus);
        let to = match (vk, here) {
            _ if !on_page => return false,
            (VK_DOWN, Some(i)) => (i + 1).min(rows.len() - 1),
            (VK_UP, Some(i)) => i.saturating_sub(1),
            (VK_HOME, Some(_)) => 0,
            (VK_END, Some(_)) => rows.len() - 1,
            (VK_DOWN, None) if self.focus.is_none() && !rows.is_empty() => 0,
            // From a button, and by pages, the page moves.
            (VK_DOWN | VK_UP | VK_HOME | VK_END | VK_NEXT | VK_PRIOR, _) => {
                return self.scroll.key(vk.0);
            }
            _ => return false,
        };
        (self.grab, self.reveal) = (Some(rows[to]), Some(rows[to]));
        true
    }
}

fn client_id(client: i64, part: u32) -> u32 {
    CLIENTS + client.rem_euclid(0x4000) as u32 * 32 + part
}

fn same_caller(a: &Client, b: &Client) -> bool {
    (&a.path, &a.signer, a.sha256) == (&b.path, &b.signer, b.sha256)
}

impl Screen for Notifications {
    fn draw(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        // Somebody comes back to it: the worst is on top again.
        if take(&mut self.unseen) >= 2 {
            (self.fresh, self.stale) = (true, true);
        }
        self.load();
        // The foot can be far away: it is of use only to who goes on with the keyboard.
        if let Some(id) = self.grab.take().filter(|id| *id != YOUR_AI || ui.keyboard) {
            ui.focus = Some(id);
        }
        let head = rect(
            r.x + MARGIN,
            r.y + parts::TOP,
            (r.w - 2.0 * MARGIN).max(0.0),
            0.0,
        );
        let y = self.draw_head(g, ui, head, t);
        self.view = rect(head.x, y, head.w, (r.y + r.h - y).max(0.0));
        if self.loaded.is_none() && self.all.is_empty() && self.clients.is_empty() {
            let note = match self.failed {
                true => (
                    t!("Alerts cannot be read now"),
                    t!("The history file cannot be used. This page tries again by itself."),
                ),
                false => (t!("Reading\u{2026}"), ""),
            };
            parts::say(g, ui, NOTE, self.view, note, None, t);
            return;
        }
        let (all, height) = self.layout(g, self.view.w, t);
        self.scroll.set(self.view, height);
        if let Some((top, bottom)) = self.reveal.take().and_then(|id| self.place_of(&all, id)) {
            // With the heading, if it is the first row.
            let above = if top <= parts::ROW_H { 0.0 } else { top };
            self.scroll.reveal(above, bottom + 8.0);
            self.scroll.set(self.view, height);
        }
        let from = ui.widgets.len();
        g.push_clip(rect(r.x, self.view.y, r.w, self.view.h));
        self.draw_items(g, ui, &all, t);
        g.pop_clip();
        ui.cut(from, self.view);
        self.scroll.draw(g, ui, BAR, t);
    }

    fn on_event(&mut self, ev: &Event) -> bool {
        match *ev {
            Event::Tick => {
                self.hold = false;
                self.unseen = self.unseen.saturating_add(1);
                let clock = Clock::now();
                let turned = clock != self.clock;
                self.clock = clock;
                if let Some((_, left)) = &mut self.copied {
                    *left = left.saturating_sub(1);
                }
                let over = self.copied.take_if(|c| c.1 == 0).is_some();
                // While another page is shown only a client that asks is of interest, for the
                // number in the rail. The alerts are counted without the page.
                let flags = self.loaded.map(|l| l.0) != Some(self.gens().0);
                if self.unseen <= 1 || flags {
                    self.load();
                }
                // What runs, what an app uses and how long it goes on changes with each tick.
                turned || over || self.open.is_some() || self.all.iter().any(Entry::live)
            }
            Event::Action(a) => self.act(a),
            Event::Focus(id) => {
                self.focus = id;
                if id.is_some_and(|id| {
                    let near = [UNDO, ALL, TRAY, YOUR_AI, TO_EVENTS].contains(&id);
                    near || id >= CLIENTS && id >> 28 == IDS >> 28
                }) {
                    self.reveal = id;
                }
                true
            }
            Event::Key { vk, .. } => self.key(VIRTUAL_KEY(vk)),
            Event::MouseDown { .. } => {
                // What is under the pointer has just got the focus. It must not move away.
                self.reveal = None;
                self.scroll.on_event(ev)
            }
            Event::Wheel { .. }
            | Event::MouseMove { .. }
            | Event::MouseUp { .. }
            | Event::MouseLeave => self.scroll.on_event(ev),
            _ => false,
        }
    }

    fn on_reply(&mut self, id: u64, _reply: Reply) -> bool {
        let mut any = false;
        for got in self.from.try_iter().collect::<Vec<_>>() {
            let (Got::Stored(turn, _) | Got::Seen(turn, _) | Got::Picture(turn, ..)) = got;
            // Else it is not wanted any more.
            let Some(at) = self.asked.iter().position(|a| a.1 == turn) else {
                continue;
            };
            any = true;
            match (got, self.asked.swap_remove(at).2) {
                (Got::Stored(_, new), Ask::Stored(gens)) => {
                    (self.failed, self.loaded) = (false, Some(gens));
                    self.take_stored(new);
                }
                (Got::Seen(_, seen), _) => self.take_seen(seen),
                (Got::Picture(_, id, pts), _) => self.pts = Some((id, pts)),
                (Got::Stored(..), _) => {}
            }
        }
        // An answer that brought nothing is a failure.
        let Some(at) = self.asked.iter().position(|a| a.0 == id) else {
            return any;
        };
        match self.asked.swap_remove(at).2 {
            Ask::Stored(_) => {
                (self.failed, self.hold, self.stale) = (true, true, true);
                if self.allowing.take().is_some() {
                    self.message =
                        t!("This did not work, so nothing was allowed. Try again.").into();
                }
            }
            // Nothing is done with a file that could not be looked at.
            Ask::Look if self.acting.take().is_some() => {
                self.message = t!("The file could not be read, so nothing was done.").into();
            }
            Ask::Look => {}
            // Without a picture everything else still holds.
            Ask::Picture => {
                if let Some(Key::Alert(id)) = self.open {
                    self.pts = Some((id, Vec::new()));
                }
            }
        }
        true
    }

    fn commands(&mut self) -> Vec<Cmd> {
        take(&mut self.out)
    }

    fn show_alert(&mut self, key: Key) {
        if self.entry(key).is_some() {
            self.show(Some(key));
            self.reveal = Some(row_id(key));
        } else {
            // It may have come since the page was read last.
            (self.wanted, self.stale) = (Some(key), true);
        }
    }

    fn badge(&self) -> u32 {
        let s = &self.shared;
        let (flags, alerts) = self.gens();
        let of = |known: bool, stored: u32, mine: fn(&Entry) -> bool| match known {
            true => {
                let waits = |e: &&Entry| mine(e) && e.section() == Section::Waiting;
                self.all.iter().filter(waits).count() as u32
            }
            false => stored,
        };
        let loaded = self.loaded;
        of(
            loaded.is_some_and(|l| l.0 == flags),
            s.flags_waiting.load(Relaxed),
            |e| matches!(e, Entry::Flag(_)),
        ) + of(
            loaded.is_some_and(|l| l.1 == alerts),
            s.alerts_waiting.load(Relaxed),
            |e| matches!(e, Entry::Alert(_)),
        ) + self.clients.len() as u32
    }
}

#[cfg(test)]
pub(super) mod tests;
