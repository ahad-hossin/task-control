//! Side panel with the details of an app. A9.
//!
//! Widget IDs and actions from `0x4000_0000`, requests with owner 4: see `screens.rs`.
//!
//! Three sources, none of which waits for another: what `Shared` holds is there at once, the
//! stored facts come from the database, and a `control::Look` at the file and the processes comes
//! from a thread. What is not known says so or is left out.
//!
//! What a file says of itself is marked as that. Only `Sign` tells who it is from.

mod auto;
pub(super) mod frames;
mod freeze;
mod links;
mod totals;

pub use auto::add_rule;
pub(super) use freeze::{ask_next, QUESTION};

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::mem::take;
use std::sync::atomic::Ordering::Acquire;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::OptionalExtension;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VIRTUAL_KEY, VK_DELETE, VK_DOWN, VK_LEFT, VK_RIGHT, VK_UP,
};

use crate::apps::{fold, is_file_path, AppMeta, COMPRESSED};
use crate::control::{self, guard_of, Guard, Job, Look as FileLook, RuleKind, State};
use crate::db::Db;
use crate::dump::{self, Status};
use crate::facts::{More, Sign};
use crate::lang;
use crate::model::*;
use crate::pack;
use crate::recorder::{lock, DeviceInfo, Reply, Shared, DEV_DISK};
use crate::ui::actions::{prio_name, Verb};
use crate::ui::apps::{unix_now, used, Used, ACTIVITIES};
use crate::ui::fmt;
use crate::ui::gfx::{Align, Gfx, Rect};
use crate::ui::graph;
use crate::ui::kit::{self, edge, faded, font, rect, Look};
use crate::ui::list::{draw_marks, state_marks};
use crate::ui::notifications::{self, Key};
use crate::ui::parts::{self, NAME, SMALL, TEXT};
use crate::ui::procs::{self, Proc, Procs, DUMP_H, FEW, LINE_H};
use crate::ui::screens::{Cmd, Screen, Title, TitleIcon};
use crate::ui::theme::Theme;
use crate::ui::timebar::{app_text, app_value};
use crate::ui::widgets::{high_contrast_theme, Event, Role, Ui, Widget};

pub fn open(shared: &Arc<Shared>, app: u32) -> Option<Box<dyn Screen>> {
    Some(Box::new(Details::new(shared, app)))
}

const KILL: u32 = 0x4000_0001;
const DISABLE: u32 = KILL + 1;
const BLOCK: u32 = KILL + 2;
const MORE: u32 = KILL + 3;
const FOLDER: u32 = KILL + 4;
pub const SEE_ALL: u32 = KILL + 5;
/// Leads to what waits in Alerts about this app.
const ALERT: u32 = KILL + 6;
/// Plus the `RuleKind`.
const REMOVE: u32 = KILL + 0x10;
const AGAIN: u32 = KILL + 0x20;
/// The choice of cores.
pub const CHANGE: u32 = KILL + 0x30;
const ALL_CORES: u32 = CHANGE + 1;
pub const KEEP: u32 = CHANGE + 2;
const APPLY: u32 = CHANGE + 3;
pub const CANCEL: u32 = CHANGE + 4;
/// Stops a memory dump.
const DUMP_STOP: u32 = CHANGE + 5;
/// Plus the number of the logical processor.
pub const CORE: u32 = KILL + 0x100;
/// What is only text, numbered in each card. A card has `CARD` numbers.
const TEXTS: u32 = 0x4100_0000;
const CARD: u32 = 0x1_0000;
/// The line of a process, plus its ID.
const PROCS: u32 = 0x4800_0000;
const PROC_MASK: u32 = 0x07FF_FFFF;

/// The IDs of the widgets of a card begin here, plus its slot times `CARD_ID_STEP`.
pub const CARD_IDS: u32 = 0x4010_0000;
pub const CARD_ID_STEP: u32 = 0x1000;
/// The slots of the cards that have a file of their own in `details/`, in the order of `extra`.
const SLOTS: [u32; 5] = [10, 11, 12, 13, 14];

/// What a card may know of the panel.
#[allow(dead_code)] // the cards that read it are still to be written
struct Seen<'a> {
    shared: &'a Arc<Shared>,
    app: u32,
    meta: &'a AppMeta,
    state: &'a State,
    /// As `Details::guards`.
    guards: (Option<Guard>, Option<Guard>),
    procs: &'a [ProcKey],
}

/// A card with a state of its own. Its widgets are numbered from `CARD_IDS`.
trait Card {
    /// On each tick and when a thread has something new. True when what it shows has changed.
    fn tick(&mut self, d: &Seen) -> bool;
    /// Empty: nothing is shown.
    fn parts(&self, d: &Seen) -> Vec<Part>;
    /// True when the action was its own. `at`: where the widget was drawn.
    fn action(&mut self, a: u32, at: Rect, d: &Seen, out: &mut Vec<Cmd>) -> bool;
    /// True when the answer was its own.
    fn reply(&mut self, id: u64, r: &Reply) -> bool;
}

/// Borrows the panel but for `extra`, so that a card can be changed meanwhile.
macro_rules! seen {
    ($d:ident) => {
        Seen {
            shared: &$d.shared,
            app: $d.app,
            meta: &$d.meta,
            state: &$d.state,
            guards: $d.guards(),
            procs: &$d.procs,
        }
    };
}

/// The database is asked again this long after it gave no answer.
const RETRY: Duration = Duration::from_secs(3);
pub(super) const DASH: &str = "\u{2013}";
const READING: &str = n!("Reading");

/// What the database has of the file.
#[derive(Clone, PartialEq, Debug, Default)]
struct Stored {
    version: String,
    country: String,
    sha256: String,
    mtime: Option<i64>,
    /// What waits in Alerts about it, and what that says.
    alert: Option<(Key, String)>,
}

fn stored(db: &mut Db, app: u32) -> rusqlite::Result<Stored> {
    let sql = "SELECT version,country,sha256,file_mtime FROM app WHERE id=?1";
    let row = db.conn().query_row(sql, [app], |r| {
        // A value of another type, in a file that was changed by hand, is not known.
        let text = |i| r.get::<_, Option<String>>(i).ok().flatten();
        let hash = r.get::<_, Option<Vec<u8>>>(2).ok().flatten();
        Ok(Stored {
            version: text(0).unwrap_or_default(),
            country: text(1).unwrap_or_default(),
            sha256: hash
                .unwrap_or_default()
                .iter()
                .map(|b| format!("{b:02X}"))
                .collect(),
            // 0 is stored for a file that could not be read.
            mtime: r.get::<_, Option<i64>>(3).ok().flatten().filter(|t| *t > 0),
            alert: None,
        })
    });
    Ok(Stored {
        alert: notifications::about_app(db, app).unwrap_or_default(),
        ..row.optional()?.unwrap_or_default()
    })
}

/// A lasting rule of this app.
#[derive(Clone, PartialEq, Debug)]
struct Kept {
    kind: RuleKind,
    text: String,
    holds: bool,
    /// Path of the app it was first made for.
    from: Option<String>,
}

struct Details {
    /// By `SLOTS`.
    extra: [Box<dyn Card>; 5],
    shared: Arc<Shared>,
    app: u32,
    meta: AppMeta,
    changes: u32,
    /// `None` until it was read once.
    rules_gen: Option<u32>,
    state: State,
    rules: Vec<Kept>,
    /// Name and value of each tile.
    usage: Vec<(&'static str, String)>,
    /// GPU and VRAM were above zero in the live ring or since.
    gpu: [bool; 2],
    /// Disks and graphics cards it has used in that time, and its use of each now.
    devs: BTreeSet<u32>,
    split: Vec<(&'static str, String)>,
    activity: [i64; 4],
    /// Running processes.
    procs: Vec<ProcKey>,
    /// The same, with what has started them and what they have started.
    tree: Procs,
    /// The pointer or the focus is on one of their lines, so these keep their place.
    hold: bool,
    /// Where each of the lines was last drawn, by its ID.
    places: Vec<(u32, Rect)>,
    focus: Option<u32>,

    look: Option<Box<FileLook>>,
    /// Request ID of a look, and whether the processes have changed since it was sent.
    asked: Option<u64>,
    ask_again: bool,

    stored: Option<Stored>,
    stored_asked: Option<(u64, Receiver<Stored>)>,
    /// It may have changed since it was asked for.
    stored_old: bool,
    /// `flags_gen` and `alerts_gen` it belongs to.
    stored_gens: (u32, u32),
    /// When the database last gave no answer, which it does while it is being opened.
    stored_failed: Option<Instant>,

    /// The cores that are being chosen, and whether they are for every start.
    cores: Option<(u64, bool)>,
    /// The core that Tab stops at.
    core_at: u32,
    /// A widget that gets the focus in the next frame.
    grab: Option<u32>,
    setting: Option<u64>,
    /// What there is to know about the last choice of cores.
    cores_note: Option<String>,

    reveal: Option<u64>,
    /// Why the folder was not opened.
    trouble: Option<String>,
    /// Every process is listed.
    all: bool,
    height: f32,
    /// Place of the button that opens the menu.
    more: Rect,
    commands: Vec<Cmd>,
}

impl Details {
    fn new(shared: &Arc<Shared>, app: u32) -> Details {
        let mut d = Details {
            extra: [
                Box::<freeze::Card>::default(),
                Box::<auto::Card>::default(),
                Box::<frames::Card>::default(),
                Box::<links::Card>::default(),
                Box::<totals::Card>::default(),
            ],
            shared: shared.clone(),
            app,
            meta: AppMeta::default(),
            changes: 0,
            rules_gen: None,
            state: State::default(),
            rules: Vec::new(),
            usage: Vec::new(),
            gpu: [false; 2],
            devs: BTreeSet::new(),
            split: Vec::new(),
            activity: [0; 4],
            procs: Vec::new(),
            tree: Procs::default(),
            hold: false,
            places: Vec::new(),
            focus: None,
            look: None,
            asked: None,
            ask_again: false,
            stored: None,
            stored_asked: None,
            stored_old: true,
            stored_gens: (0, 0),
            stored_failed: None,
            cores: None,
            core_at: 0,
            grab: None,
            setting: None,
            cores_note: None,
            reveal: None,
            trouble: None,
            all: false,
            height: 0.0,
            more: Rect::default(),
            commands: Vec::new(),
        };
        d.look_at_ring();
        d.update();
        d.ask_look();
        d.tick_cards();
        d
    }

    fn look_at_ring(&mut self) {
        // Unpacked after the lock is let go.
        let rows = lock(&self.shared.live)
            .ring
            .iter()
            .map(|r| (r.apps.clone(), r.by_dev.clone()))
            .collect::<Vec<_>>();
        for (_, by_dev) in &rows {
            self.note_devs(by_dev);
        }
        for (_, apps) in rows.iter().filter_map(|r| pack::decode(&r.0).ok()) {
            if let Some(e) = apps.iter().find(|e| e.id == self.app) {
                self.gpu[0] |= e.v[A_GPU] > 0;
                self.gpu[1] |= e.v[A_VRAM] > 0;
            }
        }
    }

    /// Notes the devices of a `Row::by_dev` that the app has used, and returns its use of each.
    fn note_devs(&mut self, by_dev: &[u8]) -> Vec<(u32, u64)> {
        let all = pack::decode_use(by_dev).unwrap_or_default().into_iter();
        let one = |d: DevUse| {
            let mine = d.apps.iter().find(|a| a.0 == self.app);
            (d.dev, mine.map_or(0, |a| a.1.saturating_add(a.2)))
        };
        let all: Vec<(u32, u64)> = all.map(one).collect();
        let used = all.iter().filter(|d| d.1 > 0);
        self.devs.extend(used.map(|d| d.0));
        all
    }

    /// The use of each disk and card, from the newest row, as in the list about that device.
    fn split(&mut self, by_dev: &[u8], devices: &[DeviceInfo]) -> Vec<(&'static str, String)> {
        let all = self.note_devs(by_dev);
        let one = |dev: &u32| {
            let info = devices.iter().find(|d| d.id == *dev)?;
            let (name, measure) = match info.kind {
                DEV_DISK => (t!("Disk"), Measure::Disk),
                _ => ("GPU", Measure::Gpu),
            };
            let now = all.iter().find(|d| d.0 == *dev);
            let now = now.map_or(t!("Not known").into(), |d| app_text(measure, d.1));
            let text = tf!("{now} on {device}", now = now, device = info.name);
            Some((name, text))
        };
        self.devs.iter().filter_map(one).collect()
    }

    /// Takes what is known now. True when something that is shown has changed.
    fn update(&mut self) -> bool {
        let mut new = false;
        let (entry, no_net, no_gpu, by_dev, devices);
        let mut procs: Vec<ProcKey>;
        {
            let live = lock(&self.shared.live);
            entry = live.now.iter().find(|e| e.id == self.app).copied();
            no_net = live.unknown.net;
            by_dev = live.ring.back().map(|r| r.by_dev.clone());
            devices = live.details.devices.clone();
            no_gpu = live.unknown.gpu || live.unknown.gpu_apps.contains(&self.app);
            let mine = live.procs.iter().filter(|p| *p.1 == self.app);
            procs = mine.map(|p| *p.0).collect();
        }
        procs.sort_unstable_by_key(|k| (k.pid, k.start));
        if procs != self.procs {
            self.procs = procs;
            // The first look is sent by `new`.
            if self.rules_gen.is_some() {
                self.ask_look();
            }
            new = true;
        }
        new |= self.tree.update(&self.shared, self.app, self.hold);
        let entry = entry.filter(|_| !self.procs.is_empty());
        if let Some(e) = &entry {
            self.gpu[0] |= e.v[A_GPU] > 0;
            self.gpu[1] |= e.v[A_VRAM] > 0;
        }
        let usage = usage(entry.as_ref(), no_net, no_gpu, self.gpu);
        new |= usage != self.usage;
        self.usage = usage;
        let split = self.split(&by_dev.unwrap_or_default(), &devices);
        new |= split != self.split;
        self.split = split;

        let activity = lock(&self.shared.activity).get(&self.app).copied();
        let activity = activity.unwrap_or_default();
        new |= activity != self.activity;
        self.activity = activity;

        let changes = {
            let reg = lock(&self.shared.apps);
            let changes = reg.changes();
            if changes != self.changes {
                let meta = reg.meta(self.app).cloned().unwrap_or_default();
                if meta != self.meta {
                    self.meta = meta;
                    new = true;
                }
            }
            changes
        };
        // Facts of this app may be among what has changed.
        self.stored_old |= std::mem::replace(&mut self.changes, changes) != changes;
        let s = &self.shared;
        let gens = (s.flags_gen.load(Acquire), s.alerts_gen.load(Acquire));
        self.stored_old |= std::mem::replace(&mut self.stored_gens, gens) != gens;
        let retry = self.stored_failed.is_some_and(|t| t.elapsed() > RETRY);
        if self.stored_asked.is_none() && (self.stored_old || retry) {
            self.ask_stored();
        }

        let gen = self.shared.rules_gen.load(Acquire);
        if self.rules_gen != Some(gen) {
            self.rules_gen = Some(gen);
            self.take_rules();
            new = true;
        }
        new
    }

    fn tick_cards(&mut self) -> bool {
        let guards = self.guards();
        let seen = Seen {
            shared: &self.shared,
            app: self.app,
            meta: &self.meta,
            state: &self.state,
            guards,
            procs: &self.procs,
        };
        // Every card gets its tick, whatever the ones before answer.
        let cards = self.extra.iter_mut();
        cards.fold(false, |new, c| c.tick(&seen) | new)
    }

    fn take_rules(&mut self) {
        let all = lock(&self.shared.rules);
        self.state = all.apps.get(&self.app).cloned().unwrap_or_default();
        let s = &self.state;
        let path = fold(&self.meta.path);
        let from = |kind: RuleKind| {
            let mut mine = all.list.iter();
            let mine = mine.find(|r| r.kind == kind && fold(&r.path) == path)?;
            let first = all.list.iter().find(|r| Some(r.id) == mine.origin)?;
            Some(first.path.clone())
        };
        let kept = |kind, holds: Option<bool>, text: String| {
            Some(Kept {
                kind,
                text,
                holds: holds?,
                from: from(kind),
            })
        };
        let prio = s.prio.map(prio_name).unwrap_or_default();
        self.rules = [
            kept(RuleKind::Disable, s.disabled, t!("Disabled").into()),
            kept(RuleKind::Network, s.blocked, t!("Network blocked").into()),
            kept(
                RuleKind::Priority,
                s.prio.map(|_| true),
                tf!("CPU priority: {prio}", prio = prio),
            ),
            kept(
                RuleKind::Efficiency,
                s.efficiency.then_some(true),
                t!("Efficiency mode").into(),
            ),
            kept(
                RuleKind::Cores,
                s.cores.map(|_| true),
                tf!(
                    "CPU cores: {cores}",
                    cores = core_numbers(s.cores.unwrap_or_default())
                ),
            ),
        ]
        .into_iter()
        .flatten()
        .collect();
    }

    /// Has the file and the processes looked at. One look at a time: a program that starts
    /// others all the time must not pile them up.
    fn ask_look(&mut self) {
        if self.asked.is_some() {
            self.ask_again = true;
            return;
        }
        self.ask_again = false;
        self.asked = control::ask(&self.shared, OWNER, Job::Look(self.app));
    }

    fn ask_stored(&mut self) {
        let (tx, rx) = channel();
        let app = self.app;
        let job = move |db: &mut Db| {
            let _ = tx.send(stored(db, app)?);
            Ok(Reply::Done)
        };
        self.stored_old = false;
        self.stored_asked = self.shared.ask_db(OWNER, Box::new(job)).map(|id| (id, rx));
    }

    /// Why nothing can be done to the app, and why no lasting rule can be made.
    fn guards(&self) -> (Option<Guard>, Option<Guard>) {
        let seen = self.look.as_ref().and_then(|l| l.guard);
        let live = self.state.guard.or(seen);
        (
            guard_of(&self.meta, false).or(live),
            guard_of(&self.meta, true).or(live),
        )
    }

    /// The first answer of the database is on its way. Later ones only bring it up to date.
    fn reading_stored(&self) -> bool {
        self.stored_asked.is_some() && self.stored_failed.is_none()
    }

    fn is_admin(&self, key: &ProcKey) -> bool {
        let look = self.look.as_ref();
        let known = look.and_then(|l| l.procs.iter().find(|p| p.key == *key));
        known.is_some_and(|p| p.elevated == Some(true))
    }

    fn user_of(&self, key: &ProcKey) -> &str {
        let look = self.look.as_ref();
        let known = look.and_then(|l| l.procs.iter().find(|p| p.key == *key));
        match known {
            Some(p) if !p.user.is_empty() => &p.user,
            None if self.asked.is_some() => lang::get(READING),
            _ => t!("Unknown user"),
        }
    }
}

const OWNER: u8 = 4;

/// The numbers of the logical processors in a mask: "0 to 3, 8".
fn core_numbers(mask: u64) -> String {
    let has = |i: u32| i < 64 && mask >> i & 1 == 1;
    let mut out = Vec::new();
    let mut i = 0;
    while i < 64 {
        let from = i;
        while has(i) {
            i += 1;
        }
        match i - from {
            0 => i += 1,
            1 => out.push(from.to_string()),
            2 => out.extend([from.to_string(), (i - 1).to_string()]),
            _ => out.push(tf!("{from} to {to}", from = from, to = i - 1)),
        }
    }
    out.join(", ")
}

/// The cores in use of those of the PC, in words.
fn cores_text(mask: u64, all: u64) -> String {
    match (mask & all, all.count_ones()) {
        (0, _) => t!("Not the same for all of its processes").into(),
        (m, n) if m == all => tf!("All {n}", n = n),
        (m, n) => tf!(
            "{count} of {n}: {cores}",
            count = m.count_ones(),
            n = n,
            cores = core_numbers(m)
        ),
    }
}

/// The tiles. An app that does not run, and a value that could not be read, has dashes.
fn usage(
    e: Option<&Entry>,
    no_net: bool,
    no_gpu: bool,
    gpu: [bool; 2],
) -> Vec<(&'static str, String)> {
    let text =
        |known: bool, f: &dyn Fn(&Entry) -> String| e.filter(|_| known).map_or(DASH.into(), f);
    let of = |m: Measure| move |e: &Entry| app_text(m, app_value(e, m, 1));
    let mut out = vec![
        ("CPU", text(true, &of(Measure::Cpu))),
        (t!("Memory"), text(true, &of(Measure::Mem))),
        (t!("Disk"), text(true, &of(Measure::Disk))),
        (t!("Download"), text(!no_net, &|e| fmt::rate(e.v[A_NET_RX]))),
        (t!("Upload"), text(!no_net, &|e| fmt::rate(e.v[A_NET_TX]))),
    ];
    // Not known is not zero: then the tile is there too.
    let unknown = no_gpu && e.is_some();
    if gpu[0] || unknown {
        out.push(("GPU", text(!no_gpu, &of(Measure::Gpu))));
    }
    if gpu[1] || unknown {
        let vram = |e: &Entry| app_text(Measure::Mem, e.v[A_VRAM]);
        out.push(("VRAM", text(!no_gpu, &vram)));
    }
    out
}

/// Date and time. Empty when it is not known.
fn date(t: Option<i64>) -> String {
    match t {
        Some(t) if t > 0 => {
            format!(
                "{} {}",
                fmt::axis_time(t, i64::MAX),
                fmt::axis_time(t, 86_400)
            )
        }
        _ => String::new(),
    }
}

fn last_use(last: i64) -> Option<String> {
    match used(last, unix_now()) {
        Used::Never => None,
        Used::Now => Some(t!("In use now").into()),
        _ => Some(date(Some(last))),
    }
}

// --- Cards ---

/// A button in a card.
struct Press {
    id: u32,
    label: Cow<'static, str>,
    /// What it is for a screen reader.
    name: String,
    enabled: bool,
}

/// One thing in a card. The cards are lists of these, so that each can be measured before its
/// ground is drawn.
enum Part {
    Head(String, Option<Press>),
    Words(String, bool),
    Field(&'static str, String, Option<Tag>),
    /// Icon, text and what is at the right end.
    Line(&'static str, String, Result<String, Vec<Press>>),
    /// Names and values, three in a row.
    Numbers(Vec<(&'static str, String)>),
    /// A process, how far it is indented, and whether it has administrator rights.
    Process(Proc, u8, bool),
    /// How far the memory dump of one of them is.
    Dump(Status),
    Space(f32),
    /// The cores of the PC, those chosen, and the one that Tab stops at.
    Cores(u64, u64, u32),
    /// ID, text, whether it is on and whether it can be changed.
    Switch(u32, &'static str, bool, bool),
    /// The first one is the main one.
    Buttons(Vec<Press>),
    /// Values to choose, side by side and wrapped: ID, text and spoken name. With ID 0 it is a word
    /// between them.
    Choices(Vec<(u32, String, String)>),
    /// A small graph, and what a screen reader says of it.
    Chart(Vec<graph::Pt>, String),
}

/// A word after a value: good, bad or neither.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Tag {
    Verified,
    Unsigned,
    NotValid,
}

impl Tag {
    /// Where it goes in the line of `text`, or `None` when it needs one of its own.
    fn beside(self, g: &mut Gfx, text: &str, w: f32) -> Option<f32> {
        let gap = if text.is_empty() { 0.0 } else { 10.0 };
        let x = VALUES + g.text_width(text, TEXT).ceil() + gap;
        (x + parts::mark_width(g, self.text()) <= w).then_some(x)
    }
}

/// Between two sections, which have headings and no boxes.
const GAP: f32 = 20.0;
/// Where the values of `Field` begin.
const VALUES: f32 = 130.0;
const NUMBER_H: f32 = 44.0;
/// Cores in a line, and the distance from one line to the next.
const CORES_WIDE: u32 = 8;
const CORE_H: f32 = 34.0;

impl Tag {
    fn text(self) -> &'static str {
        match self {
            Tag::Verified => t!("Verified"),
            Tag::Unsigned => t!("Unsigned"),
            Tag::NotValid => t!("Signature not valid"),
        }
    }
}

impl Part {
    fn height(&self, g: &mut Gfx, w: f32) -> f32 {
        match self {
            Part::Head(_, None) => 28.0,
            Part::Head(_, Some(_)) => 36.0,
            Part::Words(s, _) => g.paragraph(s, (0.0, 0.0), w, TEXT, None) + 8.0,
            Part::Field(_, s, tag) => {
                let text = g.paragraph(s, (0.0, 0.0), w - VALUES, TEXT, None);
                let below = tag.is_some_and(|tag| tag.beside(g, s, w).is_none());
                text.max(20.0) + if below { 26.0 } else { 0.0 } + 4.0
            }
            Part::Line(..) => 36.0,
            Part::Numbers(all) => all.len().div_ceil(3) as f32 * NUMBER_H + 4.0,
            Part::Process(..) => LINE_H,
            Part::Dump(_) => DUMP_H + 4.0,
            Part::Space(h) => *h,
            Part::Cores(all, ..) => all.count_ones().div_ceil(CORES_WIDE) as f32 * CORE_H + 6.0,
            Part::Switch(..) => 36.0,
            Part::Buttons(_) => 40.0,
            Part::Choices(all) => {
                let places = choice_places(g, all, w);
                places.last().map_or(0.0, |p| p.1 + CHOICE_LINE) + 4.0
            }
            Part::Chart(..) => CHART_H + 8.0,
        }
    }

    /// `id` is for the texts and has 8 numbers free after it.
    fn draw(&self, g: &mut Gfx, ui: &mut Ui, id: u32, r: Rect, t: &Theme) {
        let say = |ui: &mut Ui, text: String| ui.add(Widget::new(id, Role::Text, r, text));
        match self {
            Part::Head(text, press) => {
                let w = press
                    .as_ref()
                    .map_or(0.0, |p| kit::button_width(g, &p.label));
                let at = rect(r.x, r.y + if w > 0.0 { 4.0 } else { 0.0 }, r.w - w, 20.0);
                kit::heading(g, ui, id, at, text, t);
                if let Some(p) = press {
                    p.draw(g, ui, rect(r.x + r.w - w, r.y, w, 28.0), Look::Plain, t);
                }
            }
            Part::Words(text, gray) => {
                let ink = if *gray { t.text_secondary } else { t.text };
                g.paragraph(text, (r.x, r.y), r.w, TEXT, Some(ink));
                say(ui, text.clone());
            }
            Part::Field(name, text, tag) => {
                let at = rect(r.x, r.y, VALUES - 8.0, 20.0);
                g.text(name, at, SMALL, t.text_secondary, Align::Left);
                let x = r.x + VALUES;
                let h = g.paragraph(text, (x, r.y), r.w - VALUES, TEXT, Some(t.text));
                let mut said = format!("{name}: {text}");
                if let Some(tag) = tag {
                    let (x, mid) = match tag.beside(g, text, r.w) {
                        Some(dx) => (r.x + dx, r.y + 10.0),
                        None => (x, r.y + h + 14.0),
                    };
                    let colors = match tag {
                        Tag::Verified => (faded(t.text, 0.08), t.text),
                        Tag::Unsigned | Tag::NotValid => (t.unsigned, t.on_unsigned),
                    };
                    kit::tag(g, (x, mid), tag.text(), colors, t);
                    let comma = if text.is_empty() { "" } else { ", " };
                    said = format!("{said}{comma}{}", tag.text());
                }
                say(ui, said);
            }
            Part::Line(icon, text, right) => {
                let h = 32.0;
                let at = rect(r.x, r.y + h / 2.0 - 8.0, 16.0, 16.0);
                g.icon(icon, at, t.text);
                let x = r.x + 28.0;
                let mut end = r.x + r.w;
                match right {
                    Ok(s) => {
                        let w = g.text_width(s, SMALL).ceil() + 1.0;
                        let at = rect(end - w, r.y, w, h);
                        g.text(s, at, SMALL, t.text_secondary, Align::Right);
                        end -= w + 12.0;
                    }
                    Err(all) => {
                        let widths = all.iter().map(|p| kit::button_width(g, &p.label));
                        end -= widths.sum::<f32>() + 8.0 * all.len() as f32 + 4.0;
                    }
                }
                let room = rect(x, r.y, (end - x).max(0.0), h);
                g.text(text, room, NAME, t.text, Align::Left);
                match right {
                    Ok(s) => say(ui, format!("{text}: {s}")),
                    Err(all) => {
                        ui.add(Widget::new(id, Role::Text, room, text.clone()));
                        let mut x = end + 12.0;
                        for p in all {
                            let w = kit::button_width(g, &p.label);
                            p.draw(g, ui, rect(x, r.y + 2.0, w, 28.0), Look::Plain, t);
                            x += w + 8.0;
                        }
                    }
                }
            }
            Part::Process(p, depth, admin) => {
                let what = (Measure::Cpu, *admin);
                procs::draw(g, ui, proc_id(p.key.pid), (r, r), (p, *depth), what, t);
            }
            Part::Dump(status) => {
                procs::draw_dump(
                    g,
                    ui,
                    (id, DUMP_STOP),
                    rect(r.x, r.y, r.w, DUMP_H),
                    status,
                    t,
                );
            }
            Part::Space(_) => {}
            Part::Cores(all, chosen, stop) => draw_cores(g, ui, r, (*all, *chosen, *stop), t),
            Part::Switch(id, text, on, enabled) => {
                let row = rect(r.x, r.y, r.w, 32.0);
                g.text(text, row, NAME, t.text, Align::Left);
                kit::switch(g, ui, *id, row, text, *on, *enabled, t);
            }
            Part::Buttons(all) => {
                let mut x = r.x;
                for (i, p) in all.iter().enumerate() {
                    let look = if i == 0 { Look::Main } else { Look::Plain };
                    let w = kit::button_width(g, &p.label).max(80.0);
                    p.draw(g, ui, rect(x, r.y + 4.0, w, 28.0), look, t);
                    x += w + 8.0;
                }
            }
            Part::Choices(all) => {
                let places = choice_places(g, all, r.w);
                for ((id, text, name), (x, y, w)) in all.iter().zip(places) {
                    let at = rect(r.x + x, r.y + y + 2.0, w, 28.0);
                    if *id == 0 {
                        g.text(text, at, NAME, t.text, Align::Left);
                        continue;
                    }
                    kit::choice(g, ui, *id, at, text, name.clone(), t);
                }
            }
            Part::Chart(pts, said) => {
                let at = rect(r.x, r.y, r.w, CHART_H);
                let top = pts.iter().map(|p| p.avg.max(p.peak)).fold(1.0, f64::max);
                let scale = graph::Scale {
                    top,
                    mid: None,
                    kb: None,
                };
                // The closest two points are a row of the database apart.
                let step = pts.windows(2).map(|p| p[1].t - p[0].t).min();
                graph::draw_small(g, at, pts, &scale, None, step.unwrap_or(1).max(1), t);
                ui.add(Widget::new(id, Role::Image, at, said.clone()));
            }
            Part::Numbers(all) => {
                let w = r.w / 3.0;
                for (i, (name, value)) in all.iter().enumerate() {
                    let (col, row) = ((i % 3) as f32, (i / 3) as f32);
                    let at = rect(r.x + col * w, r.y + row * NUMBER_H, w - 8.0, NUMBER_H);
                    let line = rect(at.x, at.y, at.w, 16.0);
                    g.text(name, line, font(12, 400), t.text_secondary, Align::Left);
                    let line = rect(at.x, at.y + 16.0, at.w, 22.0);
                    let (said, ink) = if value == DASH {
                        (t!("Not known"), t.text_secondary)
                    } else {
                        (value.as_str(), t.text)
                    };
                    g.text(said, line, font(16, 500), ink, Align::Left);
                    let said = format!("{name}: {said}");
                    ui.add(Widget::new(id + i as u32, Role::Text, at, said));
                }
            }
        }
    }
}

const CHOICE_LINE: f32 = 34.0;
const CHART_H: f32 = 56.0;

/// Where each choice goes in a card `w` wide: x, y and width.
fn choice_places(g: &mut Gfx, all: &[(u32, String, String)], w: f32) -> Vec<(f32, f32, f32)> {
    let (mut x, mut y) = (0.0, 0.0);
    let widths = all.iter().map(|(id, text, _)| match id {
        0 => g.text_width(text, NAME).ceil() + 1.0,
        _ => kit::choice_width(g, text).min(w),
    });
    let widths: Vec<f32> = widths.collect();
    let one = |(i, &wide): (usize, &f32)| {
        // A word goes to the next line together with the choice after it.
        let next = widths.get(i + 1).filter(|_| all[i].0 == 0);
        let whole = wide + next.map_or(0.0, |n| n + 8.0);
        if x > 0.0 && x + whole > w {
            (x, y) = (0.0, y + CHOICE_LINE);
        }
        let at = (x, y, wide);
        x += wide + 8.0;
        at
    };
    widths.iter().enumerate().map(one).collect()
}

/// One key for each logical processor. Tab stops at one of them, the arrow keys go to the others.
fn draw_cores(g: &mut Gfx, ui: &mut Ui, r: Rect, (all, chosen, stop): (u64, u64, u32), t: &Theme) {
    const SPACE: f32 = 6.0;
    let w = (r.w + SPACE) / CORES_WIDE as f32 - SPACE;
    let contrast = high_contrast_theme(t);
    for (at, i) in (0..64).filter(|i| all >> i & 1 == 1).enumerate() {
        let (col, row) = (at as u32 % CORES_WIDE, at as u32 / CORES_WIDE);
        let at = rect(
            r.x + col as f32 * (w + SPACE),
            r.y + row as f32 * CORE_H,
            w,
            CORE_H - SPACE,
        );
        let id = CORE + i;
        let on = chosen >> i & 1 == 1;
        let lit = 0.05 * ui.heat(id).min(1.0);
        let (fill, ink) = match (on, contrast) {
            (true, true) => (t.accent, t.on_accent),
            (true, false) => (faded(t.accent, 0.24 + lit), t.text),
            (false, true) => (t.bg_bottom, t.text),
            (false, false) => (faded(t.text, 0.04 + lit), t.text_secondary),
        };
        g.rrect(at, 8.0, Some(fill), edge(t));
        g.text(&i.to_string(), at, SMALL, ink, Align::Center);
        ui.add(Widget {
            action: id,
            selected: on,
            tab: i == stop,
            ..Widget::new(id, Role::Switch, at, tf!("Core {i}", i = i))
        });
    }
}

/// The number of the logical processor of a key.
fn core_of(id: u32) -> Option<u32> {
    id.checked_sub(CORE).filter(|i| *i < 64)
}

fn proc_id(pid: u32) -> u32 {
    PROCS + (pid & PROC_MASK)
}

impl Press {
    fn new(
        id: u32,
        label: impl Into<Cow<'static, str>>,
        name: impl Into<String>,
        enabled: bool,
    ) -> Press {
        Press {
            id,
            label: label.into(),
            name: name.into(),
            enabled,
        }
    }

    fn draw(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, look: Look, t: &Theme) {
        kit::button(g, ui, self.id, r, &self.label, look, self.enabled, t);
        if let Some(w) = ui.widgets.last_mut() {
            w.name.clone_from(&self.name);
        }
    }
}

impl Details {
    /// The cards, each with a number of its own that does not depend on which others there are.
    fn cards(&self) -> Vec<(u32, Vec<Part>)> {
        let mut out = Vec::new();
        let seen = seen!(self);
        let slot = |at: usize| {
            let parts = self.extra[at].parts(&seen);
            (!parts.is_empty()).then_some((SLOTS[at], parts))
        };
        let [freeze, auto, frames, links, totals] = [0, 1, 2, 3, 4].map(slot);
        out.extend(freeze);
        if self.meta.path == COMPRESSED {
            let head = Part::Head(t!("What this is").into(), None);
            let text = t!("Windows packs memory that has not been used for a while, so that more fits in. This is that memory, not a program.");
            out.push((7, vec![head, Part::Words(text.into(), false)]));
        }
        if !self.procs.is_empty() {
            let head = Part::Head(t!("Uses now").into(), None);
            let mut card = vec![head, Part::Numbers(self.usage.clone())];
            let split = self.split.iter().cloned();
            card.extend(split.map(|(name, text)| Part::Field(name, text, None)));
            let system = self.meta.path == "System"; // lang: no
            if system {
                let text = t!(
                    "Windows writes many files a little later, from its own memory. That disk \
                     use counts here and not for the app that saved the file."
                );
                card.push(Part::Words(text.into(), true));
            }
            out.push((0, card));
        }
        out.extend(frames);
        if !self.rules.is_empty() {
            out.push((1, self.rules_card()));
        }
        out.extend(auto);
        // What it does now, before what its file is.
        if !self.procs.is_empty() {
            out.push((5, self.procs_card()));
        }
        out.extend(links);
        out.extend(self.cores_card().map(|c| (7, c)));
        out.extend(totals);
        out.push((6, self.activity_card()));
        if self.meta.path == COMPRESSED {
            return out;
        }
        if is_file_path(&self.meta.path) {
            out.push((3, self.file_card()));
            out.push((4, self.path_card()));
        } else {
            let text = t!("Windows names no file for this, so nothing more is known about it.");
            let head = Part::Head(t!("File").into(), None);
            out.push((3, vec![head, Part::Words(text.into(), true)]));
        }
        out
    }

    fn rules_card(&self) -> Vec<Part> {
        let mut out = vec![Part::Head(t!("Rules you have set").into(), None)];
        let guarded = self.guards().1.is_some();
        for rule in &self.rules {
            let icon = match rule.kind {
                RuleKind::Disable => "forbidden_circle",
                RuleKind::Network => "wi_fi_off",
                RuleKind::Priority => "speedometer_middle",
                RuleKind::Cores => "cpu",
                RuleKind::Efficiency => "bolt",
                RuleKind::Auto => "pulse",
            };
            let mut buttons = Vec::new();
            let (kind, name) = (rule.kind as u32, &rule.text);
            if !rule.holds {
                let say = tf!("Turn on again: {name}", name = name);
                buttons.push(Press::new(AGAIN + kind, t!("Turn on again"), say, !guarded));
            }
            let say = tf!("Remove rule: {name}", name = name);
            buttons.push(Press::new(REMOVE + kind, t!("Remove"), say, true));
            out.push(Part::Line(icon, rule.text.clone(), Err(buttons)));
            if !rule.holds {
                let text = t!("Not in force: another program has removed it from Windows.");
                out.push(Part::Words(text.into(), true));
            }
            if rule.kind == RuleKind::Priority && self.state.want().changes() {
                let text = match self.state.efficiency {
                    true => t!("Waits until efficiency mode is off."),
                    false => t!("Waits while the automatic rule acts."),
                };
                out.push(Part::Words(text.into(), true));
            }
            if rule.kind == RuleKind::Efficiency {
                let text = t!(
                    "It runs slower and saves power. A program that it starts may keep a low \
                     priority."
                );
                out.push(Part::Words(text.into(), true));
            }
            if let Some(from) = &rule.from {
                let text = tf!(
                    "Taken over from {from}. Removing it here removes it there too.",
                    from = from
                );
                out.push(Part::Words(text, true));
            }
        }
        out
    }

    /// What is known of the file. What is not known has no line.
    fn file_card(&self) -> Vec<Part> {
        let mut out = vec![Part::Head(t!("File").into(), None)];
        if self.look.as_ref().is_some_and(|l| l.more.created.is_none()) {
            let text = t!("The file cannot be read now. It may have been moved or deleted.");
            out.push(Part::Words(text.into(), true));
        }
        let (publisher, tag) = match self.meta.sign {
            Sign::Valid if self.meta.signer.is_empty() => {
                (t!("Not named. The app package is signed.").into(), None)
            }
            Sign::Valid => (self.meta.signer.clone(), Some(Tag::Verified)),
            Sign::None => (String::new(), Some(Tag::Unsigned)),
            Sign::Bad => (String::new(), Some(Tag::NotValid)),
            Sign::Unknown => (t!("Not checked yet").into(), None),
        };
        out.push(Part::Field(t!("Publisher"), publisher, tag));
        let none = String::new();
        let more = self.look.as_ref().map(|l| &l.more);
        let own = |f: fn(&More) -> &String| more.map_or(none.clone(), |m| f(m).clone());
        let stored = |f: fn(&Stored) -> String| self.stored.as_ref().map_or(none.clone(), f);
        let name = self.meta.path.rsplit('\\').next().unwrap_or_default();
        // The names in a file are the word of whoever made it, which only a signature confirms.
        let company = match self.meta.sign {
            Sign::Valid => none.clone(),
            _ => self.meta.publisher.clone(),
        };
        let all = [
            (t!("Country"), stored(|s| s.country.clone())),
            (t!("Says it is from"), company),
            (t!("Description"), own(|m| &m.description)),
            (t!("Product"), own(|m| &m.product)),
            (t!("Copyright"), own(|m| &m.copyright)),
            (t!("File name"), name.to_string()),
            (t!("Version"), stored(|s| s.version.clone())),
            (t!("Created"), date(more.and_then(|m| m.created))),
            (t!("Modified"), stored(|s| date(s.mtime))),
            (t!("First seen"), date(Some(self.meta.first_seen))),
        ];
        let known = all.into_iter().filter(|a| !a.1.is_empty());
        out.extend(known.map(|(name, text)| Part::Field(name, text, None)));
        if self.look.is_none() && self.asked.is_some() || self.reading_stored() {
            out.push(Part::Words(t!("Reading the rest\u{2026}").into(), true));
        } else if self.look.is_none() {
            out.push(Part::Words(t!("More could not be read now.").into(), true));
        }
        out
    }

    fn path_card(&self) -> Vec<Part> {
        let open = Press::new(
            FOLDER,
            t!("Open folder"),
            t!("Open folder"),
            self.reveal.is_none(),
        );
        let mut out = vec![
            Part::Head(t!("Location").into(), Some(open)),
            Part::Words(self.meta.path.clone(), false),
        ];
        if let Some(why) = &self.trouble {
            out.push(Part::Words(
                tf!("The folder was not opened: {why}", why = why),
                true,
            ));
        }
        out.push(Part::Head(t!("SHA-256 hash").into(), None));
        out.push(match &self.stored {
            Some(s) if !s.sha256.is_empty() => {
                // A word this long is cut off and not broken.
                let (a, b) = s.sha256.split_at(s.sha256.len() / 2);
                Part::Words(format!("{a}\n{b}"), false)
            }
            None if self.reading_stored() => Part::Words(t!("Reading\u{2026}").into(), true),
            _ => Part::Words(t!("Not checked yet").into(), true),
        });
        out
    }

    fn procs_card(&self) -> Vec<Part> {
        let n = self.procs.len();
        let (label, name) = match self.all {
            true => (t!("Show fewer"), t!("Show fewer: processes")),
            false => (t!("Show all"), t!("Show all: processes")),
        };
        let press = Press::new(SEE_ALL, label, name, true);
        // Those of other apps, which they have started, count for the button.
        let more = self.tree.shown(false).len() > FEW;
        let mut out = vec![Part::Head(
            tn!(n, "{n} process", "{n} processes"),
            more.then_some(press),
        )];
        out.extend(self.tree.dump.map(Part::Dump));
        let shown = self.tree.shown(self.all).into_iter();
        for (i, depth) in shown.take(if self.all { usize::MAX } else { FEW }) {
            let p = &self.tree.lines[i];
            out.push(Part::Process(p.clone(), depth, self.is_admin(&p.key)));
        }
        out.push(Part::Space(8.0));
        let mut users: BTreeMap<&str, usize> = BTreeMap::new();
        for key in &self.procs {
            *users.entry(self.user_of(key)).or_default() += 1;
        }
        let alone = users.len() == 1;
        let one = |(user, n): (&str, usize)| match alone {
            true => user.to_string(),
            false => format!("{user} ({n})"),
        };
        let users: Vec<String> = users.into_iter().map(one).collect();
        out.push(Part::Field(t!("Runs as"), users.join(", "), None));
        out
    }

    /// `None` where there is nothing to say about cores.
    fn cores_card(&self) -> Option<Vec<Part>> {
        let running = !self.procs.is_empty();
        if !running && !is_file_path(&self.meta.path) {
            return None;
        }
        let head = |press| Part::Head(t!("CPU cores").into(), press);
        let gray = |text: &str| Part::Words(text.into(), true);
        let Some(look) = &self.look else {
            let text = match self.asked {
                Some(_) => t!("Reading\u{2026}"),
                None => t!("They could not be read now."),
            };
            return Some(vec![head(None), gray(text)]);
        };
        let Some((mask, all)) = look.cores else {
            let text = t!("They cannot be chosen on a PC with more than 64 logical processors.");
            return Some(vec![head(None), gray(text)]);
        };
        let mut out = Vec::new();
        if let Some((chosen, keep)) = self.cores {
            out.push(head(None));
            // In the same place, so that nothing below it moves.
            out.push(gray(match chosen {
                0 => t!("Choose at least one core."),
                _ => {
                    t!("Choose the logical processors it may use. What it starts gets the same.")
                }
            }));
            out.push(Part::Cores(all, chosen, self.core_at));
            let whole = chosen == all;
            let text = t!("Also each time it starts");
            // All of them is what every program gets anyway.
            out.push(Part::Switch(KEEP, text, keep && !whole, running && !whole));
            let ready = chosen != 0 && self.setting.is_none();
            out.push(Part::Buttons(vec![
                Press::new(APPLY, t!("Apply"), t!("Apply: CPU cores"), ready),
                Press::new(ALL_CORES, t!("Choose all"), t!("Choose all cores"), !whole),
                Press::new(CANCEL, t!("Cancel"), t!("Cancel: CPU cores"), true),
            ]));
        } else {
            let free = self.guards().0.is_none();
            let press = Press::new(CHANGE, t!("Change"), t!("Change CPU cores"), true);
            out.push(head(free.then_some(press)));
            let mut text = cores_text(mask, all);
            if self.state.cores.is_some() {
                text = tf!("{cores}. Set at each start.", cores = text);
            }
            out.push(Part::Words(text, false));
        }
        out.extend(self.cores_note.as_deref().map(gray));
        Some(out)
    }

    /// Sends the choice, or takes it all back with every core.
    fn set_cores(&mut self, mask: u64, keep: bool) {
        let all = self.look.as_ref().and_then(|l| l.cores).map(|c| c.1);
        let mask = Some(mask).filter(|m| all.is_some_and(|all| m & all != all));
        let app = self.app;
        let keep = keep && mask.is_some();
        self.setting = control::ask(&self.shared, OWNER, Job::Cores { app, mask, keep });
        self.cores_note = match self.setting {
            Some(_) => None,
            None => Some(t!("Task Control is not ready. Try again.").into()),
        };
    }

    /// An arrow key on a core. False when it is another key.
    fn step_core(&mut self, vk: VIRTUAL_KEY) -> bool {
        let Some((_, all)) = self.look.as_ref().and_then(|l| l.cores) else {
            return false;
        };
        let cores: Vec<u32> = (0..64).filter(|i| all >> i & 1 == 1).collect();
        let Some(at) = cores.iter().position(|c| *c == self.core_at) else {
            return false;
        };
        let wide = CORES_WIDE as usize;
        let to = match vk {
            VK_LEFT => at.checked_sub(1),
            VK_RIGHT => Some(at + 1),
            VK_UP => at.checked_sub(wide),
            VK_DOWN => Some(at + wide),
            _ => return false,
        };
        if let Some(core) = to.and_then(|to| cores.get(to)) {
            self.core_at = *core;
            self.grab = Some(CORE + core);
        }
        true
    }

    fn activity_card(&self) -> Vec<Part> {
        let mut out = vec![Part::Head(t!("Has used").into(), None)];
        for (last, (icon, name)) in self.activity.iter().zip(ACTIVITIES) {
            if let Some(text) = last_use(*last) {
                out.push(Part::Line(icon, lang::get(name).into(), Ok(text)));
            }
        }
        if out.len() == 1 {
            let text = t!("No use of the network, microphone, camera or location seen so far.");
            out.push(Part::Words(text.into(), true));
        }
        out
    }

    /// The buttons, the state and why something cannot be done. Returns where it ends.
    fn draw_top(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let (guard, no_rule) = self.guards();
        let running = !self.procs.is_empty();
        let s = &self.state;
        let (disabled, blocked) = (s.disabled == Some(true), s.blocked == Some(true));
        let w = (r.w - 24.0) / 4.0;
        let tiles = [
            (
                KILL,
                "close_square",
                t!("End", "verb"),
                running && guard.is_none(),
            ),
            if disabled {
                (DISABLE, "power", t!("Enable"), true)
            } else {
                (
                    DISABLE,
                    "forbidden_circle",
                    t!("Disable"),
                    no_rule.is_none(),
                )
            },
            if blocked {
                (BLOCK, "global", t!("Unblock"), true)
            } else {
                (BLOCK, "wi_fi_off", t!("Block"), no_rule.is_none())
            },
            (MORE, "menu_dots", t!("More"), true),
        ];
        // The state, in words.
        let mut y = r.y + 8.0;
        let marks = state_marks(&self.state);
        let text = if running {
            t!("Running")
        } else {
            t!("Not running")
        };
        let text_w = g.text_width(text, NAME).ceil() + 1.0;
        let at = rect(r.x, y, r.w, 28.0);
        let ink = if running { t.text } else { t.text_secondary };
        g.text(text, rect(r.x, y, text_w, 28.0), NAME, ink, Align::Left);
        draw_marks(g, (r.x + text_w + 10.0, y + 14.0), r.x + r.w, &marks, t);
        let said = marks
            .iter()
            .fold(text.to_string(), |s, m| format!("{s}, {m}"));
        ui.add(Widget::new(TEXTS - 2, Role::Text, at, said));
        y += 36.0;

        for (i, (id, icon, text, enabled)) in tiles.into_iter().enumerate() {
            let at = rect(r.x + i as f32 * (w + 8.0), y, w, 52.0);
            kit::tile(g, ui, id, at, icon, text, enabled, t);
            if let Some(w) = ui.widgets.last_mut() {
                match id {
                    BLOCK => {
                        let name = match blocked {
                            true => t!("Unblock network"),
                            false => t!("Block network"),
                        };
                        w.name = name.into();
                    }
                    MORE => {
                        w.name = t!("More actions").into();
                        w.expanded = Some(ui.menu.as_ref().is_some_and(|m| m.owner == MORE));
                        self.more = at;
                    }
                    _ => {}
                }
            }
        }
        y += 52.0 + 4.0;

        if let Some((_, text)) = self.stored.as_ref().and_then(|s| s.alert.as_ref()) {
            let at = rect(r.x, y + 4.0, r.w, 36.0);
            let fill = faded(t.text, 0.05 + 0.05 * ui.heat(ALERT).min(1.0));
            g.rrect(at, 8.0, Some(fill), edge(t));
            g.icon("bell", rect(at.x + 12.0, at.y + 10.0, 16.0, 16.0), t.text);
            let line = rect(at.x + 40.0, at.y, at.w - 40.0 - 36.0, at.h);
            g.text(text, line, NAME, t.text, Align::Left);
            let go = rect(at.x + at.w - 26.0, at.y + 11.0, 14.0, 14.0);
            g.icon("alt_arrow_right", go, t.text_secondary);
            ui.add(Widget {
                action: ALERT,
                ..Widget::new(
                    ALERT,
                    Role::Button,
                    at,
                    tf!("Show in Alerts: {text}", text = text),
                )
            });
            y += 44.0;
        }

        let why = match (guard, no_rule) {
            (Some(why), _) => Some(tf!(
                "{why}. It cannot be ended, disabled or blocked.",
                why = why
            )),
            (None, Some(why)) => Some(tf!("{why}. It cannot be disabled or blocked.", why = why)),
            _ => None,
        };
        if let Some(why) = why {
            let h = g.paragraph(&why, (r.x, y + 2.0), r.w, SMALL, Some(t.text_secondary));
            ui.add(Widget::new(
                TEXTS - 1,
                Role::Text,
                rect(r.x, y + 2.0, r.w, h),
                why,
            ));
            y += h + 4.0;
        }
        y + 16.0
    }
}

impl Screen for Details {
    fn draw(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        let line = |id: Option<u32>| id.is_some_and(|id| (PROCS..=PROCS + PROC_MASK).contains(&id));
        self.hold = line(ui.hot)
            || ui.keyboard && line(ui.focus)
            || line(ui.menu.as_ref().map(|m| m.owner));
        self.places.clear();
        if let Some(id) = self.grab.take() {
            ui.focus = Some(id);
        }
        let mut y = self.draw_top(g, ui, r, t);
        for (card, parts) in self.cards() {
            let heights: Vec<f32> = parts.iter().map(|p| p.height(g, r.w)).collect();
            // Every part ends with the gap to the next one.
            let h = heights.iter().sum::<f32>() - 4.0;
            let mut at = y;
            for (i, (part, h)) in parts.iter().zip(heights).enumerate() {
                let id = TEXTS + card * CARD + i as u32 * 8;
                let drawn = ui.widgets.len();
                part.draw(g, ui, id, rect(r.x, at, r.w, h), t);
                let own = CARD_IDS..CARD_IDS + CARD_ID_STEP * 16;
                let new = ui.widgets[drawn..].iter().filter(|w| own.contains(&w.id));
                self.places.extend(new.map(|w| (w.id, w.rect)));
                if let Part::Process(p, ..) = part {
                    let place = rect(r.x, at, r.w, h);
                    self.places.push((proc_id(p.key.pid), place));
                }
                at += h;
            }
            y += h + GAP;
        }
        self.height = y + 4.0 - r.y;
    }

    fn on_event(&mut self, ev: &Event) -> bool {
        match *ev {
            Event::Tick | Event::QueryDone => self.update() | self.tick_cards(),
            Event::Action(a) => self.action(a),
            Event::Context { id: MORE, .. } => self.action(MORE),
            Event::Context { id, x, y } => {
                let cmd = self
                    .line_of(id)
                    .and_then(|p| p.open(id, rect(x, y, 0.0, 0.0)));
                self.commands.extend(cmd);
                self.line_of(id).is_some()
            }
            Event::Focus(id) => {
                self.focus = id;
                if let Some(core) = id.and_then(core_of) {
                    self.core_at = core;
                }
                false
            }
            Event::Key { vk, .. } if self.focus.and_then(core_of).is_some() => {
                self.step_core(VIRTUAL_KEY(vk))
            }
            Event::Key { vk, shift, .. } if vk == VK_DELETE.0 => {
                let line = self.focus.and_then(|id| self.line_of(id));
                let cmd = line.and_then(|p| p.end(shift));
                let used = cmd.is_some();
                self.commands.extend(cmd);
                used
            }
            _ => false,
        }
    }

    fn on_reply(&mut self, id: u64, reply: Reply) -> bool {
        if self.extra.iter_mut().any(|c| c.reply(id, &reply)) {
            return true;
        }
        // An answer for the app that was shown before has an ID that is none of these.
        if self.asked == Some(id) {
            self.asked = None;
            if let Reply::App(look) = reply {
                self.look = Some(look);
            }
            if self.ask_again {
                self.ask_look();
            }
            return true;
        }
        if let Some((_, rx)) = self.stored_asked.take_if(|a| a.0 == id) {
            match rx.try_recv() {
                Ok(stored) if reply == Reply::Done => {
                    self.stored = Some(stored);
                    self.stored_failed = None;
                }
                _ => self.stored_failed = Some(Instant::now()),
            }
            return true;
        }
        if self.setting == Some(id) {
            self.setting = None;
            self.cores_note = match reply {
                Reply::Action(r) => {
                    let failed = r.failed.first().map(|(pid, why)| match pid {
                        0 => why.clone(),
                        pid => tf!("Process {pid}: {why}", pid = pid, why = why),
                    });
                    if r.done > 0 || failed.is_none() {
                        self.cores = None;
                        self.grab = Some(CHANGE);
                    }
                    let some = r.done > 0;
                    failed
                        .map(|why| {
                            let why = why.trim_end_matches('.');
                            match some {
                                true => tf!("Some of its processes kept theirs. {why}.", why = why),
                                false => tf!("They were not changed. {why}.", why = why),
                            }
                        })
                        .or(r.note)
                }
                _ => Some(t!("It is not known whether this worked.").into()),
            };
            self.ask_look();
            return true;
        }
        if self.reveal == Some(id) {
            self.reveal = None;
            self.trouble = match reply {
                Reply::Action(r) => r.failed.into_iter().next().map(|f| f.1),
                _ => Some(t!("Windows gave no answer").into()),
            };
            return true;
        }
        false
    }

    fn commands(&mut self) -> Vec<Cmd> {
        take(&mut self.commands)
    }

    fn title(&self) -> Title {
        Title {
            icon: TitleIcon::App {
                app: self.app,
                path: self.meta.path.clone(),
            },
            text: self.meta.name.clone(),
        }
    }

    fn height(&self) -> f32 {
        self.height
    }
}

impl Details {
    /// The process of a line.
    fn line_of(&self, id: u32) -> Option<&Proc> {
        self.tree.find(id.checked_sub(PROCS)?)
    }

    /// Offers an action to each card with a state of its own.
    fn card_action(&mut self, a: u32) -> bool {
        let at = self.places.iter().find(|p| p.0 == a).map(|p| p.1);
        let at = at.unwrap_or_default();
        let guards = self.guards();
        let seen = Seen {
            shared: &self.shared,
            app: self.app,
            meta: &self.meta,
            state: &self.state,
            guards,
            procs: &self.procs,
        };
        let out = &mut self.commands;
        let mut cards = self.extra.iter_mut();
        cards.any(|c| c.action(a, at, &seen, out))
    }

    fn action(&mut self, a: u32) -> bool {
        if (CARD_IDS..CARD_IDS + CARD_ID_STEP * 16).contains(&a) {
            return self.card_action(a);
        }
        let act = |s: &mut Self, verb| s.commands.push(Cmd::Act(s.app, verb));
        const DISABLED: u32 = RuleKind::Disable as u32;
        const NETWORK: u32 = RuleKind::Network as u32;
        const PRIORITY: u32 = RuleKind::Priority as u32;
        const CORES: u32 = RuleKind::Cores as u32;
        const EFFICIENCY: u32 = RuleKind::Efficiency as u32;
        match a {
            KILL => act(self, Verb::Kill),
            DISABLE if self.state.disabled == Some(true) => act(self, Verb::Enable),
            DISABLE => act(self, Verb::Disable),
            BLOCK if self.state.blocked == Some(true) => act(self, Verb::Unblock),
            BLOCK => act(self, Verb::Block),
            MORE => self.commands.push(Cmd::AppMenu {
                app: self.app,
                owner: MORE,
                anchor: self.more,
            }),
            FOLDER => {
                self.reveal = control::ask(&self.shared, OWNER, Job::Reveal(self.app));
                self.trouble = self
                    .reveal
                    .is_none()
                    .then(|| t!("Task Control is not ready").into());
            }
            SEE_ALL => self.all = !self.all,
            ALERT => {
                let alert = self.stored.as_ref().and_then(|s| s.alert.as_ref());
                self.commands.extend(alert.map(|a| Cmd::Alert(a.0)));
            }
            DUMP_STOP => dump::cancel(),
            CHANGE => {
                let Some((mask, all)) = self.look.as_ref().and_then(|l| l.cores) else {
                    return false;
                };
                // Where they differ, all of them is the place to start from.
                let mask = if mask & all == 0 { all } else { mask & all };
                // For an app that does not run, "now" would do nothing.
                let keep = self.state.cores.is_some() || self.procs.is_empty();
                self.cores = Some((mask, keep));
                self.core_at = all.trailing_zeros();
                self.grab = Some(CORE + self.core_at);
                self.cores_note = None;
            }
            CANCEL => {
                self.cores = None;
                self.grab = Some(CHANGE);
            }
            ALL_CORES | KEEP | APPLY => {
                let all = self.look.as_ref().and_then(|l| l.cores).map(|c| c.1);
                let (Some((mask, keep)), Some(all)) = (&mut self.cores, all) else {
                    return false;
                };
                match a {
                    ALL_CORES => *mask = all,
                    KEEP => *keep = !*keep,
                    _ => {
                        let (mask, keep) = (*mask, *keep);
                        self.set_cores(mask, keep);
                    }
                }
            }
            _ if core_of(a).is_some() => {
                if let (Some((mask, _)), Some(core)) = (&mut self.cores, core_of(a)) {
                    *mask ^= 1 << core;
                }
            }
            _ if a == REMOVE + CORES => self.set_cores(u64::MAX, false),
            _ if a == REMOVE + DISABLED => act(self, Verb::Enable),
            _ if a == REMOVE + NETWORK => act(self, Verb::Unblock),
            _ if a == REMOVE + PRIORITY => act(self, Verb::Priority(None)),
            _ if a == REMOVE + EFFICIENCY => act(self, Verb::Efficiency(false)),
            _ if a == AGAIN + DISABLED => act(self, Verb::Disable),
            _ if a == AGAIN + NETWORK => act(self, Verb::Block),
            _ if a >= PROCS => {
                let place = self.places.iter().find(|p| p.0 == a);
                let place = place.map_or(self.more, |p| procs::button(p.1));
                let Some(line) = self.line_of(a) else {
                    return false;
                };
                let cmd = line.open(a, place);
                self.commands.extend(cmd);
            }
            _ => return false,
        }
        true
    }
}

/// The parts no card uses yet, for the gallery.
#[cfg(test)]
pub(super) struct SampleParts;

#[cfg(test)]
impl Screen for SampleParts {
    fn draw(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        let choice =
            |i: u32, text: &str| (CARD_IDS + i, text.to_string(), format!("Choose {text}"));
        let choices = [
            "CPU",
            "25%",
            "10 minutes",
            "Turn on efficiency mode",
            "Tell me",
        ];
        let choices = (0..).zip(choices).map(|(i, text)| choice(i, text));
        // A second without a value in the middle breaks the line.
        let pts = (0..60).map(|i| graph::Pt {
            t: i,
            avg: 60.0 + f64::from((i % 7) as u8),
            peak: 70.0,
            n: u32::from(!(30..35).contains(&i)),
        });
        let parts = [
            Part::Head("Choices and a chart".into(), None),
            Part::Choices(choices.collect()),
            Part::Chart(pts.collect(), "Frames in the last minute".into()),
        ];
        let mut y = r.y;
        for (i, part) in (0..).zip(&parts) {
            let h = part.height(g, r.w);
            part.draw(g, ui, TEXTS + i * 8, rect(r.x, y, r.w, h), t);
            y += h;
        }
    }

    fn on_event(&mut self, _ev: &Event) -> bool {
        false
    }

    fn title(&self) -> Title {
        Title {
            icon: TitleIcon::None,
            text: "Parts".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{Prio, ProcLook, Rule};
    use crate::facts::Facts;
    use crate::recorder::WriterMsg;
    use crate::ui::apps::tests::contrast;
    use crate::ui::gfx::testutil::*;
    use crate::ui::theme::{resolve, Accent, Mode};

    const PATH: &str = r"C:\Apps\Harbor\harbor.exe";

    fn facts(sign: Sign, signer: &str) -> Facts {
        Facts {
            name: "Harbor Browser".into(),
            company: "Claimed Company".into(),
            sign,
            signer: signer.into(),
            ..Facts::default()
        }
    }

    fn key(pid: u32) -> ProcKey {
        ProcKey { pid, start: 1 }
    }

    /// The first process has ID 100 and has started the others.
    fn now(pid: u32) -> ProcNow {
        ProcNow {
            key: key(pid),
            parent: if pid == 100 { 4 } else { 100 },
            app: 1,
            cpu: 310,
            mem_kb: 120 << 10,
            more: None,
        }
    }

    /// A PC with one app, ID 1, that runs with these processes.
    fn pc(path: &str, pids: &[u32]) -> Arc<Shared> {
        let shared = Shared::new(None);
        assert_eq!(lock(&shared.apps).intern(path), 1);
        lock(&shared.apps).set_facts(1, &facts(Sign::Valid, "Harbor Labs LLC"));
        let mut live = lock(&shared.live);
        live.procs = pids.iter().map(|p| (key(*p), 1)).collect();
        live.proc_now = pids.iter().map(|p| now(*p)).collect();
        let mut e = Entry {
            id: 1,
            ..Entry::default()
        };
        for (i, v) in [
            (A_CPU, 1230),
            (A_MEM, 500 << 10),
            (A_DISK_R, 2048),
            (A_NET_RX, 1 << 20),
        ] {
            e.v[i] = v;
            e.mask |= 1 << i;
        }
        live.now = vec![e];
        drop(live);
        shared
    }

    /// With the control thread's end of the channel.
    fn with_control(shared: &Arc<Shared>) -> Receiver<Job> {
        let (tx, rx) = channel();
        shared.control.set(tx).unwrap();
        // Whether it is a game is asked here, and not again while there is no answer.
        assert!(crate::frames::known::ask(shared, 1, true) && rx.try_recv().is_ok());
        rx
    }

    fn look_asked(jobs: &Receiver<Job>) -> Option<u64> {
        match jobs.try_recv().ok()? {
            Job::Asked(id, job) if *job == Job::Look(1) => Some(id),
            other => panic!("{other:?}"),
        }
    }

    fn look(product: &str, procs: &[(u32, &str)]) -> Reply {
        Reply::App(Box::new(FileLook {
            guard: None,
            more: More {
                product: product.into(),
                description: "Opens web pages".into(),
                copyright: "\u{A9} Harbor Labs".into(),
                created: Some(1_790_000_000),
            },
            procs: procs
                .iter()
                .map(|p| ProcLook {
                    key: key(p.0),
                    user: p.1.into(),
                    elevated: None,
                })
                .collect(),
            cores: None,
        }))
    }

    /// Everything the panel says, one text a line, with the buttons in brackets.
    fn said(d: &mut Details) -> String {
        let ui = draw(d, &resolve(Mode::Light, Accent::Teal), 100, None);
        let line = |w: &Widget| match (w.role, w.enabled) {
            (Role::Button, true) => format!("[{}]\n", w.name),
            (Role::Button, false) => format!("[{}: off]\n", w.name),
            _ => format!("{}\n", w.name),
        };
        ui.widgets.iter().map(line).collect()
    }

    #[test]
    fn each_used_disk_is_named_and_system_explains_its_writes() {
        let shared = pc("System", &[4]);
        let disk = |id, name: &str| DeviceInfo {
            id,
            kind: DEV_DISK,
            key: name.into(),
            name: name.into(),
        };
        lock(&shared.live).details.devices =
            vec![disk(5, "Fast"), disk(6, "Large"), disk(7, "Old")];
        type One<'a> = (u32, &'a [(u32, u64, u64)]);
        let second = |t, all: &[One]| {
            let one = |d: &One| DevUse {
                dev: d.0,
                secs: 1,
                apps: d.1.to_vec(),
            };
            lock(&shared.live).ring.push_back(Row {
                t,
                by_dev: pack::encode_use(&all.iter().map(one).collect::<Vec<_>>()),
                ..Row::default()
            });
        };
        second(
            1,
            &[
                (5, &[(1, 0, 4096)]),
                (6, &[(1, 1024, 1024)]),
                (7, &[(2, 9, 9)]),
            ],
        );
        second(2, &[(5, &[(1, 1024, 2048)]), (6, &[]), (7, &[(2, 9, 9)])]);
        let mut d = Details::new(&shared, 1);
        let text = said(&mut d);
        assert!(
            text.contains("Disk: 3.0 KB/s on Fast\nDisk: 0 B/s on Large\n"),
            "{text}"
        );
        assert!(!text.contains("Old"));
        assert!(text.contains("writes many files a little later"));
        second(3, &[]);
        assert!(d.update());
        assert!(said(&mut d).contains("Disk: Not known on Fast"));
        let other = said(&mut Details::new(&pc(PATH, &[100]), 1));
        assert!(!other.contains("a little later"));
    }

    #[test]
    fn the_answer_for_another_look_is_not_shown() {
        let shared = pc(PATH, &[100, 104]);
        let jobs = with_control(&shared);
        let old = Details::new(&shared, 1);
        let late = look_asked(&jobs).unwrap();
        drop(old);
        let mut d = Details::new(&shared, 1);
        let id = look_asked(&jobs).unwrap();
        assert!(said(&mut d).contains("Reading"));
        assert!(!d.on_reply(late, look("Wrong", &[])));
        assert!(d.look.is_none());
        assert!(d.on_reply(id, look("Right", &[(100, "PC\\Me"), (104, "")])));
        let text = said(&mut d);
        assert!(
            text.contains("Product: Right") && !text.contains("Wrong"),
            "{text}"
        );
        assert!(
            text.contains("Runs as: PC\\Me (1), Unknown user (1)"),
            "{text}"
        );
        assert!(!text.contains("Reading"), "{text}");
    }

    #[test]
    fn a_look_is_asked_for_once_at_a_time() {
        let shared = pc(PATH, &[100]);
        let jobs = with_control(&shared);
        let mut d = Details::new(&shared, 1);
        let id = look_asked(&jobs).unwrap();
        for pid in [108, 112] {
            lock(&shared.live).procs.insert(key(pid), 1);
            lock(&shared.live).proc_now.push(now(pid));
            assert!(d.on_event(&Event::Tick));
        }
        assert_eq!(look_asked(&jobs), None);
        d.on_reply(id, look("", &[(100, "Me")]));
        let id = look_asked(&jobs).unwrap();
        d.on_reply(id, Reply::Failed);
        assert_eq!(look_asked(&jobs), None);
        assert!(d.look.is_some(), "what is known stays");
        assert!(!d.on_event(&Event::Tick), "nothing new");
        assert_eq!(look_asked(&jobs), None);
    }

    #[test]
    fn only_a_checked_signature_is_verified() {
        let shared = pc(PATH, &[]);
        let mut d = Details::new(&shared, 1);
        let mut with = |sign, signer: &str| {
            lock(&shared.apps).set_facts(1, &facts(sign, signer));
            d.on_event(&Event::Tick);
            said(&mut d)
        };
        assert!(
            with(Sign::Valid, "Harbor Labs LLC").contains("Publisher: Harbor Labs LLC, Verified")
        );
        for (sign, want) in [
            (Sign::None, "Publisher: Unsigned\n"),
            (Sign::Bad, "Publisher: Signature not valid\n"),
            (Sign::Unknown, "Publisher: Not checked yet\n"),
            (
                Sign::Valid,
                "Publisher: Not named. The app package is signed.\n",
            ),
        ] {
            let text = with(sign, "");
            assert!(text.contains(want), "{text}");
            assert!(!text.contains("Verified") && !text.contains("Publisher: Claimed"));
        }
    }

    #[test]
    fn unknown_is_never_zero() {
        let shared = pc(PATH, &[100]);
        let mut d = Details::new(&shared, 1);
        let text = said(&mut d);
        assert!(
            text.contains("CPU: 12.3%\nMemory: 500 MB\nDisk: 2.0 KB/s\n"),
            "{text}"
        );
        assert!(
            text.contains("Download: 1.0 MB/s\nUpload: 0 B/s\n"),
            "{text}"
        );
        assert!(
            !text.contains("GPU") && text.contains("Not checked yet"),
            "{text}"
        );
        lock(&shared.live).unknown.net = true;
        lock(&shared.live).unknown.gpu_apps.insert(1);
        assert!(d.on_event(&Event::Tick));
        let text = said(&mut d);
        assert!(text
            .contains("Download: Not known\nUpload: Not known\nGPU: Not known\nVRAM: Not known"));
        // It ends while the panel is open, and the last second still has it.
        lock(&shared.live).procs.clear();
        lock(&shared.live).proc_now.clear();
        assert!(d.on_event(&Event::Tick));
        let text = said(&mut d);
        assert!(!text.contains("CPU:") && !text.contains("GPU"), "{text}");
        assert!(
            text.contains("Not running\n") && text.contains("[End: off]"),
            "{text}"
        );
    }

    #[test]
    fn gpu_is_shown_once_it_was_used() {
        let shared = pc(PATH, &[100]);
        let mut e = lock(&shared.live).now[0];
        e.v[A_GPU] = 5;
        e.mask |= 1 << A_GPU;
        lock(&shared.live).ring.push_back(Row {
            apps: pack::encode(&[e], true),
            ..Row::default()
        });
        let names = |d: &Details| d.usage.iter().map(|u| u.0).collect::<Vec<_>>();
        let d = Details::new(&shared, 1);
        assert_eq!(
            names(&d),
            ["CPU", "Memory", "Disk", "Download", "Upload", "GPU"]
        );
        assert_eq!(d.usage[5].1, "0%");
    }

    #[test]
    fn protected_apps_cannot_be_acted_on() {
        let shared = pc("System", &[4]);
        let mut d = Details::new(&shared, 1);
        let text = said(&mut d);
        for want in [
            "[End: off]",
            "[Disable: off]",
            "[Block network: off]",
            "[More actions]",
        ] {
            assert!(text.contains(want), "{want} in {text}");
        }
        assert!(text.contains("has no file. It cannot be ended"), "{text}");
        assert!(
            !text.contains("SHA-256") && text.contains("names no file"),
            "{text}"
        );
        // What only a look at the processes can tell.
        let shared = pc(PATH, &[100]);
        let mut d = Details::new(&shared, 1);
        assert!(said(&mut d).contains("[End]\n[Disable]\n[Block network]"));
        let state = State {
            guard: Some(Guard::Security),
            ..State::default()
        };
        lock(&shared.rules).apps.insert(1, state);
        shared.rules_gen.fetch_add(1, Acquire);
        assert!(d.on_event(&Event::Tick));
        assert!(said(&mut d).contains("[End: off]\n[Disable: off]"));
    }

    #[test]
    fn buttons_ask_for_actions() {
        let shared = pc(PATH, &[100, 104]);
        let mut d = Details::new(&shared, 1);
        let run = |d: &mut Details, a| {
            assert!(d.on_event(&Event::Action(a)));
            match d.commands()[..] {
                [Cmd::Act(1, verb)] => verb,
                ref other => panic!("{other:?}"),
            }
        };
        assert_eq!(run(&mut d, KILL), Verb::Kill);
        assert_eq!(run(&mut d, DISABLE), Verb::Disable);
        assert_eq!(run(&mut d, BLOCK), Verb::Block);
        // The menu of a process opens below its button, and the Delete key works on its line.
        said(&mut d);
        assert!(d.on_event(&Event::Action(PROCS + 104)));
        let place = procs::button(d.places.iter().find(|p| p.0 == PROCS + 104).unwrap().1);
        let menu = Cmd::ProcMenu {
            app: 1,
            key: key(104),
            owner: PROCS + 104,
            anchor: place,
        };
        assert_eq!(d.commands(), [menu]);
        d.on_event(&Event::Focus(Some(PROCS + 104)));
        for (shift, verb) in [
            (false, Verb::KillOne(key(104))),
            (true, Verb::KillTree(key(104))),
        ] {
            let vk = VK_DELETE.0;
            assert!(d.on_event(&Event::Key {
                vk,
                ctrl: false,
                shift
            }));
            assert_eq!(d.commands(), [Cmd::Act(1, verb)]);
        }
        assert!(!d.on_event(&Event::Action(PROCS + 7)), "it is gone");
        d.on_event(&Event::Action(MORE));
        assert!(matches!(
            d.commands()[..],
            [Cmd::AppMenu {
                app: 1,
                owner: MORE,
                ..
            }]
        ));

        ruled(&shared);
        d.on_event(&Event::Tick);
        assert_eq!(
            run(&mut d, DISABLE),
            Verb::Disable,
            "Windows does not have it"
        );
        assert_eq!(run(&mut d, BLOCK), Verb::Unblock);
        for (kind, verb) in [
            (RuleKind::Disable, Verb::Enable),
            (RuleKind::Network, Verb::Unblock),
            (RuleKind::Priority, Verb::Priority(None)),
            (RuleKind::Efficiency, Verb::Efficiency(false)),
        ] {
            assert_eq!(run(&mut d, REMOVE + kind as u32), verb);
        }
        assert_eq!(run(&mut d, AGAIN + RuleKind::Disable as u32), Verb::Disable);
        let text = said(&mut d);
        assert!(
            text.contains("Not in force: another program has removed"),
            "{text}"
        );
        assert!(
            text.contains(r"Taken over from C:\Old\harbor.exe."),
            "{text}"
        );
        assert!(
            text.contains("[Turn on again: Disabled]\n[Remove rule: Disabled]"),
            "{text}"
        );
    }

    #[test]
    fn cores_in_words() {
        assert_eq!(core_numbers(0b1_0000_1111), "0 to 3, 8");
        assert_eq!(core_numbers(0b1011), "0, 1, 3");
        assert_eq!(core_numbers(u64::MAX), "0 to 63");
        assert_eq!(cores_text(0xFFFF, 0xFFFF), "All 16");
        assert_eq!(cores_text(0xF0, 0xFFFF), "4 of 16: 4 to 7");
        assert!(cores_text(0, 0xFFFF).starts_with("Not the same"));
    }

    /// Answers the look that was asked for with these cores.
    fn with_cores(d: &mut Details, jobs: &Receiver<Job>, cores: Option<(u64, u64)>) {
        let id = look_asked(jobs).unwrap();
        let Reply::App(mut look) = look("", &[(100, "Me")]) else {
            unreachable!()
        };
        look.cores = cores;
        assert!(d.on_reply(id, Reply::App(look)));
    }

    #[test]
    fn cores_are_chosen_and_never_none() {
        let shared = pc(PATH, &[100]);
        let jobs = with_control(&shared);
        let mut d = Details::new(&shared, 1);
        with_cores(&mut d, &jobs, Some((0b1111, 0b1111)));
        assert!(said(&mut d).contains("[Change CPU cores]\nAll 4\n"));
        let press = |d: &mut Details, a| assert!(d.on_event(&Event::Action(a)));
        press(&mut d, CHANGE);
        said(&mut d);
        for core in 0..4 {
            press(&mut d, CORE + core);
        }
        let text = said(&mut d);
        for want in ["Choose at least one core.\n", "[Apply: CPU cores: off]"] {
            assert!(text.contains(want), "{text}");
        }
        press(&mut d, CORE + 2);
        press(&mut d, KEEP);
        press(&mut d, APPLY);
        let sent = |jobs: &Receiver<Job>| match jobs.try_recv() {
            Ok(Job::Asked(id, job)) => (id, *job),
            other => panic!("{other:?}"),
        };
        let (id, job) = sent(&jobs);
        let cores = |mask, keep| Job::Cores { app: 1, mask, keep };
        assert_eq!(job, cores(Some(0b100), true));
        // Refused: the choice stays open, and says why.
        let failed = vec![(100, "Access is denied.".to_string())];
        let report = control::Report {
            failed,
            ..Default::default()
        };
        assert!(d.on_reply(id, Reply::Action(report)));
        with_cores(&mut d, &jobs, Some((0b1111, 0b1111)));
        let text = said(&mut d);
        let want = "They were not changed. Process 100: Access is denied.\n";
        assert!(text.contains(want) && d.cores.is_some(), "{text}");
        // Every core is no rule.
        press(&mut d, ALL_CORES);
        press(&mut d, APPLY);
        let (id, job) = sent(&jobs);
        assert_eq!(job, cores(None, false));
        let report = control::Report {
            done: 1,
            ..Default::default()
        };
        assert!(d.on_reply(id, Reply::Action(report)));
        assert!(d.cores.is_none());
        with_cores(&mut d, &jobs, Some((0b1111, 0b1111)));

        // The arrow keys go from core to core; Tab stops at one of them.
        press(&mut d, CHANGE);
        said(&mut d);
        d.on_event(&Event::Focus(Some(CORE)));
        let key = |d: &mut Details, vk: VIRTUAL_KEY| {
            let (ctrl, shift) = (false, false);
            assert!(d.on_event(&Event::Key {
                vk: vk.0,
                ctrl,
                shift
            }));
        };
        key(&mut d, VK_LEFT);
        assert_eq!(d.core_at, 0);
        key(&mut d, VK_RIGHT);
        assert_eq!((d.core_at, d.grab), (1, Some(CORE + 1)));

        // A rule that is there can be taken away.
        press(&mut d, REMOVE + RuleKind::Cores as u32);
        assert_eq!(sent(&jobs).1, cores(None, false));
    }

    #[test]
    fn cores_that_cannot_be_chosen_say_so() {
        let shared = pc(PATH, &[100]);
        let jobs = with_control(&shared);
        let mut d = Details::new(&shared, 1);
        with_cores(&mut d, &jobs, None);
        let text = said(&mut d);
        assert!(text.contains("more than 64 logical processors") && !text.contains("[Change"));
        let shared = pc("System", &[4]);
        let jobs = with_control(&shared);
        let mut d = Details::new(&shared, 1);
        with_cores(&mut d, &jobs, Some((3, 3)));
        let text = said(&mut d);
        assert!(
            text.contains("CPU cores\nAll 2") && !text.contains("[Change"),
            "{text}"
        );
    }

    /// Every kind of rule for the app: one is lost, one is taken over.
    fn ruled(shared: &Shared) {
        let rule = |id, kind, path: &str, origin| Rule {
            id,
            kind,
            path: path.into(),
            value: 1,
            undo: None,
            origin,
            holds: kind != RuleKind::Disable,
        };
        let mut rules = lock(&shared.rules);
        rules.list = vec![
            rule(1, RuleKind::Disable, PATH, None),
            rule(2, RuleKind::Network, r"C:\Old\harbor.exe", None),
            rule(3, RuleKind::Network, &PATH.to_uppercase(), Some(2)),
            rule(4, RuleKind::Priority, PATH, None),
        ];
        let state = State {
            disabled: Some(false),
            blocked: Some(true),
            prio: Some(Prio::BelowNormal),
            paused: true,
            guard: None,
            ..State::default()
        };
        rules.apps.insert(1, state);
        shared.rules_gen.fetch_add(1, Acquire);
    }

    #[test]
    fn stored_facts_come_from_the_database() {
        let dir = std::env::temp_dir().join(format!("taskcontrol-details-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut db = crate::db::open(&dir).unwrap().0.unwrap();
        assert_eq!(
            stored(&mut db, 1).unwrap(),
            Stored::default(),
            "no such app"
        );
        db.insert_app(1, PATH, 5).unwrap();
        let mut f = facts(Sign::Valid, "Harbor Labs LLC");
        (f.version, f.country) = ("1.2.3.4".into(), "US".into());
        (f.sha256, f.mtime) = (Some([0xAB; 32]), 1_790_000_000);
        db.set_facts(1, &f).unwrap();

        let shared = pc(PATH, &[]);
        let (tx, rx) = channel();
        shared.writer.set(tx).unwrap();
        let mut d = Details::new(&shared, 1);
        // All that was asked: the cards ask for theirs too.
        let mut serve = |d: &mut Details, up: bool| {
            let mut asked = 0;
            while let Ok(WriterMsg::Db(job, id)) = rx.try_recv() {
                let reply = if up {
                    job(&mut db).unwrap()
                } else {
                    Reply::Failed
                };
                assert!(d.on_reply(id, reply));
                asked += 1;
            }
            assert!(asked > 0, "nothing was asked");
        };
        assert!(said(&mut d).contains("Reading the rest"));
        serve(&mut d, false);
        let text = said(&mut d);
        assert!(
            !text.contains("Version") && !text.contains("Reading"),
            "{text}"
        );
        // Something new about an app: it is asked again.
        lock(&shared.apps).set_info(1, "Harbor Browser", "Claimed Company");
        d.on_event(&Event::Tick);
        serve(&mut d, true);
        let text = said(&mut d);
        for want in ["Version: 1.2.3.4", "Country: US", &"AB".repeat(16)] {
            assert!(text.contains(want), "{want} in {text}");
        }
        db.close_clean();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_folder_that_does_not_open_says_why() {
        let shared = pc(PATH, &[]);
        let jobs = with_control(&shared);
        let mut d = Details::new(&shared, 1);
        look_asked(&jobs);
        d.on_event(&Event::Action(FOLDER));
        let Ok(Job::Asked(id, job)) = jobs.try_recv() else {
            panic!()
        };
        assert_eq!(*job, Job::Reveal(1));
        let report = control::Report {
            app: 1,
            failed: vec![(0, "The file is gone".into())],
            ..Default::default()
        };
        assert!(d.on_reply(id, Reply::Action(report)));
        assert!(said(&mut d).contains("The folder was not opened: The file is gone"));
    }

    // --- Pictures ---

    /// Draws the panel as the window does, as high as it is, and checks its widgets.
    fn draw(d: &mut Details, t: &Theme, zoom: u32, name: Option<&str>) -> Ui {
        draw_wide(d, t, zoom, 468.0, name)
    }

    fn draw_wide(d: &mut Details, t: &Theme, zoom: u32, w: f32, name: Option<&str>) -> Ui {
        let s = zoom as f32 / 100.0;
        let mut ui = Ui::default();
        let r = rect(16.0, 60.0, w, 700.0);
        let mut high = 800.0;
        for _ in 0..2 {
            let size = (((w + 32.0) * s) as u32, (high * s) as u32);
            let mut g = Gfx::offscreen(size.0, size.1, 96.0 * s).expect("gfx");
            g.begin(t.panel);
            ui.begin();
            Screen::draw(d, &mut g, &mut ui, r, t);
            assert!(!g.end());
            high = r.y + d.height();
            if let Some(name) = name {
                g.save_bmp(&out_dir().join(format!("details-{name}.bmp")));
            }
        }
        for (i, a) in ui.widgets.iter().enumerate() {
            let ar = a.rect;
            assert!(ar.x >= r.x && ar.x + ar.w <= r.x + r.w + 0.01, "{a:?}");
            assert!(
                ar.y >= r.y && ar.y + ar.h <= high && !a.name.is_empty(),
                "{a:?}"
            );
            for b in &ui.widgets[i + 1..] {
                assert_ne!(a.id, b.id, "{a:?} {b:?}");
                let apart = ar.x + ar.w <= b.rect.x + 0.01
                    || b.rect.x + b.rect.w <= ar.x + 0.01
                    || ar.y + ar.h <= b.rect.y + 0.01
                    || b.rect.y + b.rect.h <= ar.y + 0.01;
                assert!(apart, "{a:?} over {b:?}");
            }
        }
        ui
    }

    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn details_visual() {
        let themes = [
            ("light", resolve(Mode::Light, Accent::Teal)),
            ("dark", resolve(Mode::Dark, Accent::Teal)),
            ("contrast", contrast()),
        ];
        for (name, t) in &themes {
            let long = r"C:\Users\Somebody\AppData\Local\Programs\Harbor Browser Preview\Application\140.0.1234.56789\harbor_with_a_long_name.exe";
            let shared = pc(long, &[100, 104, 23_456, 108]);
            let jobs = with_control(&shared);
            lock(&shared.activity).insert(1, [i64::MAX, 1_790_000_000, 0, 0]);
            lock(&shared.live).now[0].v[A_GPU] = 700;
            let mut d = Details::new(&shared, 1);
            draw(&mut d, t, 100, Some(&format!("{name}-reading")));
            let id = look_asked(&jobs).unwrap();
            let users = [(100, r"PC\Somebody"), (104, r"PC\Somebody"), (108, "")];
            d.on_reply(id, look("Harbor Browser", &users));
            d.stored = Some(Stored {
                version: "140.0.1234.56789".into(),
                country: "US".into(),
                sha256: "4392B223CDD48617".repeat(4),
                mtime: Some(1_790_000_000),
                alert: Some((Key::Alert(1), "Harbor is not responding".into())),
            });
            draw(&mut d, t, 100, Some(name));
            draw(&mut d, t, 150, Some(&format!("{name}-150")));

            // A game, now and an hour before.
            let shared = pc(r"D:\Games\Harbor Nights\harbor.exe", &[100]);
            let drive = lock(&shared.apps).intern(r"D:\nowhere\Cloud Drive.exe");
            *lock(&shared.play) = Some(crate::frames::Play {
                app: 1,
                key: ProcKey { pid: 100, start: 1 },
                since: Instant::now(),
                left: None,
                sum: Default::default(),
                stutters: crate::hitch::Summary {
                    secs: 24 * 60,
                    count: 12,
                    longest_ms: 180,
                    blame: Some(crate::hitch::Blame {
                        what: crate::hitch::What::Disk(drive),
                        hits: 9,
                        of: 12,
                        calm: 400,
                    }),
                    ..Default::default()
                },
            });
            let sec = crate::frames::Sec {
                app: 1,
                frames: 143,
                us: 1_000_000,
                slow_us: 11_500,
            };
            for (state, live) in [
                ("now", crate::frames::Live::Now(sec)),
                ("before", crate::frames::Live::Off),
                ("silent", crate::frames::Live::NoFrames(1)),
            ] {
                *lock(&shared.frames) = live;
                let mut d = Details::new(&shared, 1);
                if state != "silent" {
                    d.extra[2] = Box::new(frames::pretend());
                    d.tick_cards();
                }
                draw(&mut d, t, 100, Some(&format!("{name}-game-{state}")));
                if state == "now" {
                    draw(&mut d, t, 150, Some(&format!("{name}-game-150")));
                    // As narrow as the panel of the smallest window.
                    let small = format!("{name}-game-small");
                    draw_wide(&mut d, t, 100, 400.0, Some(&small));
                }
                *lock(&shared.play) = None;
            }

            crate::frames::known::answer(&shared, 1, Some(crate::frames::known::Why::Windows));
            *lock(&shared.frames) = crate::frames::Live::Off;
            let mut d = Details::new(&shared, 1);
            draw(&mut d, t, 100, Some(&format!("{name}-game-known")));

            // Everything at once, unsigned.
            let shared = pc(PATH, &[100, 104]);
            ruled(&shared);
            lock(&shared.apps).set_facts(1, &facts(Sign::Bad, ""));
            let mut d = Details::new(&shared, 1);
            d.all = true;
            draw(&mut d, t, 100, Some(&format!("{name}-rules")));
            let mut d = Details::new(&pc("System", &[4]), 1);
            draw(&mut d, t, 100, Some(&format!("{name}-system")));
        }
    }

    fn waiting(n: u8, answer: Option<crate::freeze::Answer>) -> Details {
        let shared = pc(PATH, &[100]);
        lock(&shared.apps).set_facts(1, &facts(Sign::Valid, "Harbor Labs LLC"));
        lock(&shared.alerts.hung).push(100);
        let mut d = Details::new(&shared, 1);
        let mut card = freeze::Card::default();
        freeze::tests::answered(&mut card, answer);
        d.extra[0] = Box::new(card);
        let mut card = links::Card::default();
        links::tests::open(&mut card, n);
        d.extra[3] = Box::new(card);
        d
    }

    #[test]
    fn the_new_cards_stand_where_they_belong() {
        let text = said(&mut Details::new(&pc(PATH, &[100]), 1));
        assert!(!text.contains("Not responding"), "{text}");
        let shared = pc(PATH, &[100]);
        lock(&shared.alerts.hung).push(100);
        let mut d = Details::new(&shared, 1);
        let text = said(&mut d);
        assert!(
            text.contains("Not responding\n[What is it waiting for?]\nUses now"),
            "{text}"
        );
        // It asks, and shows nothing of the old time once the app responds.
        assert!(d.on_event(&Event::Action(CARD_IDS + 10 * CARD_ID_STEP)));
        assert!(said(&mut d).contains("Asking Windows"));
        lock(&shared.alerts.hung).clear();
        assert!(d.on_event(&Event::Tick));
        assert!(!said(&mut d).contains("Asking"));

        let bar = freeze::tests::waits(2, "Bar", false);
        let mut d = waiting(20, Some(bar));
        let text = said(&mut d);
        for want in [
            "Harbor Browser waits for Bar\n",
            "[Details of Bar]\n[Ask again]",
            "29 connections",
            "[Hide: connections]",
            "[Show all 26: connections]",
            "203.0.113.7: web, internet, 6 times",
        ] {
            assert!(text.contains(want), "{want} in {text}");
        }
        assert!(d.on_event(&Event::Action(CARD_IDS + 10 * CARD_ID_STEP + 1)));
        assert_eq!(d.commands(), [Cmd::Open(crate::ui::screens::Panel::App(2))]);
        assert!(d.on_event(&Event::Action(CARD_IDS + 13 * CARD_ID_STEP + 1)));
        assert!(said(&mut d).contains("198.51.100.19"));
    }

    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn freeze_and_links_visual() {
        let themes = [
            ("light", resolve(Mode::Light, Accent::Teal)),
            ("dark", resolve(Mode::Dark, Accent::Teal)),
            ("contrast", contrast()),
        ];
        for (name, t) in &themes {
            let bar = freeze::tests::waits(2, "Harbor Sync Service", false);
            let mut d = waiting(10, Some(bar));
            draw(&mut d, t, 100, Some(&format!("new-{name}")));
            draw(&mut d, t, 150, Some(&format!("new-{name}-150")));
            // As narrow as the panel of the smallest window.
            draw_wide(&mut d, t, 100, 400.0, Some(&format!("new-{name}-small")));
            let mut d = waiting(0, None);
            draw(&mut d, t, 100, Some(&format!("new-{name}-ask")));
            let mut d = waiting(0, Some(crate::freeze::Answer::Unknown));
            draw(&mut d, t, 100, Some(&format!("new-{name}-unknown")));
        }
    }

    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn totals_visual() {
        for (name, mode) in [("light", Mode::Light), ("dark", Mode::Dark)] {
            let t = resolve(mode, Accent::Teal);
            let mut d = Details::new(&pc(PATH, &[100]), 1);
            d.extra[4] = Box::new(totals::tests::known());
            draw(&mut d, &t, 100, Some(&format!("totals-{name}")));
            draw_wide(
                &mut d,
                &t,
                100,
                400.0,
                Some(&format!("totals-{name}-small")),
            );
        }
    }

    /// What an open panel costs each second. Run it in a release build.
    #[test]
    #[ignore = "measures"]
    fn details_speed() {
        let pids: Vec<u32> = (1..=60).map(|p| p * 4).collect();
        let shared = pc(PATH, &pids);
        let mut d = Details::new(&shared, 1);
        let t = resolve(Mode::Light, Accent::Teal);
        let mut g = Gfx::offscreen(500, 900, 96.0).unwrap();
        let mut ui = Ui::default();
        let us = |from: Instant| from.elapsed().as_secs_f64() * 1e6;
        for all in [false, true] {
            d.all = all;
            let (mut ticks, mut frames) = (vec![], vec![]);
            for i in 0..100 {
                lock(&shared.live).now[0].v[A_CPU] = i;
                let start = Instant::now();
                d.on_event(&Event::Tick);
                ticks.push(us(start));
                g.begin(t.panel);
                ui.begin();
                let start = Instant::now();
                Screen::draw(&mut d, &mut g, &mut ui, rect(16.0, 60.0, 468.0, 800.0), &t);
                frames.push(us(start));
                g.end();
            }
            let (tick, frame) = (median(ticks), median(frames));
            println!("60 processes, listed {all}: tick {tick:.0} us, frame {frame:.0} us");
        }
    }
}
