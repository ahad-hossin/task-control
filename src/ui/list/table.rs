//! The list on the Processes tab: a table with a row for each app, with what it has started, and
//! their processes below it.
//!
//! Rows, search, order and hold are those of `list.rs`; this file says what a row is worth, which
//! columns there are, and what keys and clicks do here. `group.rs` says which process is in which
//! row, `draw.rs` draws, `facts.rs` asks for what the sampler does not know.
//!
//! **Values.** They come with one second, from `ProcNow`: a row is the sum of its processes. Only
//! the energy is known for apps alone, and is split among their processes by use. In the past
//! only the values of apps are known, so there each app is a row.
//!
//! **The right process.** What is selected is a `ProcKey`, not an ID that Windows gives to another
//! process later.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetDoubleClickTime, GetKeyState, VIRTUAL_KEY, VK_CONTROL, VK_DELETE, VK_DOWN, VK_LEFT, VK_NEXT,
    VK_RIGHT, VK_SHIFT,
};

use crate::model::*;
use crate::recorder::{lock, Shared};
use crate::ui::actions::Verb;
use crate::ui::gfx::Rect;
use crate::ui::kit::rect;
use crate::ui::monitor::{
    shown, Layout, Monitor, View, LIST_IDS, LIST_PROCS, LIST_ROWS, LIVE, TWISTS,
};
use crate::ui::procs::Procs;
use crate::ui::screens::{Cmd, Panel};
use crate::ui::timebar::Range;
use crate::ui::widgets::{inside, Event, SEARCH_ID};

use super::{app_of, pid_of, store, Line, RowVm, State as List};
pub use draw::{arrange, draw_head, draw_line, draw_rows};

pub mod draw;
pub mod facts;
pub mod group;

/// Height of a row.
pub const ROW_H: f32 = 28.0;
/// Height of the head.
pub const HEAD_H: f32 = 44.0;
/// The name is never narrower, unless the user makes it so.
const NAME_MIN: f32 = 180.0;
/// Limits for the user.
const WIDTHS: (f32, f32) = (40.0, 800.0);
/// DIPs for a step of an arrow key, and of the wheel.
const STEP: f32 = 8.0;
const NOTCH: f32 = 80.0;

/// Settings: columns with their widths, and "1" while the graph is open.
const COLUMNS_KEY: &str = "process_columns";
const GRAPH_KEY: &str = "process_graph";

const IDS: u32 = LIST_IDS.start + 0x100;
/// The button for the choice of columns.
pub const COLUMNS: u32 = IDS;
/// Opens and closes the graph.
pub const FOLD: u32 = IDS + 1;
const GROUP: u32 = IDS + 2;
const STANDARD: u32 = IDS + 3;
const FIT: u32 = IDS + 4;
const SIDE: u32 = IDS + 5;
/// Plus the column.
const HEAD: u32 = IDS + 0x20;
const SHOW: u32 = IDS + 0x40;
const GRIP: u32 = IDS + 0x60;

/// A column. They stand in this order.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Col {
    Name,
    Status,
    Cpu,
    Mem,
    Disk,
    Read,
    Write,
    Net,
    Down,
    Up,
    Gpu,
    Vram,
    Power,
    Threads,
    Handles,
    Prio,
    Pid,
    User,
    Admin,
    Since,
    Publisher,
    Path,
    Command,
}

use Col::*;

const ALL: [Col; 23] = [
    Name, Status, Cpu, Mem, Disk, Read, Write, Net, Down, Up, Gpu, Vram, Power, Threads, Handles,
    Prio, Pid, User, Admin, Since, Publisher, Path, Command,
];
/// What is there until the user chooses.
const FIRST: [Col; 9] = [Name, Status, Cpu, Mem, Disk, Net, Gpu, Power, Pid];
/// The first of these goes first when there is no room for those of `FIRST`.
const LEAVE: [Col; 6] = [Pid, Power, Status, Gpu, Net, Disk];

impl Col {
    /// Name in the setting. It never changes.
    fn key(self) -> &'static str {
        match self {
            Name => "name",
            Status => "status",
            Cpu => "cpu",
            Mem => "memory",
            Disk => "disk",
            Read => "read",
            Write => "write",
            Net => "net",
            Down => "down",
            Up => "up",
            Gpu => "gpu",
            Vram => "vram",
            Power => "power",
            Threads => "threads",
            Handles => "handles",
            Prio => "priority",
            Pid => "pid",
            User => "user",
            Admin => "admin",
            Since => "since",
            Publisher => "publisher",
            Path => "path",
            Command => "command",
        }
    }

    /// In the head.
    fn name(self) -> &'static str {
        match self {
            Name => t!("Name"),
            Status => t!("Status"),
            Cpu => "CPU",
            Mem => t!("Memory"),
            Disk => t!("Disk"),
            Read => t!("Read"),
            Write => t!("Write"),
            Net => t!("Network"),
            Down => t!("Down"),
            Up => t!("Up"),
            Gpu => "GPU",
            Vram => t!("GPU mem"),
            Power => t!("Power"),
            Threads => t!("Threads"),
            Handles => t!("Handles"),
            Prio => t!("Priority"),
            Pid => "PID",
            User => t!("User"),
            Admin => t!("Admin"),
            Since => t!("Since"),
            Publisher => t!("Publisher"),
            Path => t!("Path"),
            Command => t!("Command line"),
        }
    }

    /// In the menu and for a screen reader.
    fn title(self) -> &'static str {
        match self {
            Read => t!("Disk read"),
            Write => t!("Disk write"),
            Down => t!("Download"),
            Up => t!("Upload"),
            Vram => t!("Graphics memory"),
            Pid => t!("Process ID (PID)"),
            Admin => t!("Administrator rights"),
            Since => t!("Running since"),
            other => other.name(),
        }
    }

    /// Stands at the right of its column.
    fn is_number(self) -> bool {
        self.is_value() || matches!(self, Pid | Since)
    }

    /// A first click puts the highest on top. Text begins with A.
    fn high_first(self) -> bool {
        self.is_number() || self == Prio
    }

    /// A sum, with a total for the PC.
    fn is_value(self) -> bool {
        matches!(
            self,
            Cpu | Mem
                | Disk
                | Read
                | Write
                | Net
                | Down
                | Up
                | Gpu
                | Vram
                | Power
                | Threads
                | Handles
        )
    }

    /// What is worth a word, as on the tabs. `None`: no use of the PC.
    fn measure(self) -> Option<Measure> {
        Some(match self {
            Cpu => Measure::Cpu,
            Mem => Measure::Mem,
            Disk | Read | Write => Measure::Disk,
            Net | Down | Up => Measure::Net,
            Gpu | Vram => Measure::Gpu,
            Power => Measure::Power,
            _ => return None,
        })
    }

    /// This PC has it. A PC without a graphics card has no column for it.
    fn there(self) -> bool {
        self.measure()
            .is_none_or(|m| matches!(m, Measure::Cpu | Measure::Mem) || shown(m))
    }

    /// Only `Facts` knows it.
    fn asks(self) -> bool {
        matches!(self, User | Admin | Command)
    }

    /// Values closer than this look the same and count as equal, or rows would never rest.
    fn step(self) -> u64 {
        match self {
            Cpu | Gpu => 10,
            Mem | Vram => 1 << 10,
            Disk | Read | Write | Net | Down | Up => 10 << 10,
            _ => 1,
        }
    }
}

/// The columns the user has, and the widths that were changed.
#[derive(Clone, PartialEq, Debug)]
pub struct Cols {
    on: Vec<Col>,
    widths: HashMap<Col, f32>,
}

impl Default for Cols {
    fn default() -> Cols {
        Cols {
            on: FIRST.to_vec(),
            widths: HashMap::new(),
        }
    }
}

impl Cols {
    /// Reads what `save` has written. What is not understood is left out.
    fn load(text: &str) -> Cols {
        let mut out = Cols {
            on: vec![Name],
            widths: HashMap::new(),
        };
        for word in text.split_whitespace() {
            let (key, width) = word.split_once(':').unwrap_or((word, ""));
            let Some(col) = ALL.into_iter().find(|c| c.key() == key) else {
                continue;
            };
            if !out.on.contains(&col) {
                out.on.push(col);
            }
            if let Ok(w) = width.parse::<u16>() {
                out.widths
                    .insert(col, f32::from(w).clamp(WIDTHS.0, WIDTHS.1));
            }
        }
        if out.on.len() == 1 {
            out.on = FIRST.to_vec();
        }
        out.on.sort_by_key(|c| *c as u8);
        out
    }

    fn save(&self) -> String {
        let one = |c: &Col| match self.widths.get(c) {
            Some(w) => format!("{}:{}", c.key(), w.round()),
            None => c.key().to_string(),
        };
        self.on.iter().map(one).collect::<Vec<_>>().join(" ")
    }

    /// What is on when nobody has chosen gives way in a narrow window. What was chosen stays, and
    /// the table scrolls sideways.
    fn standard(&self) -> bool {
        self.on == FIRST
    }
}

/// What a process or a row uses and has. In finer units than what is shown: sums stay right.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Vals {
    /// A thousandth of the unit of `A_CPU`.
    cpu: u64,
    mem_kb: u64,
    read: u64,
    write: u64,
    rx: u64,
    tx: u64,
    gpu: u64,
    vram_kb: u64,
    /// mW.
    power: u64,
    threads: u64,
    handles: u64,
}

impl Vals {
    fn of(p: &ProcNow) -> Vals {
        let more = p.more.unwrap_or_default();
        Vals {
            cpu: p.more.map_or(u64::from(p.cpu) * 1000, |m| m.cpu),
            mem_kb: p.mem_kb,
            read: more.read,
            write: more.write,
            rx: more.rx,
            tx: more.tx,
            gpu: more.gpu,
            vram_kb: more.vram_kb,
            power: 0,
            threads: more.threads.into(),
            handles: more.handles.into(),
        }
    }

    /// Of an app at a moment of the past.
    fn past(e: &Entry, secs: u32) -> Vals {
        let each = |i: usize| e.v[i] / u64::from(secs.max(1));
        Vals {
            cpu: e.v[A_CPU] * 1000,
            mem_kb: e.v[A_MEM],
            read: each(A_DISK_R),
            write: each(A_DISK_W),
            rx: each(A_NET_RX),
            tx: each(A_NET_TX),
            gpu: e.v[A_GPU],
            vram_kb: e.v[A_VRAM],
            power: e.v[A_ENERGY] * 100 / u64::from(secs.max(1)),
            threads: 0,
            handles: 0,
        }
    }

    fn add(&mut self, o: &Vals) {
        for (to, from) in [
            (&mut self.cpu, o.cpu),
            (&mut self.mem_kb, o.mem_kb),
            (&mut self.read, o.read),
            (&mut self.write, o.write),
            (&mut self.rx, o.rx),
            (&mut self.tx, o.tx),
            (&mut self.gpu, o.gpu),
            (&mut self.vram_kb, o.vram_kb),
            (&mut self.power, o.power),
            (&mut self.threads, o.threads),
            (&mut self.handles, o.handles),
        ] {
            *to = to.saturating_add(from);
        }
    }

    /// In the unit of the tabs: 0.01%, KiB, bytes per second, 0.1 W or a count.
    fn get(&self, col: Col) -> u64 {
        match col {
            Cpu => ((self.cpu + 500) / 1000).min(10_000),
            Mem => self.mem_kb,
            Disk => self.read.saturating_add(self.write),
            Read => self.read,
            Write => self.write,
            Net => self.rx.saturating_add(self.tx),
            Down => self.rx,
            Up => self.tx,
            Gpu => self.gpu.min(10_000),
            Vram => self.vram_kb,
            Power => (self.power + 50) / 100,
            Threads => self.threads,
            Handles => self.handles,
            _ => 0,
        }
    }
}

/// What a row of the table stands for.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Group {
    pub vals: Vals,
    /// Its processes, as indexes into `State::procs`.
    procs: Vec<usize>,
    /// How many of them are of other apps than the one it is named after.
    pub others: usize,
    /// One of them has a window.
    window: bool,
    /// One of its windows does not answer.
    hung: bool,
    since: i64,
    /// The base priority, when all have the same.
    prio: Option<i32>,
}

/// Why something cannot be told: see `State::value`.
#[derive(Clone, Copy, Default)]
struct Blind {
    net: bool,
    gpu: bool,
    energy: bool,
    /// `ProcNow::more` is not there yet, in the first second.
    more: bool,
}

/// What is moved with the mouse.
#[derive(Clone, Copy)]
enum Drag {
    /// The edge of a column: where it was taken, and how wide the column was.
    Edge(Col, f32, f32),
    /// The bar below: from its left end to the pointer.
    Side(f32),
}

#[derive(Default)]
pub struct State {
    /// This list is the table.
    pub on: bool,
    /// The values are those of now, so there are processes.
    live: bool,
    procs: Vec<ProcNow>,
    places: Vec<group::Place>,
    vals: Vec<Vals>,
    rows: HashMap<u32, Group>,
    blind: Blind,
    /// Apps whose GPU use cannot be read.
    blind_apps: HashSet<u32>,
    windows: HashMap<u32, crate::apps::Shown>,
    /// Of every app with a process: its name, whether it is unsigned, and what the rows need.
    apps: HashMap<u32, (String, bool, group::Kin)>,
    apps_gen: Option<u32>,
    grouped: bool,
    /// The first process of each unsigned app in the open row. Once is enough: such an app can
    /// have started many.
    unsigned: HashSet<ProcKey>,
    /// Width for the longest status, and that it has to be found again.
    status_w: f32,
    pub(super) status_due: bool,

    cols: Cols,
    /// The setting they were read from.
    cols_text: String,
    sort: Sort,
    /// What the window has room for, from left to right after the name: place, width.
    places_x: Vec<(Col, f32, f32)>,
    name_w: f32,
    /// How far the columns are scrolled, and at most.
    side: f32,
    side_most: f32,
    head: Rect,
    bar: Rect,
    drag: Option<Drag>,
    /// A column whose head has just got the focus is scrolled into view.
    reveal: Option<Col>,
    /// The menu of columns is wanted, for this column and at this place.
    menu: Option<(Option<Col>, Option<Rect>)>,
    menu_col: Option<Col>,
    /// This column gets the width of what is in it.
    fit: Option<Col>,

    /// The selected process, if it is not the row that is selected.
    pub picked: Option<ProcKey>,
    /// The widget that the mouse was pressed on, and then that it was clicked.
    press: Option<u32>,
    clicked: Option<u32>,
    last: Option<(u32, Instant)>,

    /// The graph is open for this look at the past, whatever the setting says.
    unfolded: bool,
    /// Range and moment of the other tabs, which this tab has none of without its graph.
    before: Option<(Range, Option<i64>)>,
    facts: facts::Facts,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Sort {
    col: Col,
    /// The highest first, or from A to Z.
    down: bool,
}

impl Default for Sort {
    fn default() -> Sort {
        Sort {
            col: Cpu,
            down: true,
        }
    }
}

pub fn is_on(view: &View) -> bool {
    view.measure == Measure::Procs
}

/// The graph of the tab is one small line.
pub fn folded(m: &Monitor) -> bool {
    let open = |v: &String| v == "1";
    is_on(&m.view)
        && !m.list.table.unfolded
        && !lock(&m.shared.settings).get(GRAPH_KEY).is_some_and(open)
}

/// What the table needs between the search and its rows.
pub fn room(view: &View) -> f32 {
    if is_on(view) {
        HEAD_H
    } else {
        0.0
    }
}

/// `l`, for a page `h` high, without the graph and what belongs to it.
pub fn without_graph(mut l: Layout, h: f32) -> Layout {
    let y = l.headline.y + l.headline.h;
    let none = |r: Rect| rect(r.x, y, r.w, 0.0);
    (l.graph, l.time_labels) = (none(l.graph), none(l.time_labels));
    (l.details, l.time_controls) = (none(l.details), none(l.time_controls));
    l.search.y = y + 4.0;
    l.list.y = l.search.y + l.search.h + 6.0;
    l.list.h = (h - l.list.y).max(0.0);
    l
}

/// Without its graph this tab has no time but now. The other tabs keep theirs.
pub fn only_now(m: &mut Monitor, view: &mut View) {
    let was = is_on(&m.view);
    if is_on(view) {
        let folded = !m.list.table.unfolded
            && lock(&m.shared.settings)
                .get(GRAPH_KEY)
                .is_none_or(|v| v != "1");
        if folded && (view.range, view.pinned) != (LIVE, None) {
            if !was {
                m.list.table.before = Some((view.range, view.pinned));
            }
            (view.range, view.pinned) = (LIVE, None);
        }
    } else if was {
        m.list.table.unfolded = false;
        let before = m.list.table.before.take();
        if let Some(b) = before.filter(|_| (view.range, view.pinned) == (LIVE, None)) {
            (view.range, view.pinned) = b;
        }
    }
}

/// Something leads to a time of this tab, which is on its graph.
pub fn unfold(m: &mut Monitor) {
    m.list.table.unfolded = true;
}

// --- Values ---

/// Takes the processes of the newest second, or with a pinned moment the apps of that. The list
/// gets one entry for each row.
pub(super) fn take_now(m: &mut Monitor) {
    let shared = m.shared.clone();
    let s = &mut m.list;
    let t = &mut s.table;
    t.on = is_on(&m.view);
    if !t.on {
        // Nothing of it is kept while it is not seen.
        if !t.procs.is_empty() {
            (t.procs, t.places, t.vals) = Default::default();
            (t.rows, t.windows, t.apps) = Default::default();
            (t.apps_gen, t.facts) = Default::default();
        }
        return;
    }
    if m.view.pinned != s.snap.at && m.view.pinned.is_some() {
        return; // it is on its way
    }
    t.live = m.view.pinned.is_none();
    t.rows.clear();
    if !t.live {
        t.procs.clear();
        t.places.clear();
        t.vals.clear();
        let unknown = &s.snap.unknown;
        t.blind = Blind {
            net: unknown.net,
            gpu: unknown.gpu,
            energy: unknown.energy,
            more: true,
        };
        t.blind_apps.clone_from(&unknown.gpu_apps);
        for e in &s.snap.apps {
            let vals = Vals::past(e, s.snap.secs);
            let row = Group {
                vals,
                ..Group::default()
            };
            t.rows.insert(e.id, row);
        }
        return;
    }
    let gone;
    let mut energy: HashMap<u32, (u64, u64)>;
    {
        let live = lock(&shared.live);
        t.procs.clone_from(&live.proc_now);
        gone = live.gone.clone();
        let used = live.now.iter().filter(|e| e.v[A_ENERGY] > 0);
        energy = used.map(|e| (e.id, (e.v[A_ENERGY] * 100, 0))).collect();
        t.blind = Blind {
            net: live.unknown.net,
            gpu: live.unknown.gpu,
            energy: live.unknown.energy,
            more: live.proc_now.iter().any(|p| p.more.is_none()),
        };
        t.blind_apps.clone_from(&live.unknown.gpu_apps);
    }
    t.windows.clone_from(&lock(&shared.windows));
    t.note_apps(&shared, &gone);

    t.vals.clear();
    t.vals.extend(t.procs.iter().map(Vals::of));
    // The energy of an app is that of what its processes did.
    let work = |v: &Vals| v.cpu + v.gpu * 1000;
    for (p, v) in t.procs.iter().zip(&t.vals) {
        if let Some(e) = energy.get_mut(&p.app) {
            e.1 += work(v);
        }
    }
    for (p, v) in t.procs.iter().zip(&mut t.vals) {
        if let Some((all, sum)) = energy.get_mut(&p.app) {
            // Each takes its share of what is left, so nothing is lost by rounding.
            let own = work(v);
            let part = u128::from(*all) * u128::from(own) / u128::from((*sum).max(1));
            v.power = part as u64;
            *all -= v.power;
            *sum -= own;
        }
    }

    t.grouped = group::grouped(&shared);
    let windows = t.windows.keys().copied().collect();
    let rule = group::Rule {
        grouped: t.grouped,
        windows: &windows,
        kin: &|app| t.apps.get(&app).map(|a| &a.2),
    };
    t.places = group::places(&t.procs, &gone, &rule);
    for (i, p) in t.procs.iter().enumerate() {
        let row = t.rows.entry(t.places[i].top).or_insert_with(|| Group {
            since: i64::MAX,
            prio: p.more.map(|m| m.prio),
            ..Group::default()
        });
        row.vals.add(&t.vals[i]);
        row.procs.push(i);
        row.others += usize::from(p.app != t.places[i].top);
        let shown = t.windows.get(&p.key.pid);
        row.window |= shown.is_some();
        row.hung |= shown.is_some_and(|w| w.hung);
        row.since = row.since.min(p.key.start);
        row.prio = row.prio.filter(|v| p.more.is_some_and(|m| m.prio == *v));
    }
    let runs: HashSet<ProcKey> = t.procs.iter().map(|p| p.key).collect();
    t.facts.keep(|k| runs.contains(k));
    s.snap.at = None;
    s.snap.apps = (t.rows.iter())
        .map(|(id, row)| {
            let mut e = Entry {
                id: *id,
                ..Entry::default()
            };
            e.v[A_PROCS] = row.procs.len() as u64;
            e
        })
        .collect();
    // The selected one has ended: its row is selected now, and has the focus if it had it.
    if let Some(key) = t.picked.filter(|k| !runs.contains(k)) {
        let held = s.asking || s.used.is_some_and(|t| t.elapsed() < super::HOLD);
        if !held || s.resort {
            t.picked = None;
            if m.focus == Some(LIST_PROCS.start + key.pid) {
                s.grab = s.selected.map(|app| LIST_ROWS.start + app);
            }
        }
    }
}

impl State {
    fn note_apps(&mut self, shared: &Shared, gone: &[ProcNow]) {
        let reg = lock(&shared.apps);
        let changes = reg.changes();
        if self.apps_gen != Some(changes) {
            self.apps_gen = Some(changes);
            self.apps.clear();
        }
        for p in self.procs.iter().chain(gone) {
            self.apps.entry(p.app).or_insert_with(|| {
                let meta = reg.meta(p.app);
                meta.map_or_else(Default::default, |m| {
                    (m.name.clone(), super::unsigned(m), group::Kin::of(m))
                })
            });
        }
    }

    /// The value of a row or a process, `None` while it is not known. `app` is whose it is.
    fn value(&self, col: Col, vals: &Vals, app: u32) -> Option<u64> {
        let b = &self.blind;
        let unknown = match col {
            Net | Down | Up => b.net || b.more && self.live,
            Gpu | Vram => b.gpu || b.more && self.live || self.blind_apps.contains(&app),
            Disk | Read | Write => b.more && self.live,
            Power => b.energy,
            Threads | Handles => b.more,
            _ => false,
        };
        (!unknown).then(|| vals.get(col))
    }

    fn at(&self, key: ProcKey) -> Option<usize> {
        self.procs.iter().position(|p| p.key == key)
    }

    /// What is out of the ordinary with a row, the most important first.
    fn status(&self, row: &RowVm) -> Vec<&'static str> {
        let group = self.rows.get(&row.app);
        let hung = group.is_some_and(|g| g.hung);
        let slow = group.is_some_and(|g| g.procs.iter().any(|&i| self.is_slow(&self.procs[i])));
        let mut out = Vec::new();
        if self.live && group.is_none() {
            return vec![t!("Ended")];
        }
        out.extend(hung.then_some(t!("Not responding")));
        out.extend(super::state_marks(&row.state));
        out.extend(slow.then_some(t!("Efficiency")));
        out
    }

    /// Windows runs it slowly to save power. It has the lowest priority then.
    fn is_slow(&self, p: &ProcNow) -> bool {
        p.more.is_some_and(|m| m.prio <= 4)
            && self.facts.get(p.key).is_some_and(|f| f.slow == Some(true))
    }

    /// What `RowVm::value` is here: that of the column which orders the rows.
    pub(super) fn row_value(&self, app: u32) -> Option<u64> {
        let row = self.rows.get(&app)?;
        self.value(self.sort.col, &row.vals, app)
    }

    /// The measure by which Windows can be the biggest user, if the rows are ordered by one.
    pub(super) fn lead_measure(&self) -> Option<Measure> {
        let col = self.sort.col;
        col.measure().filter(|_| self.sort.down && col != Vram)
    }

    /// All rows together, for the line that stands for several.
    fn sum(&self, apps: impl Iterator<Item = u32>) -> Vals {
        let mut out = Vals::default();
        for row in apps.filter_map(|a| self.rows.get(&a)) {
            out.add(&row.vals);
        }
        out
    }

    /// What a search finds in the rows besides their own name: the programs in it with this in
    /// their name, or a process whose ID begins with it.
    pub(super) fn finds(&self, app: u32, query: &str) -> bool {
        let Some(row) = self.rows.get(&app).filter(|_| self.on) else {
            return false;
        };
        row.procs.iter().map(|&i| &self.procs[i]).any(|p| {
            let name = self.apps.get(&p.app).map_or("", |a| &a.0);
            p.key.pid.to_string().starts_with(query) || name.to_lowercase().contains(query)
        })
    }

    /// What was found in a row by `finds`, such as "Node.js (12)".
    fn found(&self, app: u32, query: &str) -> Option<String> {
        let row = self.rows.get(&app).filter(|_| !query.is_empty())?;
        let mut first: Option<(u32, usize)> = None;
        for p in row.procs.iter().map(|&i| &self.procs[i]) {
            let name = self.apps.get(&p.app).map_or("", |a| &a.0);
            if p.app != app && name.to_lowercase().contains(query) {
                let f = first.get_or_insert((p.app, 0));
                f.1 += usize::from(f.0 == p.app);
            }
        }
        let (app, n) = first?;
        Some(format!("{} ({n})", self.apps.get(&app)?.0))
    }
}

// --- Order ---

/// What rows and processes are ordered by.
#[derive(Default)]
struct Order {
    unknown: bool,
    number: u64,
    text: String,
    name: String,
    /// Two of the same name keep their places too.
    id: u32,
}

impl Order {
    fn cmp(&self, o: &Order, down: bool) -> Ordering {
        let one = (self.number, &self.text).cmp(&(o.number, &o.text));
        self.unknown
            .cmp(&o.unknown)
            .then(if down { one.reverse() } else { one })
            .then_with(|| self.name.cmp(&o.name))
            .then(self.id.cmp(&o.id))
    }
}

impl State {
    /// `rank` is what the column has to be ordered by if its text is not, `words` the text.
    fn order(
        &self,
        (i, app): (Option<usize>, u32),
        vals: &Vals,
        rank: Option<u64>,
        words: impl Fn(Col) -> String,
    ) -> Order {
        let col = self.sort.col;
        let p = i.map(|i| &self.procs[i]);
        let (number, text) = match col {
            Pid => (p.map(|p| p.key.pid.into()), String::new()),
            Since | Prio => (rank, String::new()),
            _ if col.is_value() => {
                let v = self.value(col, vals, app);
                (v.map(|v| (v + col.step() / 2) / col.step()), String::new())
            }
            _ => (Some(0), words(col).to_lowercase()),
        };
        Order {
            unknown: number.is_none() || !col.high_first() && col != Name && text.is_empty(),
            number: number.unwrap_or(0),
            text,
            name: words(Name).to_lowercase(),
            id: p.map_or(app, |p| p.key.pid),
        }
    }

    /// `down` for numbers is the highest first; for text it is from A to Z.
    fn is_down(&self) -> bool {
        self.sort.down == self.sort.col.high_first()
    }

    /// By name the rows are in groups: apps, background, Windows. By a value they are not, so that
    /// what uses the most is at the top.
    pub(super) fn by_type(&self) -> bool {
        self.on && self.sort.col == Name
    }

    /// A process in this row has a window.
    pub(super) fn has_window(&self, app: u32) -> bool {
        self.on && self.rows.get(&app).is_some_and(|r| r.window)
    }

    pub(super) fn sort_rows(&self, rows: &mut Vec<RowVm>) {
        let none = Group::default();
        let key = |r: &RowVm| {
            let row = self.rows.get(&r.app).unwrap_or(&none);
            let single = match row.procs[..] {
                [i] => Some(i),
                _ => None,
            };
            let rank = match self.sort.col {
                Since => (0..i64::MAX)
                    .contains(&row.since)
                    .then_some(row.since as u64),
                _ => row.prio.map(|p| p.max(0) as u64),
            };
            let words = |c| self.row_text(c, r, row);
            let mut key = self.order((single, r.app), &row.vals, rank, words);
            key.id = r.app;
            key
        };
        let mut all: Vec<(Order, RowVm)> = rows.drain(..).map(|r| (key(&r), r)).collect();
        let kind = |r: &RowVm| self.by_type().then_some(r.kind as u8);
        all.sort_by(|a, b| {
            let group = kind(&a.1).cmp(&kind(&b.1));
            group.then_with(|| a.0.cmp(&b.0, self.is_down()))
        });
        rows.extend(all.into_iter().map(|r| r.1));
    }

    /// The processes of a row, each below what has started it, in the order of the rows.
    fn children(&self, app: u32) -> Vec<(ProcNow, u8)> {
        let Some(row) = self.rows.get(&app) else {
            return Vec::new();
        };
        let key = |&i: &usize| {
            let p = &self.procs[i];
            let rank = match self.sort.col {
                Since => Some(p.key.start.max(0) as u64),
                _ => p.more.map(|m| m.prio.max(0) as u64),
            };
            let words = |c| self.proc_text(c, i);
            self.order((Some(i), p.app), &self.vals[i], rank, words)
        };
        let mut all: Vec<(Order, usize)> = row.procs.iter().map(|i| (key(i), *i)).collect();
        all.sort_by(|a, b| a.0.cmp(&b.0, self.is_down()));
        let all: Vec<usize> = all.into_iter().map(|a| a.1).collect();
        let tree = group::tree(&all, &self.places);
        tree.into_iter().map(|(i, d)| (self.procs[i], d)).collect()
    }
}

/// Brings the processes of the open row up to date. With `hold` they keep their place.
pub(super) fn fill(s: &mut List, shared: &Shared, app: u32, hold: bool) {
    if !s.table.on {
        s.procs.update(shared, app, hold);
    } else if hold && !s.procs.lines.is_empty() {
        s.procs.keep_places(shared, &s.table.procs);
    } else {
        let all = s.table.children(app);
        let mut seen = HashSet::from([app]);
        let first = all.iter().map(|c| c.0).filter(|p| seen.insert(p.app));
        let is = |p: &ProcNow| s.table.apps.get(&p.app).is_some_and(|a| a.1);
        s.table.unsigned = first.filter(is).map(|p| p.key).collect();
        s.procs.show(shared, &all);
    }
}

// --- Events ---

impl List {
    /// The line that is selected: that of the process, or of the row.
    pub(super) fn spot(&self) -> Option<usize> {
        let picked = self.table.picked.filter(|_| self.table.on);
        let line = picked.and_then(|key| {
            let here = |l: &Line| matches!(l, Line::Proc(i, _) if self.procs.lines.get(*i).is_some_and(|p| p.key == key));
            self.lines.iter().position(here)
        });
        line.or_else(|| self.line_of(self.selected))
    }

    /// Line and widget of all that the arrow keys go to.
    fn table_stops(&self) -> Vec<(usize, u32)> {
        let one = |(at, line): (usize, &Line)| match line {
            Line::Row(i) => Some((at, LIST_ROWS.start + self.rows[*i].app)),
            Line::Proc(i, _) => {
                let p = self.procs.lines.get(*i)?;
                Some((at, LIST_PROCS.start + p.key.pid))
            }
            Line::Windows => Some((at, super::WINDOWS)),
            _ => None,
        };
        self.lines.iter().enumerate().filter_map(one).collect()
    }

    /// Opens a row, or closes it. One is open at a time.
    fn table_turn(&mut self, shared: &Shared, app: u32, open: bool) {
        let some = |r: &Group| r.procs.len() > 1;
        if open && !self.table.rows.get(&app).is_some_and(some) {
            return;
        }
        if open || self.open == Some(app) {
            self.open = open.then_some(app);
            self.procs = Procs::default();
            if open {
                fill(self, shared, app, false);
            }
        }
        self.selected = Some(app);
        self.table.picked = None;
        self.relist_around(app);
    }

    /// Selects a process of the open row, by the ID of its line.
    fn table_pick(&mut self, pid: u32) {
        let key = self.procs.find(pid).filter(|p| !p.ended()).map(|p| p.key);
        if key.is_some() {
            self.selected = self.open;
            self.table.picked = key;
        }
    }

    /// A search for the ID of a process opens its row.
    pub(super) fn table_find(&mut self, shared: &Shared) {
        let pid = self.search.text.trim().parse::<u32>().ok();
        let t = &self.table;
        let at = pid.and_then(|pid| t.procs.iter().position(|p| p.key.pid == pid));
        let Some(at) = at.filter(|_| t.on) else {
            return;
        };
        let (key, top) = (t.procs[at].key, t.places[at].top);
        self.table_turn(shared, top, true);
        self.selected = Some(top);
        self.table.picked = (self.open == Some(top)).then_some(key);
        self.scroll.y = 0.0;
    }
}

/// `GetDoubleClickTime`
fn double() -> Duration {
    // SAFETY: plain call.
    Duration::from_millis(unsafe { GetDoubleClickTime() }.into())
}

fn shift() -> bool {
    // SAFETY: plain call.
    unsafe { GetKeyState(VK_SHIFT.0.into()) < 0 }
}

fn col_at(base: u32, id: u32) -> Option<Col> {
    id.checked_sub(base)
        .and_then(|i| ALL.get(i as usize).copied())
}

/// Orders the rows by this column, or turns the order around.
fn sort_by(s: &mut List, col: Col) {
    let sort = &mut s.table.sort;
    *sort = Sort {
        col,
        down: sort.col != col || !sort.down,
    };
    s.scroll.y = 0.0;
    s.follow = false;
    (s.changed, s.resort) = (true, true);
}

fn save_cols(m: &mut Monitor) {
    let t = &mut m.list.table;
    t.cols_text = t.cols.save();
    store(&m.shared, COLUMNS_KEY, &t.cols_text);
}

/// What a click, or a key on the selected line, leads to.
fn details(m: &mut Monitor, id: u32) {
    let s = &m.list;
    let app = app_of(id).or_else(|| s.procs.find(pid_of(id)?).map(|p| p.app));
    m.commands.extend(app.map(|app| Cmd::Open(Panel::App(app))));
}

/// Events that mean something else here than in the other lists. `None` for all others.
pub(super) fn on_event(m: &mut Monitor, ev: &Event) -> Option<bool> {
    if !is_on(&m.view) {
        return None;
    }
    let shared = m.shared.clone();
    let (list, focus) = (m.layout.list, m.focus);
    // The action of a click comes at once after it.
    let clicked = m.list.table.clicked.take();
    match *ev {
        Event::Action(id) if app_of(id).or(pid_of(id)).is_some() => {
            // A click selects. A second one, Enter, Space and a screen reader open the details.
            let click = clicked == Some(id);
            let last = m.list.table.last.take();
            if click && last.is_none_or(|(at, t)| at != id || t.elapsed() > double()) {
                m.list.table.last = Some((id, Instant::now()));
                return Some(true);
            }
            details(m, id);
            Some(true)
        }
        Event::Action(id) if TWISTS.contains(&id) => {
            let app = id - TWISTS.start;
            let open = m.list.open != Some(app);
            m.list.table_turn(&shared, app, open);
            m.list.grab = focus.filter(|f| *f == id).map(|_| LIST_ROWS.start + app);
            Some(true)
        }
        Event::Action(a @ (super::END | super::SUSPEND | super::PRIORITY | super::DETAILS)) => {
            let cmd = m.list.command(a);
            m.commands.extend(cmd);
            Some(true)
        }
        Event::Action(FOLD) => {
            let open = folded(m);
            m.list.table.unfolded = false;
            store(&shared, GRAPH_KEY, if open { "1" } else { "0" });
            m.set_view(m.view); // without the graph it is live
            Some(true)
        }
        Event::Action(COLUMNS) => {
            m.list.table.menu = Some((None, None));
            Some(true)
        }
        Event::Action(STANDARD) => {
            m.list.table.cols = Cols::default();
            save_cols(m);
            Some(true)
        }
        Event::Action(FIT) => {
            m.list.table.fit = m.list.table.menu_col;
            Some(true)
        }
        Event::Action(GROUP) => {
            let on = group::grouped(&shared);
            store(&shared, group::GROUP_KEY, if on { "0" } else { "1" });
            let s = &mut m.list;
            (s.open, s.table.picked) = (None, None);
            (s.old, s.resort) = (true, true);
            Some(true)
        }
        Event::Action(id) if col_at(SHOW, id).is_some() => {
            let col = col_at(SHOW, id)?;
            let t = &mut m.list.table;
            match t.cols.on.iter().position(|c| *c == col) {
                Some(at) => _ = t.cols.on.remove(at),
                None => t.cols.on.push(col),
            }
            t.cols.on.sort_by_key(|c| *c as u8);
            save_cols(m);
            Some(true)
        }
        Event::Action(id) if col_at(HEAD, id).is_some() => {
            sort_by(&mut m.list, col_at(HEAD, id)?);
            Some(true)
        }
        Event::Context { id, x, y } => {
            let at = rect(x, y, 0.0, 0.0);
            if let Some(col) = col_at(HEAD, id).or(col_at(GRIP, id)) {
                m.list.table.menu = Some((Some(col), Some(at)));
                return Some(true);
            }
            // Beside the names of the columns too, as in every list of Windows.
            let head = m.list.table.head;
            if id == 0 && inside(head, x, y) {
                m.list.table.menu = Some((None, Some(at)));
                return Some(true);
            }
            let app = app_of(id)?;
            m.commands.push(Cmd::RowMenu {
                app,
                owner: id,
                anchor: at,
            });
            Some(true)
        }
        Event::Filter(app) => {
            take_now(m);
            let t = &m.list.table;
            let at = t.procs.iter().position(|p| p.app == app);
            let own = t.rows.contains_key(&app);
            let top = at.filter(|_| !own).map_or(app, |at| t.places[at].top);
            let key = at.filter(|_| !own).map(|at| t.procs[at].key);
            m.list.search.clear();
            (m.list.changed, m.list.resort) = (true, true);
            super::update(m);
            m.list.table_turn(&shared, top, true);
            // One of Windows is left out unless it is open.
            m.list.open = Some(top);
            m.list.relist();
            m.list.select(top);
            m.list.table.picked = key.filter(|_| m.list.open == Some(top));
            Some(true)
        }
        Event::Focus(id) => {
            let s = &mut m.list;
            s.table.reveal = id.and_then(|id| col_at(HEAD, id));
            if let Some(pid) = id.and_then(pid_of) {
                s.table_pick(pid);
                return Some(true);
            }
            s.table.reveal.map(|_| true)
        }
        Event::Key { vk, ctrl, shift } => key(m, VIRTUAL_KEY(vk), ctrl, shift),
        Event::Wheel { x, y, delta } if m.list.table.side_most > 0.0 && shift() => {
            let t = &mut m.list.table;
            let over = inside(rect(list.x, t.head.y, list.w, list.h + HEAD_H), x, y);
            t.side = (t.side - delta * NOTCH).clamp(0.0, t.side_most);
            over.then_some(true)
        }
        Event::MouseDown { x, y } => mouse_down(m, x, y),
        Event::MouseMove { x, .. } => {
            let t = &mut m.list.table;
            match t.drag? {
                Drag::Edge(col, from, w) => {
                    let w = (w + x - from).round().clamp(WIDTHS.0, WIDTHS.1);
                    t.cols.widths.insert(col, w);
                }
                Drag::Side(grip) => t.side_to(x - grip),
            }
            Some(true)
        }
        Event::MouseUp { x, y } => {
            let over = m.list.line_id(list, x, y);
            let t = &mut m.list.table;
            t.clicked = t.press.take().filter(|id| over == Some(*id));
            end_drag(m)
        }
        Event::MouseLeave => {
            m.list.table.press = None;
            end_drag(m)
        }
        _ => None,
    }
}

fn end_drag(m: &mut Monitor) -> Option<bool> {
    match m.list.table.drag.take()? {
        Drag::Edge(..) => save_cols(m),
        Drag::Side(_) => {}
    }
    Some(true)
}

fn mouse_down(m: &mut Monitor, x: f32, y: f32) -> Option<bool> {
    let list = m.layout.list;
    let id = m.list.line_id(list, x, y);
    let t = &mut m.list.table;
    t.press = id;
    if let Some(col) = t.edge_at(x, y) {
        // A double click on the edge lets the column fit again.
        let id = GRIP + col as u32;
        let last = t.last.replace((id, Instant::now()));
        if last.is_some_and(|(at, since)| at == id && since.elapsed() <= double()) {
            t.last = None;
            t.fit = Some(col);
        } else {
            let w = t.width_of(col);
            t.drag = Some(Drag::Edge(col, x, w));
        }
        return Some(true);
    }
    if t.side_most > 0.0 && inside(t.bar, x, y) {
        let (at, w) = t.thumb();
        let grip = if (at..at + w).contains(&x) {
            x - at
        } else {
            w / 2.0
        };
        t.drag = Some(Drag::Side(grip));
        t.side_to(x - grip);
        return Some(true);
    }
    None
}

fn key(m: &mut Monitor, vk: VIRTUAL_KEY, ctrl: bool, shift: bool) -> Option<bool> {
    let shared = m.shared.clone();
    let (list, focus) = (m.layout.list, m.focus);
    let s = &mut m.list;
    if ctrl || vk == VK_CONTROL {
        return None;
    }
    if let Some(col) = focus.and_then(|id| col_at(GRIP, id)) {
        let step = match vk {
            VK_LEFT => -STEP,
            VK_RIGHT => STEP,
            _ => return None,
        };
        let w = (s.table.width_of(col) + step).clamp(WIDTHS.0, WIDTHS.1);
        s.table.cols.widths.insert(col, w);
        save_cols(m);
        return Some(true);
    }
    let on_line = |id: u32| app_of(id).or(pid_of(id)).is_some() || id == super::WINDOWS;
    let buttons = super::END..=super::ALL_PROCS;
    let in_rows = focus.is_none_or(|id| on_line(id) || buttons.contains(&id));
    let entering = focus == Some(SEARCH_ID) && matches!(vk, VK_DOWN | VK_NEXT);
    if !in_rows && !entering {
        return None;
    }
    let on_row = focus.is_some_and(on_line);
    match vk {
        VK_DELETE if on_row => {
            let cmd = s.command_end(shift);
            m.commands.extend(cmd);
            return Some(true);
        }
        VK_RIGHT | VK_LEFT if on_row => {
            let app = s.selected?;
            let open = vk == VK_RIGHT;
            if s.table.picked.is_some() && open {
                return Some(true);
            }
            if s.table.picked.is_some() || s.open == Some(app) || open {
                s.table_turn(&shared, app, open);
                s.grab = Some(LIST_ROWS.start + app);
            }
            return Some(true);
        }
        _ => {}
    }
    let stops = s.table_stops();
    let lines: Vec<usize> = stops.iter().map(|s| s.0).collect();
    let here = match focus {
        Some(super::WINDOWS) => stops.iter().position(|s| s.1 == super::WINDOWS),
        _ => s.spot().and_then(|at| lines.iter().position(|l| *l == at)),
    };
    let page = ((list.h / ROW_H) as usize).saturating_sub(1).max(1);
    let to = s.goal(vk, &lines, here, page, entering)?;
    let (line, id) = stops[to];
    if let Some(app) = app_of(id) {
        s.select(app);
        s.reveal = false;
    } else if let Some(pid) = pid_of(id) {
        s.table_pick(pid);
    }
    s.grab = Some(id);
    s.follow = true;
    s.used = Some(Instant::now());
    s.scroll.set(list, s.height());
    s.scroll.reveal(s.top(line), s.top(line + 1));
    Some(true)
}

impl List {
    /// The widget of the line at a place of the list, by where the lines are.
    fn line_id(&self, list: Rect, x: f32, y: f32) -> Option<u32> {
        if !inside(crate::ui::parts::row(list), x, y) {
            return None;
        }
        let at = y - list.y + self.scroll.y;
        let stops = self.table_stops();
        let on = |s: &&(usize, u32)| (self.top(s.0)..self.top(s.0 + 1)).contains(&at);
        stops.iter().find(on).map(|s| s.1)
    }

    /// What Delete does: with Shift on a process, for everything it has started too.
    fn command_end(&self, shift: bool) -> Option<Cmd> {
        match self.table.picked {
            Some(key) => self.procs.lines.iter().find(|p| p.key == key)?.end(shift),
            None => self.command(super::END),
        }
    }

    /// What a button does with the selected line.
    fn command(&self, button: u32) -> Option<Cmd> {
        let app = self.selected.filter(|_| self.table.live)?;
        if let Some(key) = self.table.picked {
            let p = self.procs.lines.iter().find(|p| p.key == key)?;
            let one = |verb| Some(Cmd::Act(p.app, verb));
            return match button {
                super::END => p.end(false),
                super::SUSPEND if p.suspended() => one(Verb::ResumeOne(key)),
                super::SUSPEND => one(Verb::SuspendOne(key)),
                super::PRIORITY => None,
                _ => Some(Cmd::Open(Panel::App(p.app))),
            };
        }
        let row = self.rows.iter().find(|r| r.app == app)?;
        Some(match button {
            super::END => Cmd::Act(app, Verb::EndRow),
            super::SUSPEND if row.state.paused => Cmd::Act(app, Verb::Resume),
            super::SUSPEND => Cmd::Act(app, Verb::Suspend),
            super::PRIORITY => Cmd::AppMenu {
                app,
                owner: super::PRIORITY,
                anchor: self.anchor,
            },
            _ => Cmd::Open(Panel::App(app)),
        })
    }
}

#[cfg(test)]
mod tests;
