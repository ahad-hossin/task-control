//! System page: startup apps, services, disks, file locks. S8.
//!
//! Widget IDs and actions from `0x2000_0000`, requests with owner 2: see `screens.rs`.
//!
//! What a tab shows is read when it opens, with F5, after each action, and when the page is seen
//! again after a while; no timer does. Everything that asks Windows runs through `Shared::work`,
//! and an answer for a tab that is not open any more is dropped. The rows show what was read last,
//! never what was wished for.

mod stutter;

use std::cmp::Reverse;
use std::collections::HashMap;
use std::mem::take;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::UI::Input::KeyboardAndMouse::{
    VIRTUAL_KEY, VK_DOWN, VK_END, VK_ESCAPE, VK_F5, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN,
    VK_RIGHT, VK_SPACE, VK_UP,
};

use crate::ai::About;
use crate::lang;
use crate::model::{Measure, ProcKey};
use crate::recorder::{lock, DbJob, Reply, Shared, DEV_DISK};
use crate::setup::plain;
use crate::system::disks::{self, Health, Stored};
use crate::system::locks::{self, Found, Holder};
use crate::system::services::{self, Care, Run, Service};
use crate::system::startup::{self, Item, Source};
use crate::system::Answer;
use crate::ui::actions::Verb;
use crate::ui::axis::Axis;
use crate::ui::dialog::{Dialog, Look};
use crate::ui::fmt;
use crate::ui::gfx::{Align, Gfx, Rect};
use crate::ui::graph::{self, Pt, Scale};
use crate::ui::kit::{self, edge, faded, font, rect};
use crate::ui::parts::{self, BLEED, INDENT, MARGIN, NAME, ROW_H, SMALL};
use crate::ui::screens::{Cmd, Page, Panel, Screen};
use crate::ui::scroll::Scroll;
use crate::ui::theme::Theme;
use crate::ui::widgets::{Event, Menu, MenuItem, Role, TextBox, Ui, Widget, SEARCH_ID};

/// True once `open` gives a page. Then it has an item in the navigation bar.
pub const READY: bool = STARTUP || SERVICES || DISKS || LOCKS;

// Tabs, and one button, that would do nothing yet. True shows them.
/// `startup::list` and `set`: S4.
const STARTUP: bool = true;
/// `services::list`, `start` and `stop`: S5.
const SERVICES: bool = true;
/// `disks::latest` and `space`: S6.
const DISKS: bool = true;
/// `locks::find` and `pick`: S7.
const LOCKS: bool = true;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tab {
    Startup,
    Services,
    Disks,
    Locks,
}

const TABS: [(Tab, &str, bool); 4] = [
    (Tab::Startup, n!("Startup"), STARTUP),
    (Tab::Services, n!("Services"), SERVICES),
    (Tab::Disks, n!("Disks"), DISKS),
    (Tab::Locks, n!("File locks"), LOCKS),
];

const IDS: u32 = 0x2000_0000;
/// Plus the tab.
const TAB: u32 = IDS;
const REFRESH: u32 = IDS + 8;
const CLEAR: u32 = IDS + 9;
/// Opens the menu with what is shown and in which order.
const VIEW: u32 = IDS + 10;
/// The mark that only drivers are shown. It ends that.
const CHIP: u32 = IDS + 11;
const PERIOD: u32 = IDS + 12;
const HELP: u32 = IDS + 13;
const MESSAGE: u32 = IDS + 14;
const NOTE: u32 = IDS + 15;
const BAR: u32 = IDS + 16;
const PATH: u32 = IDS + 17;
const FIND: u32 = IDS + 18;
const PICK_FILE: u32 = IDS + 19;
const PICK_FOLDER: u32 = IDS + 20;
/// Of the selected row.
const MORE: u32 = IDS + 21;
const PATH_CLEAR: u32 = IDS + 22;
/// The button in place of the rows when the search finds nothing.
const RESET: u32 = IDS + 23;
/// The one in place of the rows when they could not be read. It does what `REFRESH` does.
const RETRY: u32 = IDS + 24;
const PAGE_FILE: u32 = IDS + 25;
/// Rows of the menus.
const SORT_BY: u32 = IDS + 0x40;
const KIND_IS: u32 = IDS + 0x50;
const PERIOD_IS: u32 = IDS + 0x60;
/// What the disk cards say: 16 for each.
const CARDS: u32 = IDS + 0x1000;
/// The part of a card that shows or hides the rest.
const UNFOLD: u32 = 15;
/// A row, plus the number that `ids` gives it.
const ROWS: u32 = 0x2400_0000;
/// The switch or button of that row.
const BUTTONS: u32 = 0x2800_0000;
/// Added to that number for `AppIcons`: far from the IDs of apps.
const ICONS: u32 = 0x8000_0000;

/// Not looked at for so many seconds, a page is read again when it is seen.
const OLD: u32 = 30;
const DAY: i64 = 86_400;
/// Most points of a free space graph.
const POINTS: usize = 600;

const SORTS: [&[&str]; 2] = [
    &[n!("On first"), n!("Off first"), n!("Name")],
    &[n!("Name"), n!("Running first")],
];
const KINDS: [&str; 2] = [n!("Services"), n!("Drivers")];
/// `None` is all there is.
const PERIODS: [(&str, Option<i64>); 3] = [
    (n!("30 days"), Some(30 * DAY)),
    (n!("1 year"), Some(365 * DAY)),
    (n!("All"), None),
];

/// Time, free and total bytes of a volume.
type Seen = (i64, u64, u64);

/// What a request was for.
#[derive(Clone, PartialEq, Debug)]
enum Ask {
    /// What the tab shows.
    List(Tab),
    /// Of the volume with this key.
    Space(String),
    /// A startup entry is being switched.
    Switch(u32),
    /// A service is being started or stopped.
    Service(u32, Run),
    /// Which services have to stop before this one.
    Before(u32),
    Pick,
}

/// A row in the list, with its number and its place in what was read.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Line {
    n: u32,
    at: usize,
}

/// The control at the right end of a row.
#[derive(Clone, PartialEq, Debug)]
enum Control {
    None,
    Switch(bool, bool),
    /// Text, and whether it can be used.
    Button(&'static str, bool),
}

/// A row as it is shown.
struct View<'a> {
    name: &'a str,
    /// In gray after the name.
    by: String,
    /// One word in gray before the control. Empty: nothing to say.
    word: &'static str,
    /// The rest in words. Seen when the row is selected, and read out by a screen reader.
    text: String,
    control: Control,
    /// Gray, because nothing can be done with it.
    dim: bool,
}

struct System {
    shared: Arc<Shared>,
    tab: Tab,
    focus: Option<u32>,
    search: TextBox,
    /// `None` until there is an answer.
    startup: Option<Result<Vec<Item>, String>>,
    services: Option<Result<Vec<Service>, String>>,
    disks: Option<Result<Vec<Stored>, String>>,
    found: Option<Result<Found, String>>,
    /// Time, free and total bytes of each volume, by its key.
    space: HashMap<String, Vec<(i64, u64, u64)>>,
    /// The points made of that for the period that is chosen.
    graphs: HashMap<String, Vec<Pt>>,
    path: TextBox,
    asked: Vec<(u64, Ask)>,
    /// How the last action of each tab went, if it failed.
    messages: [String; 4],
    /// Place in `SORTS`, for the first two tabs.
    sort: [usize; 2],
    /// Place in `KINDS`.
    kind: usize,
    /// Place in `PERIODS`.
    period: usize,
    /// Keys of the drives and volumes that show everything.
    open: Vec<String>,
    /// Numbers of the rows, which stay the same when a list is read again.
    ids: HashMap<String, u32>,
    lines: Vec<Line>,
    /// `lines` have to be made again.
    changed: bool,
    scroll: Scroll,
    list: Rect,
    selected: Option<u32>,
    /// Height of what the selected row says in addition.
    extra: f32,
    /// Gets the focus with the next frame.
    grab: Option<u32>,
    reveal: bool,
    /// A menu to open with the next frame.
    menu: Option<u32>,
    /// The service that a dialog asks about, and whether others have to stop before it.
    stopping: Option<(u32, bool)>,
    /// The stutter check as it was last drawn.
    check: crate::stutter::State,
    /// Seconds since the last frame.
    unseen: u32,
    out: Vec<Cmd>,
}

pub fn open(shared: &Arc<Shared>) -> Option<Box<dyn Screen>> {
    let tab = TABS.iter().find(|t| t.2)?.0;
    let mut page = System::new(shared, tab);
    page.load();
    Some(Box::new(page))
}

// --- Words ---

fn source_name(s: &Source) -> &'static str {
    match s {
        Source::RunUser => t!("Registry, only you"),
        Source::RunMachine => t!("Registry, all users"),
        Source::RunMachine32 => t!("Registry, all users, 32-bit"),
        Source::FolderUser => t!("Startup folder, only you"),
        Source::FolderCommon => t!("Startup folder, all users"),
        Source::Task => t!("Scheduled task"),
        Source::Store => t!("Store app"),
    }
}

fn run_name(run: Run) -> &'static str {
    match run {
        Run::Stopped => t!("Stopped"),
        Run::Starting => t!("Starting"),
        Run::Running => t!("Running"),
        Run::Stopping => t!("Stopping"),
        Run::Paused => t!("Paused"),
    }
}

fn start_name(start: u32) -> &'static str {
    match start {
        0 => t!("Starts with the system core"),
        1 => t!("Starts with the system"),
        2 => t!("Automatic"),
        3 => t!("Manual"),
        DISABLED => t!("Disabled"),
        _ => t!("Start type unknown"),
    }
}

/// `SERVICE_DISABLED`.
const DISABLED: u32 = 4;

/// The button of a service in the state `run`, and why it cannot be used.
fn service_button(s: &Service, run: Run) -> (Control, &'static str) {
    let no = |text, why| (Control::Button(text, false), why);
    let yes = |text| (Control::Button(text, true), "");
    match (run, s.care) {
        (Run::Starting | Run::Stopping, _) => (Control::None, ""),
        (Run::Stopped, Care::Never(why)) if s.driver => no(t!("Start"), why),
        (Run::Stopped, _) if s.start == DISABLED => no(t!("Start"), ""),
        (Run::Stopped, _) => yes(t!("Start")),
        (_, Care::Never(why)) => no(t!("Stop"), why),
        _ if !s.can_stop => no(t!("Stop"), t!("It does not accept being stopped now")),
        _ => yes(t!("Stop")),
    }
}

/// The state in words, and whether it is bad news.
fn health_words(h: &Health) -> (String, bool) {
    if !h.known {
        return (t!("This drive does not report its health").into(), false);
    }
    let bits = [
        (disks::FAIL_PREDICTED, t!("Expects to fail soon")),
        (disks::SPARE_LOW, t!("Few spare blocks left")),
        (disks::UNRELIABLE, t!("Unreliable because of errors")),
        (disks::READ_ONLY, t!("Can only be read")),
        (
            disks::BACKUP_FAILED,
            t!("Protection against power loss has failed"),
        ),
    ];
    let bad: Vec<_> = bits
        .iter()
        .filter(|b| h.state & b.0 != 0)
        .map(|b| b.1)
        .collect();
    match (bad.is_empty(), h.state) {
        (true, 0) => (t!("Reports no problem").into(), false),
        (true, _) => (t!("Reports a problem").into(), true),
        _ => (bad.join(". "), true),
    }
}

/// Name and value of each fact about a drive. Unknown is never a number.
fn health_facts(h: &Health) -> [(&'static str, String); 5] {
    let or = |v: Option<String>| v.unwrap_or(t!("Not reported").into());
    let temp = |c: i32| match u64::try_from(c) {
        Ok(c) => fmt::temp(c * 10),
        Err(_) => format!("{c} \u{b0}C"),
    };
    [
        (t!("Temperature"), or(h.temp_c.map(temp))),
        (t!("Life used"), or(h.wear.map(|w| format!("{w}%")))),
        (t!("Hours on"), or(h.hours.map(|h| h.to_string()))),
        (t!("Written"), or(h.written.map(fmt::bytes))),
        (t!("Errors"), or(h.errors.map(|e| e.to_string()))),
    ]
}

fn unix_now() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |d| d.as_secs() as i64)
}

/// The used part of a volume over the last `span` seconds, in 0.01%. It holds until the next look,
/// also while the PC was off, so there are no gaps.
fn used_points(rows: &[(i64, u64, u64)], span: Option<i64>, now: i64) -> Vec<Pt> {
    let from = span.map_or(i64::MIN, |s| now - s);
    let seen = &rows[rows.partition_point(|r| r.0 < from)..];
    let mut out = Vec::new();
    for (i, (t, free, total)) in seen.iter().enumerate() {
        if *total == 0 {
            continue;
        }
        let used = total.saturating_sub(*free) as f64 / *total as f64 * 10_000.0;
        // A look comes every hour. Where one is missing nothing is known, and nothing is drawn.
        let next = seen.get(i + 1).filter(|next| next.0 - t <= 2 * 3600);
        let until = next.map_or(t + 3600, |next| next.0);
        out.push(Pt {
            t: *t,
            avg: used,
            peak: used,
            n: (until - t).clamp(1, i64::from(u32::MAX)) as u32,
        });
    }
    let mut out = graph::downsample(&out, POINTS);
    // The axis is the whole period, also when the first look came later.
    if let (Some(_), Some(first)) = (span, out.first().map(|p| p.t)) {
        if first > from {
            out.insert(
                0,
                Pt {
                    t: from,
                    ..Pt::default()
                },
            );
        }
    }
    out
}

/// True when one of `texts` has `query` in it, without case, as `list::filter` does it.
fn matches(query: &str, texts: &[&str]) -> bool {
    query.is_empty() || texts.iter().any(|t| t.to_lowercase().contains(query))
}

fn startup_key(i: &Item) -> String {
    format!("{:?}\0{}", i.source, i.id)
}

fn service_key(s: &Service) -> String {
    format!("service\0{}", s.id)
}

fn holder_key(k: &ProcKey) -> String {
    format!("process\0{}\0{}", k.pid, k.start)
}

impl System {
    fn new(shared: &Arc<Shared>, tab: Tab) -> System {
        System {
            shared: shared.clone(),
            tab,
            focus: None,
            search: TextBox::default(),
            startup: None,
            services: None,
            disks: None,
            found: None,
            space: HashMap::new(),
            graphs: HashMap::new(),
            path: TextBox::default(),
            asked: Vec::new(),
            messages: Default::default(),
            sort: [0; 2],
            kind: 0,
            period: 0,
            open: Vec::new(),
            ids: HashMap::new(),
            lines: Vec::new(),
            changed: true,
            scroll: Scroll::default(),
            list: Rect::default(),
            selected: None,
            extra: 0.0,
            grab: None,
            reveal: false,
            menu: None,
            stopping: None,
            check: Default::default(),
            unseen: 0,
            out: Vec::new(),
        }
    }

    // --- Questions ---

    /// Runs `job` on a thread of its own.
    fn work(&mut self, ask: Ask, job: impl FnOnce() -> Answer + Send + 'static) {
        let id = Shared::new_id(Page::System.owner());
        self.asked.push((id, ask));
        // Tests answer themselves: a job can change a service or a startup entry of this PC.
        if !cfg!(test) {
            self.shared.work(id, move || Reply::System(job()));
        }
    }

    fn ask_db(&mut self, ask: Ask, job: DbJob) -> bool {
        let id = self.shared.ask_db(Page::System.owner(), job);
        self.asked.extend(id.map(|id| (id, ask)));
        id.is_some()
    }

    /// Reads what the open tab shows. A question that is still open is not asked twice.
    fn load(&mut self) {
        let ask = Ask::List(self.tab);
        if self.asked.iter().any(|a| a.1 == ask) {
            return;
        }
        match self.tab {
            Tab::Startup => self.work(ask, || Answer::Startup(startup::list().map_err(plain))),
            Tab::Services => self.work(ask, || Answer::Services(services::list().map_err(plain))),
            Tab::Disks => {
                let job: DbJob = Box::new(|db| {
                    let all = disks::latest(db.conn())?;
                    Ok(Reply::System(Answer::Disks(all)))
                });
                if !self.ask_db(ask, job) {
                    self.disks = Some(Err(lang::get(NO_HISTORY).into()));
                }
            }
            Tab::Locks => {
                let path = self.path.text.trim().trim_matches('"').to_string();
                if !path.is_empty() {
                    self.work(ask, move || {
                        Answer::Locks(locks::find(&PathBuf::from(path)))
                    });
                }
            }
        }
    }

    fn open_tab(&mut self, tab: Tab) {
        if tab == self.tab {
            return;
        }
        self.tab = tab;
        // Actions go on, and how they went is kept for when their tab is open again.
        self.asked
            .retain(|a| matches!(a.1, Ask::Switch(_) | Ask::Service(..)));
        self.search.clear();
        self.scroll = Scroll::default();
        self.selected = None;
        self.menu = None;
        self.relist();
        self.load();
    }

    fn answer(&mut self, ask: Ask, reply: Reply) -> bool {
        let Reply::System(answer) = reply else {
            let failed = t!("This did not work. Try again.");
            match ask {
                Ask::List(Tab::Startup) => self.startup = Some(Err(failed.into())),
                Ask::List(Tab::Services) => self.services = Some(Err(failed.into())),
                Ask::List(Tab::Disks) => self.disks = Some(Err(lang::get(NO_HISTORY).into())),
                Ask::List(Tab::Locks) => self.found = Some(Err(failed.into())),
                Ask::Space(_) => return false,
                Ask::Switch(_) => self.messages[Tab::Startup as usize] = failed.into(),
                Ask::Service(..) | Ask::Before(_) => {
                    self.messages[Tab::Services as usize] = failed.into();
                }
                Ask::Pick => self.messages[Tab::Locks as usize] = failed.into(),
            }
            self.relist();
            return true;
        };
        match (answer, ask) {
            (Answer::Startup(all), _) => self.startup = Some(all),
            (Answer::Services(all), _) => self.services = Some(all),
            (Answer::Locks(found), _) => self.found = Some(found),
            (Answer::Disks(all), _) => {
                for s in all.iter().filter(|s| s.kind != DEV_DISK) {
                    let key = s.key.clone();
                    let job: DbJob = Box::new(move |db| {
                        let rows = disks::space(db.conn(), &key, 0, i64::MAX)?;
                        Ok(Reply::System(Answer::Space(rows)))
                    });
                    self.ask_db(Ask::Space(s.key.clone()), job);
                }
                self.disks = Some(Ok(all));
            }
            (Answer::Space(rows), Ask::Space(key)) => {
                self.graphs.remove(&key);
                self.space.insert(key, rows);
            }
            (Answer::Dependents(first), Ask::Before(n)) => self.may_stop(n, first),
            (Answer::Picked(path), _) => {
                let Some(path) = path else { return false };
                self.path.text = path.display().to_string();
                self.path.caret = self.path.text.chars().count();
                self.load();
            }
            (Answer::Done(done), ask) => {
                let tab = match ask {
                    Ask::Switch(_) => Tab::Startup,
                    _ => Tab::Services,
                };
                self.messages[tab as usize] = done.err().unwrap_or_default();
                if tab == self.tab {
                    // One that was asked before the end of this action can be older than it.
                    self.asked.retain(|a| a.1 != Ask::List(tab));
                    self.load();
                }
            }
            _ => return false,
        }
        self.relist();
        true
    }

    // --- Rows ---

    fn relist(&mut self) {
        self.changed = true;
    }

    fn number(&mut self, key: String) -> u32 {
        let next = self.ids.len() as u32;
        *self.ids.entry(key).or_insert(next)
    }

    /// Makes the lines from what was read, the search and the order.
    fn build(&mut self) {
        let query = self.search.text.trim().to_lowercase();
        let mut lines: Vec<(usize, String)> = Vec::new();
        match self.tab {
            Tab::Startup => {
                let all = self.startup.as_ref().and_then(|a| a.as_ref().ok());
                let all = all.map_or(&[][..], |a| a);
                let mut hits: Vec<usize> = (0..all.len())
                    .filter(|i| {
                        let a = &all[*i];
                        matches(&query, &[&a.name, &a.publisher, &a.command])
                    })
                    .collect();
                let sort = self.sort[0];
                hits.sort_by_cached_key(|i| {
                    let a = &all[*i];
                    let first = [a.enabled, !a.enabled, true][sort];
                    (Reverse(first), a.name.to_lowercase())
                });
                lines.extend(hits.into_iter().map(|i| (i, startup_key(&all[i]))));
            }
            Tab::Services => {
                let all = self.services.as_ref().and_then(|a| a.as_ref().ok());
                let all = all.map_or(&[][..], |a| a);
                let mut hits: Vec<usize> = (0..all.len())
                    .filter(|i| {
                        let a = &all[*i];
                        a.driver == (self.kind == 1)
                            && matches(&query, &[&a.name, &a.id, &a.about, &a.path])
                    })
                    .collect();
                let sort = self.sort[1];
                hits.sort_by_cached_key(|i| {
                    let a = &all[*i];
                    let first = sort == 0 || a.run != Run::Stopped;
                    (Reverse(first), a.name.to_lowercase())
                });
                lines.extend(hits.into_iter().map(|i| (i, service_key(&all[i]))));
            }
            Tab::Disks => {}
            Tab::Locks => {
                if let Some(Ok(found)) = &self.found {
                    let all = found.holders.iter().enumerate();
                    lines.extend(all.map(|(i, h)| (i, holder_key(&h.key))));
                }
            }
        }
        self.lines = lines
            .into_iter()
            .map(|(at, key)| Line {
                n: self.number(key),
                at,
            })
            .collect();
        // The selected row keeps its place on the screen as far as it can.
        if self.line_of(self.selected).is_none() {
            self.selected = None;
        }
    }

    fn line_of(&self, n: Option<u32>) -> Option<usize> {
        self.lines.iter().position(|l| Some(l.n) == n)
    }

    fn at(&self, n: u32) -> Option<usize> {
        self.line_of(Some(n)).map(|i| self.lines[i].at)
    }

    fn item(&self, n: u32) -> Option<&Item> {
        self.startup.as_ref()?.as_ref().ok()?.get(self.at(n)?)
    }

    fn service(&self, n: u32) -> Option<&Service> {
        self.services.as_ref()?.as_ref().ok()?.get(self.at(n)?)
    }

    fn holder(&self, n: u32) -> Option<&Holder> {
        let found = self.found.as_ref()?.as_ref().ok()?;
        found.holders.get(self.at(n)?)
    }

    /// The state of a service, or what is being done with it.
    fn run_of(&self, n: u32, s: &Service) -> Run {
        let doing = self.asked.iter().find_map(|a| match a.1 {
            Ask::Service(m, run) if m == n => Some(run),
            _ => None,
        });
        doing.unwrap_or(s.run)
    }

    /// Top of line `i` in the list.
    fn top(&self, i: usize) -> f32 {
        let after = self.line_of(self.selected).is_some_and(|s| i > s);
        i as f32 * ROW_H + if after { self.extra } else { 0.0 }
    }

    fn view(&self, line: Line) -> Option<View<'_>> {
        match self.tab {
            Tab::Startup => {
                let i = self.startup.as_ref()?.as_ref().ok()?.get(line.at)?;
                let busy = self.asked.iter().any(|a| a.1 == Ask::Switch(line.n));
                let mut text = source_name(&i.source).to_string();
                if let Some(why) = i.locked {
                    text = format!("{text}. {why}.");
                }
                Some(View {
                    name: &i.name,
                    by: i.publisher.clone(),
                    word: "",
                    text,
                    control: Control::Switch(i.enabled, i.locked.is_none() && !busy),
                    dim: i.locked.is_some(),
                })
            }
            Tab::Services => {
                let s = self.services.as_ref()?.as_ref().ok()?.get(line.at)?;
                let run = self.run_of(line.n, s);
                let (mut control, why) = service_button(s, run);
                let mut text = format!("{}, {}", run_name(run), start_name(s.start));
                if !why.is_empty() {
                    text = format!("{text}. {why}.");
                }
                let dim = matches!(control, Control::Button(_, false));
                if let Control::Button(_, on) = &mut control {
                    *on &= !self.asked.iter().any(|a| a.1 == Ask::Before(line.n));
                }
                // What explains the button; the rest is one step deeper.
                let word = match run {
                    Run::Stopped if s.start == DISABLED => t!("Disabled"),
                    // Most are, and the ring says it.
                    Run::Stopped => "",
                    _ => run_name(run),
                };
                Some(View {
                    name: &s.name,
                    by: String::new(),
                    word,
                    text,
                    control,
                    dim,
                })
            }
            Tab::Disks => None,
            Tab::Locks => {
                let found = self.found.as_ref()?.as_ref().ok()?;
                let h = found.holders.get(line.at)?;
                let mut text = Vec::new();
                if let Some(service) = &h.service {
                    text.push(tf!("Service {service}.", service = service));
                }
                if h.critical {
                    text.push(t!("Windows needs it to run.").into());
                }
                Some(View {
                    name: &h.name,
                    by: tf!("Process {pid}", pid = h.key.pid),
                    word: if h.critical {
                        t!("Needed by Windows")
                    } else {
                        ""
                    },
                    text: text.join(" "),
                    control: match h.critical {
                        true => Control::None,
                        false => Control::Button(t!("End", "verb"), true),
                    },
                    dim: h.critical,
                })
            }
        }
    }

    /// What the selected row says in addition.
    fn more(&self) -> String {
        let Some(n) = self.selected else {
            return String::new();
        };
        let line = self.line_of(Some(n)).map(|i| self.lines[i]);
        let text = line.and_then(|l| self.view(l)).map(|v| v.text);
        let [a, b] = match self.tab {
            Tab::Startup => self.item(n).map(|i| [i.command.clone(), String::new()]),
            Tab::Services => self.service(n).map(|s| [s.about.clone(), s.path.clone()]),
            _ => None,
        }
        .unwrap_or_default();
        let parts = [text.unwrap_or_default(), a, b];
        let parts: Vec<_> = parts.iter().filter(|p| !p.is_empty()).cloned().collect();
        parts.join("\n")
    }

    // --- Actions ---

    /// Does what the switch or button of row `n` says.
    fn use_row(&mut self, n: u32) {
        let line = self.line_of(Some(n)).map(|i| self.lines[i]);
        let Some(control) = line.and_then(|l| self.view(l)).map(|v| v.control) else {
            return;
        };
        self.messages[self.tab as usize].clear();
        match (self.tab, control) {
            (Tab::Startup, Control::Switch(on, true)) => {
                let Some(i) = self.item(n) else { return };
                let (source, id) = (i.source.clone(), i.id.clone());
                self.work(Ask::Switch(n), move || {
                    Answer::Done(startup::set(&source, &id, !on).map_err(plain))
                });
            }
            (Tab::Services, Control::Button(text, true)) if text == t!("Start") => {
                let Some(id) = self.service(n).map(|s| s.id.clone()) else {
                    return;
                };
                self.work(Ask::Service(n, Run::Starting), move || {
                    Answer::Done(services::start(&id))
                });
            }
            (Tab::Services, Control::Button(_, true)) => {
                let Some(id) = self.service(n).map(|s| s.id.clone()) else {
                    return;
                };
                self.work(Ask::Before(n), move || {
                    Answer::Dependents(services::dependents(&id).map_err(plain))
                });
            }
            (Tab::Locks, Control::Button(_, true)) => {
                let Some(key) = self.holder(n).map(|h| h.key) else {
                    return;
                };
                let app = lock(&self.shared.live).procs.get(&key).copied();
                match app {
                    Some(app) => self.out.push(Cmd::Act(app, Verb::KillOne(key))),
                    None => {
                        self.messages[Tab::Locks as usize] =
                            t!("This program is not known or has ended. Search again.").into();
                    }
                }
            }
            _ => {}
        }
    }

    /// Stops service `n`, after asking if that can do harm. `first` have to stop before it.
    fn may_stop(&mut self, n: u32, first: Result<Vec<(String, String)>, String>) {
        let Some(s) = self.service(n) else { return };
        let first = match first {
            Ok(first) => first,
            Err(why) => {
                self.messages[Tab::Services as usize] = why;
                return;
            }
        };
        let mut text = Vec::new();
        if let Care::Warn(why) = s.care {
            text.push(format!("{why}."));
        }
        if !first.is_empty() {
            let names: Vec<_> = first.iter().map(|f| f.1.as_str()).collect();
            text.push(tf!(
                "These need it and stop first: {names}.",
                names = names.join(", ")
            ));
        }
        if text.is_empty() {
            self.stop(n, false);
            return;
        }
        let title = tf!("Stop {name}?", name = s.name);
        self.stopping = Some((n, !first.is_empty()));
        self.out.push(Cmd::Ask(Dialog {
            owner: Page::System.owner(),
            tag: n,
            title,
            text: text.join("\n\n"),
            check: None,
            buttons: vec![
                (t!("Cancel").into(), Look::Plain),
                (t!("Stop").into(), Look::Danger),
            ],
        }));
    }

    fn stop(&mut self, n: u32, with_dependents: bool) {
        let Some(id) = self.service(n).map(|s| s.id.clone()) else {
            return;
        };
        self.work(Ask::Service(n, Run::Stopping), move || {
            Answer::Done(services::stop(&id, with_dependents))
        });
    }

    fn act(&mut self, a: u32) -> bool {
        match a {
            REFRESH | RETRY => self.load(),
            PAGE_FILE => self.out.push(Cmd::Open(Panel::PageFile)),
            PATH_CLEAR => {
                self.grab = Some(PATH);
                self.path.clear();
            }
            CLEAR | RESET => {
                self.grab = Some(SEARCH_ID);
                self.search.clear();
                self.relist();
            }
            VIEW | PERIOD => self.menu = Some(a),
            CHIP => return self.act(KIND_IS),
            FIND => self.find(),
            PICK_FILE | PICK_FOLDER => {
                if self.asked.iter().all(|q| q.1 != Ask::Pick) {
                    self.messages[Tab::Locks as usize].clear();
                    self.work(Ask::Pick, move || {
                        Answer::Picked(locks::pick(a == PICK_FOLDER))
                    });
                }
            }
            _ if stutter::IDS.contains(&a) => return self.act_on_check(a),
            _ if a >= BUTTONS => self.use_row(a - BUTTONS),
            _ if (CARDS..ROWS).contains(&a) && a % 16 == UNFOLD => {
                let i = ((a - CARDS) / 16) as usize;
                let all = self.disks.as_ref().and_then(|d| d.as_ref().ok());
                let Some(key) = all.and_then(|d| d.get(i)).map(|s| s.key.clone()) else {
                    return false;
                };
                match self.open.iter().position(|k| *k == key) {
                    Some(at) => drop(self.open.remove(at)),
                    None => self.open.push(key),
                }
            }
            _ => {
                let of = |from: u32, n: usize| a.checked_sub(from).filter(|i| *i < n as u32);
                if let Some(i) = of(TAB, TABS.len()) {
                    self.open_tab(TABS[i as usize].0);
                } else if let (Some(i), Some(sort)) =
                    (of(SORT_BY, 3), self.sort.get_mut(self.tab as usize))
                {
                    *sort = i as usize;
                    self.scroll.y = 0.0;
                } else if let Some(i) = of(KIND_IS, KINDS.len()) {
                    self.kind = i as usize;
                    self.scroll.y = 0.0;
                } else if let Some(i) = of(PERIOD_IS, PERIODS.len()) {
                    self.period = i as usize;
                    self.graphs.clear();
                } else {
                    return false;
                }
                self.relist();
            }
        }
        true
    }

    fn find(&mut self) {
        self.messages[Tab::Locks as usize].clear();
        // Only the newest path counts.
        self.asked.retain(|a| a.1 != Ask::List(Tab::Locks));
        self.found = None;
        self.relist();
        self.load();
    }

    /// Searches again when a program that was found has ended.
    fn ended(&mut self) -> bool {
        let Some(Ok(found)) = &self.found else {
            return false;
        };
        if self.tab != Tab::Locks || self.asked.iter().any(|a| a.1 == Ask::List(self.tab)) {
            return false;
        }
        let gone = {
            let live = lock(&self.shared.live);
            let gone = |h: &Holder| !h.critical && !live.procs.contains_key(&h.key);
            !live.procs.is_empty() && found.holders.iter().any(gone)
        };
        if gone {
            self.load();
        }
        gone
    }

    // --- Keys ---

    fn select(&mut self, line: usize) {
        self.selected = Some(self.lines[line].n);
        self.grab = self.selected.map(|n| ROWS + n);
        self.reveal = true;
    }

    /// Moves the selection. False when it is none of those keys or there are no rows.
    fn step(&mut self, vk: VIRTUAL_KEY, entering: bool) -> bool {
        let Some(last) = self.lines.len().checked_sub(1) else {
            return self.tab == Tab::Disks && self.scroll.key(vk.0);
        };
        let here = self.line_of(self.selected).filter(|_| !entering);
        let page = ((self.list.h / ROW_H) as usize).saturating_sub(1).max(1);
        let to = match (vk, here) {
            (VK_HOME, _) => 0,
            (VK_END, _) => last,
            (VK_DOWN | VK_NEXT, None) if entering => 0,
            (VK_DOWN, Some(i)) => (i + 1).min(last),
            (VK_NEXT, Some(i)) => (i + page).min(last),
            (VK_UP, Some(i)) => i.saturating_sub(1),
            (VK_PRIOR, Some(i)) => i.saturating_sub(page),
            (VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT, None) => {
                ((self.scroll.y / ROW_H).ceil() as usize).min(last)
            }
            _ => return false,
        };
        self.select(to);
        true
    }

    fn key(&mut self, vk: VIRTUAL_KEY, ev: &Event) -> bool {
        if vk == VK_F5 {
            self.load();
            return true;
        }
        let shown: Vec<Tab> = TABS.iter().filter(|t| t.2).map(|t| t.0).collect();
        let tab = shown
            .iter()
            .position(|t| self.focus == Some(TAB + *t as u32));
        if let Some(i) = tab {
            let n = shown.len();
            let to = match vk {
                VK_LEFT => (i + n - 1) % n,
                VK_RIGHT => (i + 1) % n,
                VK_HOME => 0,
                VK_END => n - 1,
                _ => return self.tab == Tab::Disks && self.scroll.key(vk.0),
            };
            self.open_tab(shown[to]);
            self.grab = Some(TAB + shown[to] as u32);
            return true;
        }
        let in_search = self.focus == Some(SEARCH_ID);
        if vk == VK_ESCAPE && !self.search.text.is_empty() {
            self.search.clear();
            self.scroll.y = 0.0;
            self.relist();
            return true;
        }
        if self.focus == Some(PATH) {
            return match vk {
                VK_RETURN => {
                    self.find();
                    true
                }
                VK_DOWN => self.step(vk, true),
                _ => self.path.on_event(ev),
            };
        }
        if in_search {
            return match vk {
                VK_DOWN | VK_NEXT => self.step(vk, true),
                _ => self.typed(ev),
            };
        }
        let row = self.focus.filter(|f| (ROWS..BUTTONS).contains(f));
        match (vk, row) {
            (VK_RETURN | VK_SPACE, Some(id)) => {
                self.use_row(id - ROWS);
                true
            }
            _ if self.focus.is_none_or(|f| f >= ROWS) => self.step(vk, false),
            _ => false,
        }
    }

    fn typed(&mut self, ev: &Event) -> bool {
        let before = self.search.text.clone();
        let used = self.search.on_event(ev);
        if self.search.text != before {
            self.scroll.y = 0.0;
            self.relist();
        }
        used
    }
}

const NO_HISTORY: &str =
    n!("The history cannot be read now. It may still be opening: try again in a moment.");

// --- Drawing ---

impl Screen for System {
    fn draw(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        if take(&mut self.unseen) >= OLD && self.tab != Tab::Locks {
            self.load();
        }
        if take(&mut self.changed) {
            self.build();
        }
        if let Some(id) = self.grab.take() {
            ui.focus = Some(id);
            ui.keyboard |= id != SEARCH_ID;
        }
        let (x, w) = (r.x + MARGIN, (r.w - 2.0 * MARGIN).max(0.0));
        self.draw_tabs(g, ui, rect(x, r.y + 8.0, w, 32.0), t);
        let mut y = r.y + 52.0;
        let line = rect(x, y, w, parts::SEARCH_H);
        y = match self.tab {
            Tab::Startup | Tab::Services => self.draw_search(g, ui, line, t),
            Tab::Disks => self.draw_period(g, ui, rect(x, y, w, 28.0), t),
            Tab::Locks => self.draw_path(g, ui, line, t),
        } + 8.0;
        if self.has_check() {
            y = self.draw_check(g, ui, (x, y + 4.0, w), t) + 12.0;
        }
        let help = match self.tab {
            Tab::Startup => t!("A change counts from your next sign-in. Policies and other hidden places to start from are not listed."),
            Tab::Services if self.has_check() => "",
            Tab::Services => t!("Windows starts an automatic service again when the PC restarts."),
            Tab::Disks => "",
            Tab::Locks => "",
        };
        let message = self.messages[self.tab as usize].clone();
        for (id, text, weight, ink) in [
            (HELP, help, 400, t.text_secondary),
            (MESSAGE, message.as_str(), 500, t.text),
        ] {
            if !text.is_empty() {
                let h = g.paragraph(text, (x, y), w, font(13, weight), Some(ink));
                ui.add(Widget::new(id, Role::Text, rect(x, y, w, h), text));
                y += h + 8.0;
            }
        }
        self.list = rect(x, y, w, (r.y + r.h - y).max(0.0));
        if let Some((title, text, button)) = self.note() {
            parts::say(g, ui, NOTE, self.list, (&title, &text), button, t);
            self.scroll.set(self.list, 0.0);
            return;
        }
        let found = self.found.as_ref().and_then(|f| f.as_ref().ok());
        if let Some(found) = found.filter(|_| self.tab == Tab::Locks) {
            let text = found.words();
            let h = g.paragraph(&text, (x, y + 4.0), w, NAME, Some(t.text));
            ui.add(Widget::new(NOTE, Role::Text, rect(x, y + 4.0, w, h), text));
            self.list.y += h + 12.0;
            self.list.h = (self.list.h - h - 12.0).max(0.0);
        }
        if self.tab == Tab::Disks {
            self.draw_disks(g, ui, t);
        } else {
            self.draw_lines(g, ui, t);
        }
        self.scroll.draw(g, ui, BAR, t);
    }

    fn on_event(&mut self, ev: &Event) -> bool {
        match *ev {
            Event::Tick => {
                self.unseen += 1;
                let check = self.check_changed();
                self.ended() || check
            }
            Event::Action(a) => self.act(a),
            Event::Answer { tag, button, .. } => {
                let asked = self.stopping.take().filter(|s| s.0 == tag && button == 1);
                if let Some((n, with_dependents)) = asked {
                    self.stop(n, with_dependents);
                }
                asked.is_some()
            }
            Event::Focus(id) => {
                self.focus = id;
                let row = id
                    .filter(|id| (ROWS..BUTTONS).contains(id))
                    .map(|id| id - ROWS);
                let button = id.filter(|id| *id >= BUTTONS).map(|id| id - BUTTONS);
                self.selected = row.or(button).or(self.selected);
                true
            }
            Event::Key { vk, .. } => self.key(VIRTUAL_KEY(vk), ev),
            Event::Char(_) if self.focus == Some(SEARCH_ID) => self.typed(ev),
            Event::Char(_) if self.focus == Some(PATH) => self.path.on_event(ev),
            Event::Wheel { .. }
            | Event::MouseDown { .. }
            | Event::MouseMove { .. }
            | Event::MouseUp { .. }
            | Event::MouseLeave => self.scroll.on_event(ev),
            _ => false,
        }
    }

    fn on_reply(&mut self, id: u64, reply: Reply) -> bool {
        let Some(i) = self.asked.iter().position(|a| a.0 == id) else {
            return false;
        };
        let ask = self.asked.remove(i).1;
        self.answer(ask, reply)
    }

    fn look_for(&mut self, about: &About, name: &str) {
        let (tab, kind) = match about {
            About::Startup(_) => (Tab::Startup, 0),
            About::Service(_) => (Tab::Services, 0),
            About::Driver(_) => (Tab::Services, 1),
            About::App(_) | About::Event(_) => return,
        };
        self.open_tab(tab);
        self.kind = kind;
        self.search.clear();
        for c in name.chars() {
            self.search.on_event(&Event::Char(c));
        }
        self.scroll.y = 0.0;
        self.relist();
    }

    fn commands(&mut self) -> Vec<Cmd> {
        take(&mut self.out)
    }
}

impl System {
    /// What is said in place of the list: title, text and a button.
    #[allow(clippy::type_complexity)]
    fn note(&self) -> Option<(String, String, Option<(u32, &'static str)>)> {
        let say = |title: &str, text: &str| Some((title.into(), text.into(), None));
        let failed = |title: &str, why: &String| {
            Some((title.into(), why.clone(), Some((RETRY, t!("Try again")))))
        };
        match self.tab {
            Tab::Startup | Tab::Services => {
                let (reading, state) = match self.tab {
                    Tab::Startup => (
                        t!("Reading startup apps\u{2026}"),
                        self.startup.as_ref().map(|a| a.as_ref().map(Vec::len)),
                    ),
                    _ => (
                        t!("Reading services\u{2026}"),
                        self.services.as_ref().map(|a| a.as_ref().map(Vec::len)),
                    ),
                };
                match state {
                    None => say(reading, ""),
                    Some(Err(why)) if self.tab == Tab::Startup => failed(t!("Startup apps cannot be read now"), why),
                    Some(Err(why)) => failed(t!("Services cannot be read now"), why),
                    Some(Ok(0)) if self.tab == Tab::Startup => {
                        say(t!("Nothing starts when you sign in"), "")
                    }
                    Some(Ok(0)) => say(t!("Windows lists no services"), ""),
                    Some(Ok(_)) if self.lines.is_empty() => {
                        let query = self.search.text.trim();
                        Some((
                            tf!("Nothing matches \u{201C}{query}\u{201D}", query = query),
                            String::new(),
                            Some((RESET, t!("Clear search"))),
                        ))
                    }
                    _ => None,
                }
            }
            Tab::Disks => match &self.disks {
                None => say(t!("Reading what is known about your disks\u{2026}"), ""),
                Some(Err(why)) => failed(t!("Disks cannot be read now"), why),
                Some(Ok(all)) if all.is_empty() => say(
                    t!("Nothing is known yet"),
                    t!("Disks are read a minute after the start, then every hour."),
                ),
                _ => None,
            },
            Tab::Locks if self.asked.iter().any(|a| a.1 == Ask::List(Tab::Locks)) => say(
                t!("Searching\u{2026}"),
                t!("This can take half a minute for a large folder."),
            ),
            Tab::Locks => match &self.found {
                None => say(
                    t!("What keeps a file in use?"),
                    t!("Choose a file or folder that cannot be deleted, moved or changed. You see which programs have it open."),
                ),
                Some(Err(why)) => say(why, ""),
                Some(Ok(_)) => None,
            },
        }
    }

    fn draw_tabs(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        let mut x = r.x;
        for (tab, name, _) in TABS.iter().filter(|t| t.2) {
            let id = TAB + *tab as u32;
            x = parts::tab(g, ui, id, (x, r.y), (lang::get(name), *tab == self.tab), t);
        }
        if self.tab != Tab::Locks {
            let at = rect(r.x + r.w - 32.0, r.y, 32.0, 32.0);
            kit::icon_button(g, ui, REFRESH, at, ("refresh", 18.0), t!("Read again"), t);
        }
    }

    /// A choice with its right end at `end`. Returns where it begins.
    #[allow(clippy::too_many_arguments)]
    fn draw_choice(
        &mut self,
        g: &mut Gfx,
        ui: &mut Ui,
        id: u32,
        (end, y): (f32, f32),
        name: &str,
        (all, chosen, first): (&[&'static str], usize, u32),
        t: &Theme,
    ) -> f32 {
        let text = lang::get(all[chosen]);
        let w = kit::choice_width(g, text);
        let r = rect(end - w, y, w, 28.0);
        kit::choice(g, ui, id, r, text, format!("{name}, {text}"), t);
        if self.menu == Some(id) {
            self.menu = None;
            let items = all.iter().enumerate();
            let items = items
                .map(|(i, s)| MenuItem::new(lang::get(s), first + i as u32).checked(i == chosen));
            ui.open_menu(Menu {
                owner: id,
                anchor: r,
                items: items.collect(),
            });
        }
        r.x
    }

    /// Search box, kind and order. Returns the lower end.
    fn draw_search(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let tab = self.tab as usize;
        // The services can be filtered too; the startup apps only have an order.
        let order = lang::get(SORTS[tab][self.sort[tab]]);
        let (label, name) = match self.tab {
            Tab::Services => (t!("Filter").to_string(), t!("Filter and order").to_string()),
            _ => (
                tf!("Sort by: {order}", order = order),
                tf!("Sort by, {order}", order = order),
            ),
        };
        let w = kit::choice_width(g, &label);
        let view = rect(r.x + r.w - w, r.y + 2.0, w, 28.0);
        kit::choice(g, ui, VIEW, view, &label, name, t);
        if self.menu == Some(VIEW) {
            self.menu = None;
            let choices = |all: &[&'static str], chosen: usize, first: u32| {
                let all = all.iter().enumerate();
                all.map(|(i, s)| MenuItem::new(lang::get(s), first + i as u32).checked(i == chosen))
                    .collect::<Vec<_>>()
            };
            let mut items = Vec::new();
            if self.tab == Tab::Services {
                items.push(MenuItem::note(t!("Show")));
                items.extend(choices(&KINDS, self.kind, KIND_IS));
                items.push(MenuItem::separator());
            }
            items.push(MenuItem::note(t!("Sort by")));
            items.extend(choices(SORTS[tab], self.sort[tab], SORT_BY));
            ui.open_menu(Menu {
                owner: VIEW,
                anchor: view,
                items,
            });
        }
        let field = rect(r.x, r.y, (view.x - parts::GAP - r.x).max(0.0), r.h);
        let words = ("magnifier", t!("Search"), t!("Search"));
        parts::field(g, ui, SEARCH_ID, field, &self.search, words, CLEAR, t);
        if self.tab != Tab::Services || self.kind == 0 {
            return r.y + r.h;
        }
        // What is filtered says so, and one click ends it.
        let at = (r.x, r.y + r.h + 8.0, r.x + r.w);
        parts::chip(g, ui, (CHIP, CHIP), at, lang::get(KINDS[self.kind]), t);
        at.1 + 28.0
    }

    /// The way to the page file, and the period while a graph is shown.
    fn draw_period(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let all = self.disks.as_ref().and_then(|d| d.as_ref().ok());
        let volume = |s: &Stored| s.kind != DEV_DISK && self.open.contains(&s.key);
        let text = t!("Virtual memory");
        let w = kit::button_width(g, text);
        let at = rect(r.x, r.y, w, 28.0);
        kit::button(g, ui, PAGE_FILE, at, text, Look::Plain, true, t);
        if !all.is_some_and(|d| d.iter().any(volume)) {
            return r.y + r.h + 8.0;
        }
        let r = rect(r.x + w + 8.0, r.y, r.w - w - 8.0, r.h);
        let names = PERIODS.map(|p| p.0);
        let of = (&names[..], self.period, PERIOD_IS);
        let end = (r.x + r.w, r.y);
        let x = self.draw_choice(g, ui, PERIOD, end, t!("Period of the graphs"), of, t);
        let at = rect(r.x, r.y, x - 8.0 - r.x, r.h);
        let text = t!("Graphs of used space");
        g.text(text, at, font(13, 400), t.text_secondary, Align::Right);
        ui.add(Widget::new(HELP, Role::Text, at, text));
        r.y + r.h + 8.0
    }

    /// Path and the buttons that go with it. Returns the lower end.
    fn draw_path(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let w = kit::button_width(g, t!("Find"));
        let at = rect(r.x + r.w - w, r.y, w, r.h);
        let can = !self.path.text.trim().is_empty();
        kit::button(g, ui, FIND, at, t!("Find"), Look::Main, can, t);
        let field = rect(r.x, r.y, r.w - w - 8.0, r.h);
        let words = ("file", t!("File or folder"), t!("File or folder"));
        parts::field(g, ui, PATH, field, &self.path, words, PATH_CLEAR, t);
        let picking = self.asked.iter().any(|a| a.1 == Ask::Pick);
        let mut x = r.x;
        for (id, text) in [
            (PICK_FILE, t!("Choose file")),
            (PICK_FOLDER, t!("Choose folder")),
        ] {
            let w = kit::button_width(g, text);
            let at = rect(x, r.y + r.h + 8.0, w, 28.0);
            kit::button(g, ui, id, at, text, Look::Plain, !picking, t);
            x += w + 8.0;
        }
        r.y + r.h + 36.0
    }

    fn draw_lines(&mut self, g: &mut Gfx, ui: &mut Ui, t: &Theme) {
        let r = self.list;
        let more = self.more();
        let (mx, mw) = (r.x + INDENT, r.w - INDENT);
        self.extra = match more.is_empty() {
            true => 0.0,
            false => g.paragraph(&more, (0.0, 0.0), mw, font(13, 400), None) + 12.0,
        };
        let height = self.lines.len() as f32 * ROW_H + self.extra;
        self.scroll.set(r, height);
        if take(&mut self.reveal) {
            if let Some(i) = self.line_of(self.selected) {
                let top = self.top(i);
                self.scroll.reveal(top, top + ROW_H + self.extra);
                self.scroll.set(r, height);
            }
        }
        if self.lines.is_empty() {
            return;
        }
        let base = r.y - self.scroll.y;
        let bottom = r.y + r.h;
        let first_widget = ui.widgets.len();
        g.push_clip(rect(r.x - BLEED, r.y, r.w + 2.0 * BLEED, r.h));
        let here = self.line_of(self.selected);
        // One line more, because the selected one can be higher.
        let first = ((self.scroll.y - self.extra) / ROW_H).floor().max(0.0) as usize;
        for i in first..self.lines.len() {
            let y = parts::snap(g, base + self.top(i));
            if y >= bottom {
                break;
            }
            let selected = here == Some(i);
            let h = ROW_H + if selected { self.extra } else { 0.0 };
            if y + h <= r.y {
                continue;
            }
            let all = rect(r.x, y, r.w, h);
            let _ = self.draw_row(g, ui, all, self.lines[i], selected, t);
            if selected && !more.is_empty() {
                let at = rect(mx, y + ROW_H, mw, self.extra - 12.0);
                let ink = Some(t.text_secondary);
                g.paragraph(&more, (at.x, at.y), mw, font(13, 400), ink);
                ui.add(Widget::new(MORE, Role::Text, at, more.clone()));
            }
        }
        g.pop_clip();
        ui.cut(first_widget, parts::row(r));
        let mut i = 0;
        ui.widgets.retain(|w| {
            i += 1;
            i <= first_widget || w.rect.h > 0.0
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_row(
        &self,
        g: &mut Gfx,
        ui: &mut Ui,
        r: Rect,
        line: Line,
        selected: bool,
        t: &Theme,
    ) -> Option<()> {
        let v = self.view(line)?;
        let (id, button) = (ROWS + line.n, BUTTONS + line.n);
        let shown = ui.hot.is_some_and(|h| h == id || h == button) || selected;
        let under = if ui.hot == Some(button) { button } else { id };
        parts::ground(g, ui, under, r, selected, t);
        let state = match v.control {
            Control::Switch(true, _) => format!("{}, ", t!("On")),
            Control::Switch(false, _) => format!("{}, ", t!("Off")),
            _ => String::new(),
        };
        let by = if v.by.is_empty() { "" } else { ", " };
        ui.add(Widget {
            value: format!("{state}{}{by}{}", v.text, v.by),
            selected,
            ..Widget::new(
                id,
                Role::ListItem,
                parts::row(Rect { h: ROW_H, ..r }),
                v.name,
            )
        });

        let mut end = r.x + r.w;
        // All buttons as wide as the widest, and room for one where there is none: so the words
        // before them stand in one line.
        let wide = kit::button_width(g, t!("Start")).max(kit::button_width(g, t!("Stop")));
        match v.control {
            Control::None => {}
            Control::Switch(on, enabled) => {
                let at = rect(end - 40.0, r.y, 40.0, ROW_H);
                kit::switch(g, ui, button, at, v.name, on, enabled, t);
                end = at.x - 12.0;
            }
            Control::Button(text, enabled) => {
                let w = wide.max(kit::button_width(g, text));
                let at = rect(end - w, r.y + (ROW_H - 28.0) / 2.0, w, 28.0);
                // Seen on the row under the mouse or with the focus; always there to be used. To
                // end what holds a file is why somebody is on that tab.
                if shown || self.tab == Tab::Locks {
                    kit::button(g, ui, button, at, text, Look::Plain, enabled, t);
                } else {
                    ui.add(Widget {
                        action: button,
                        enabled,
                        ..Widget::new(button, Role::Button, at, text)
                    });
                }
                end = at.x - 12.0;
            }
        }
        if let Some(w) = ui.widgets.last_mut().filter(|w| w.id == button) {
            w.tab = false; // Enter and Space on the row do the same
            if w.role == Role::Button {
                w.name = format!("{} {}", w.name, v.name);
            }
        }
        if self.tab == Tab::Services {
            end = r.x + r.w - wide - 12.0;
        }
        if !v.word.is_empty() {
            let w = g.text_width(v.word, font(13, 400)).ceil() + 1.0;
            let at = rect(end - w, r.y, w, ROW_H);
            g.text(v.word, at, font(13, 400), t.text_secondary, Align::Left);
            end = at.x - 12.0;
        }

        let ink = if v.dim { t.text_secondary } else { t.text };
        let first = rect(r.x, r.y, (end - r.x).max(0.0), ROW_H);
        if self.tab == Tab::Services {
            let on = !matches!(self.run_of(line.n, self.service(line.n)?), Run::Stopped);
            let dot = rect(r.x + 6.0, r.y + ROW_H / 2.0 - 4.0, 8.0, 8.0);
            let gray = Some((t.text_secondary, 1.5));
            g.rrect(dot, 4.0, on.then_some(t.accent), gray.filter(|_| !on));
            let at = rect(
                first.x + INDENT,
                first.y,
                (first.w - INDENT).max(0.0),
                ROW_H,
            );
            g.text(v.name, at, NAME, ink, Align::Left);
            return Some(());
        }
        let path = self.icon_path(line);
        let x = parts::app(
            g,
            ui,
            first,
            (ICONS + line.n, &path, v.name),
            (NAME, ink),
            t,
        );
        let by = rect(x + 12.0, first.y, end - x - 12.0, ROW_H);
        if by.w >= 24.0 {
            g.text(&v.by, by, SMALL, t.text_secondary, Align::Left);
        }
        Some(())
    }

    /// The file whose icon a row has. Empty: not known.
    fn icon_path(&self, line: Line) -> String {
        match self.tab {
            Tab::Startup => {
                let i = self
                    .startup
                    .as_ref()
                    .and_then(|a| a.as_ref().ok()?.get(line.at));
                let file = i.and_then(|i| i.file.as_ref());
                file.map_or(String::new(), |f| f.display().to_string())
            }
            _ => {
                let found = self.found.as_ref().and_then(|a| a.as_ref().ok());
                let key = found.and_then(|f| f.holders.get(line.at)).map(|h| h.key);
                let app = key.and_then(|k| lock(&self.shared.live).procs.get(&k).copied());
                let apps = lock(&self.shared.apps);
                let meta = app.and_then(|a| apps.meta(a));
                meta.map_or(String::new(), |m| m.path.clone())
            }
        }
    }

    fn draw_disks(&mut self, g: &mut Gfx, ui: &mut Ui, t: &Theme) {
        let r = self.list;
        let Some(Ok(all)) = &self.disks else {
            self.scroll.set(r, 0.0);
            return;
        };
        let now = unix_now();
        for s in all.iter().filter(|s| s.kind != DEV_DISK) {
            if let (false, Some(rows)) = (self.graphs.contains_key(&s.key), self.space.get(&s.key))
            {
                let points = used_points(rows, PERIODS[self.period].1, now);
                self.graphs.insert(s.key.clone(), points);
            }
        }
        const GAP: f32 = 8.0;
        let (open, space) = (&self.open, &self.space);
        let sized = |s: &Stored| {
            let last = space.get(&s.key).and_then(|rows| rows.last());
            last.is_some_and(|l| l.2 > 0)
        };
        // A drive that reports nothing has nothing more to show, nor has a volume without a size.
        let more = |s: &Stored| match s.kind == DEV_DISK {
            true => s.health.known,
            false => sized(s),
        };
        let high = |s: &Stored| match (s.kind == DEV_DISK, more(s) && open.contains(&s.key)) {
            (true, false) => 60.0,
            (true, true) => 108.0,
            (false, false) if sized(s) => 56.0,
            (false, false) => 38.0,
            (false, true) => 212.0,
        };
        // Each with the heading that stands above it.
        let mut places = Vec::with_capacity(all.len());
        let mut y = 0.0;
        for (i, s) in all.iter().enumerate() {
            let first = i == 0 || (all[i - 1].kind == DEV_DISK) != (s.kind == DEV_DISK);
            let heading = first.then(|| {
                y += if i == 0 { 0.0 } else { 16.0 };
                let at = y;
                y += 28.0;
                (
                    at,
                    if s.kind == DEV_DISK {
                        t!("Drives")
                    } else {
                        t!("Volumes")
                    },
                )
            });
            places.push((heading, y));
            y += high(s) + GAP;
        }
        self.scroll.set(r, (y - GAP).max(0.0));
        let from = ui.widgets.len();
        g.push_clip(rect(r.x - BLEED, r.y, r.w + 2.0 * BLEED, r.h));
        let top = r.y - self.scroll.y;
        for (i, s) in all.iter().enumerate() {
            let (heading, y) = places[i];
            let id = CARDS + 16 * i as u32;
            if let Some((y, text)) = heading {
                let at = rect(r.x, top + y, r.w, 20.0);
                kit::heading(g, ui, id + UNFOLD - 1, at, text, t);
            }
            let at = rect(r.x, top + y, r.w, high(s));
            if at.y + at.h <= r.y || at.y >= r.y + r.h {
                continue;
            }
            let unfolded = more(s) && open.contains(&s.key);
            // The arrow at the right end of the first line.
            let inner = rect(at.x, at.y + 8.0, at.w - 28.0, at.h - 16.0);
            let arrow = rect(at.x + at.w - 16.0, inner.y + 3.0, 16.0, 16.0);
            let (icon, name) = match unfolded {
                true => ("alt_arrow_down", tf!("Show less of {name}", name = s.name)),
                false => ("alt_arrow_right", tf!("Show more of {name}", name = s.name)),
            };
            // The whole of what is seen of a closed card opens it.
            let press = rect(
                at.x,
                at.y,
                at.w,
                if s.kind == DEV_DISK { 60.0 } else { 56.0 },
            );
            if more(s) {
                parts::ground(g, ui, id + UNFOLD, press, false, t);
                g.icon(icon, arrow, t.text_secondary);
            }
            let first = ui.widgets.len();
            if s.kind == DEV_DISK {
                draw_drive(g, ui, id, inner, s, (now, unfolded), t);
            } else {
                let rows = self.space.get(&s.key).map(|r| r.as_slice());
                let points = match unfolded {
                    true => Some(self.graphs.get(&s.key).map_or(&[][..], |p| p)),
                    false => None,
                };
                draw_volume(g, ui, id, inner, s, (rows, points, self.period), t);
            }
            if more(s) {
                // What it says is the value of the button.
                let inside = |w: &Widget| w.rect.y + w.rect.h <= press.y + press.h;
                let (said, rest): (Vec<_>, Vec<_>) =
                    ui.widgets.split_off(first).into_iter().partition(inside);
                let said: Vec<_> = said.into_iter().skip(1).map(|w| w.name).collect();
                ui.add(Widget {
                    action: id + UNFOLD,
                    value: said.join(", "),
                    expanded: Some(unfolded),
                    ..Widget::new(id + UNFOLD, Role::Button, parts::row(press), name)
                });
                ui.widgets.extend(rest);
            }
        }
        g.pop_clip();
        ui.cut(from, parts::row(r));
    }
}

/// Icon and name in the first line of a card, up to `end`.
fn draw_head(g: &mut Gfx, ui: &mut Ui, id: u32, r: Rect, icon: &str, name: &str, t: &Theme) {
    g.icon(icon, rect(r.x + 1.0, r.y + 2.0, 18.0, 18.0), t.text);
    let at = rect(r.x + INDENT, r.y, (r.w - INDENT).max(0.0), 22.0);
    g.text(name, at, NAME, t.text, Align::Left);
    ui.add(Widget::new(id, Role::Text, at, name));
}

fn draw_drive(
    g: &mut Gfx,
    ui: &mut Ui,
    id: u32,
    r: Rect,
    s: &Stored,
    (now, unfolded): (i64, bool),
    t: &Theme,
) {
    let mut head = rect(r.x, r.y, r.w, 22.0);
    if unfolded {
        let when = tf!("Checked {time}", time = fmt::axis_time(s.t, now - s.t));
        let w = g.text_width(&when, font(13, 400)).ceil() + 1.0;
        let at = rect(r.x + r.w - w, r.y, w, 22.0);
        g.text(&when, at, font(13, 400), t.text_secondary, Align::Left);
        ui.add(Widget::new(id + 1, Role::Text, at, when));
        head.w -= w + 12.0;
    }
    draw_head(g, ui, id, head, "ssd_round", &s.name, t);

    let (words, bad) = health_words(&s.health);
    let mut x = r.x + 28.0;
    if bad {
        g.icon("danger_triangle", rect(x, r.y + 26.0, 16.0, 16.0), t.text);
        x += 22.0;
    }
    let at = rect(x, r.y + 24.0, r.x + r.w - x, 20.0);
    let (weight, ink) = if bad {
        (700, t.text)
    } else {
        (400, t.text_secondary)
    };
    g.text(&words, at, font(13, weight), ink, Align::Left);
    ui.add(Widget::new(id + 2, Role::Text, at, words));

    if !unfolded {
        return;
    }
    let facts = health_facts(&s.health);
    let h = &s.health;
    // As `health_facts`.
    let reported = [
        h.temp_c.is_some(),
        h.wear.is_some(),
        h.hours.is_some(),
        h.written.is_some(),
        h.errors.is_some(),
    ];
    let col = (r.w - 28.0) / facts.len() as f32;
    for (i, (name, value)) in facts.into_iter().enumerate() {
        let x = r.x + 28.0 + i as f32 * col;
        let at = rect(x, r.y + 52.0, col - 8.0, 18.0);
        g.text(name, at, font(12, 400), t.text_secondary, Align::Left);
        let below = rect(x, r.y + 70.0, col - 8.0, 20.0);
        let known = reported[i];
        let (weight, ink) = if known {
            (500, t.text)
        } else {
            (400, t.text_secondary)
        };
        g.text(&value, below, font(13, weight), ink, Align::Left);
        let both = rect(x, at.y, at.w, 38.0);
        let text = format!("{name}: {value}");
        ui.add(Widget::new(id + 3 + i as u32, Role::Text, both, text));
    }
}

fn draw_volume(
    g: &mut Gfx,
    ui: &mut Ui,
    id: u32,
    r: Rect,
    s: &Stored,
    (rows, points, period): (Option<&[Seen]>, Option<&[Pt]>, usize),
    t: &Theme,
) {
    let last = rows.and_then(|r| r.last()).filter(|l| l.2 > 0);
    let text = match (last, rows) {
        (Some((_, free, total)), _) => {
            tf!(
                "{free} free of {total}",
                free = fmt::bytes(*free),
                total = fmt::bytes(*total)
            )
        }
        (None, None) => t!("Reading\u{2026}").into(),
        (None, Some(_)) => t!("Size not known").into(),
    };
    let w = g.text_width(&text, font(13, 500)).ceil() + 1.0;
    let at = rect(r.x + r.w - w, r.y, w, 22.0);
    let ink = if last.is_some() {
        t.text
    } else {
        t.text_secondary
    };
    g.text(&text, at, font(13, 500), ink, Align::Left);
    ui.add(Widget::new(id + 1, Role::Text, at, text));
    let head = rect(r.x, r.y, r.w - w - 12.0, 22.0);
    draw_head(g, ui, id, head, "database", &s.name, t);

    let Some((_, free, total)) = last else { return };
    let used = (total.saturating_sub(*free) as f64 / *total as f64) as f32;
    let bar = rect(r.x + INDENT, r.y + 31.0, r.w - INDENT + 28.0, 6.0);
    g.rrect(bar, 3.0, Some(faded(t.text, 0.10)), edge(t));
    // Not so short that its round ends are gone.
    let full = rect(bar.x, bar.y, (bar.w * used).max(6.0), bar.h);
    g.rrect(full, 3.0, Some(t.accent), None);

    let Some(points) = points else { return };
    let area = rect(r.x + INDENT, r.y + 58.0, r.w - INDENT + 28.0, 118.0);
    let period = lang::get(PERIODS[period].0);
    let Some((from, to)) = graph::time_range(points, 3600) else {
        let text = t!("Nothing was recorded in this period");
        g.text(text, area, font(13, 400), t.text_secondary, Align::Center);
        ui.add(Widget::new(id + 2, Role::Text, area, text));
        return;
    };
    let scale = Scale {
        kb: None,
        top: 10_000.0,
        mid: None,
    };
    graph::draw(g, area, points, &scale, Measure::Mem, 3600, t);
    let plot = graph::plot_rect(area);
    let below = rect(plot.x, area.y + area.h, plot.w, 18.0);
    let small = font(12, 400);
    let label = |t| fmt::axis_time(t, (to - from).max(2 * DAY));
    let axis = Axis::of(points, 3600, plot.w).unwrap_or(Axis::plain((from, to), plot.w));
    let last = g.text_width(&label(to), small).ceil();
    g.text(&label(to), below, small, t.text_secondary, Align::Right);
    // When each stretch began: a break has no pointer text here.
    let mut end = 0.0;
    for part in axis.parts().iter().filter(|p| !p.empty) {
        let (x, text) = (part.left as f32, label(part.from));
        let w = g.text_width(&text, small).ceil();
        if x >= end && x + w + 12.0 <= below.w - last {
            let at = rect(below.x + x, below.y, w + 1.0, below.h);
            g.text(&text, at, small, t.text_secondary, Align::Left);
            end = x + w + 12.0;
        }
    }
    let first = points.iter().find(|p| p.n > 0).map_or(0.0, |p| p.avg);
    let now = points.last().map_or(0.0, |p| p.avg);
    let mut name = tf!(
        "Used space of {name}, {period}: from {from}% to {to}%",
        name = s.name,
        period = period,
        from = fmt::decimal(first / 100.0, 0),
        to = fmt::decimal(now / 100.0, 0)
    );
    for (from, to) in axis.breaks() {
        let gap = tf!(
            "Nothing recorded, {from} to {to}",
            from = label(from),
            to = label(to)
        );
        name = format!("{name}. {gap}");
    }
    ui.add(Widget::new(id + 2, Role::Image, area, name));
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::ui::gfx::testutil::out_dir;
    use crate::ui::theme::{resolve, Accent, Color, Mode};
    use crate::ui::window;

    fn page(tab: Tab) -> System {
        System::new(&Shared::new(None), tab)
    }

    fn item(name: &str, by: &str, enabled: bool) -> Item {
        Item {
            source: Source::RunUser,
            id: name.into(),
            name: name.into(),
            command: format!(r#""C:\Program Files\{name}\{name}.exe" --minimized"#),
            file: None,
            publisher: by.into(),
            enabled,
            locked: None,
        }
    }

    /// The page over made-up startup items, which answers itself: nothing of this PC is read or
    /// changed.
    struct Played(System, Vec<Item>);

    /// For the film: name, publisher and whether it is on.
    pub(in crate::ui) fn played(
        shared: &Arc<Shared>,
        items: &[(&str, &str, bool)],
    ) -> Box<dyn Screen> {
        let mut p = System::new(shared, Tab::Startup);
        p.load();
        let items = items.iter().map(|i| item(i.0, i.1, i.2)).collect();
        Box::new(Played(p, items))
    }

    impl Screen for Played {
        fn draw(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
            self.0.draw(g, ui, r, t);
        }

        fn on_event(&mut self, ev: &Event) -> bool {
            self.0.on_event(ev)
        }

        fn commands(&mut self) -> Vec<Cmd> {
            for (id, ask) in self.0.asked.clone() {
                let answer = match ask {
                    Ask::Switch(n) => {
                        let id = self.0.item(n).unwrap().id.clone();
                        let mine = self.1.iter_mut().find(|i| i.id == id).unwrap();
                        mine.enabled = !mine.enabled;
                        Answer::Done(Ok(()))
                    }
                    _ => Answer::Startup(Ok(self.1.clone())),
                };
                self.0.on_reply(id, Reply::System(answer));
            }
            self.0.commands()
        }
    }

    fn startup() -> Vec<Item> {
        let mut all = vec![
            item("Sound Mixer", "Contoso Audio", true),
            item("Cloud Drive", "Northwind", false),
            item("Explorer", "Microsoft Corporation", true),
            item(
                "Updater of a program with a very long name that does not fit",
                "",
                false,
            ),
            item("Chat", "Fabrikam", true),
            item("Security Agent", "Tailspin Security", true),
        ];
        all[2].file = Some(r"C:\Windows\explorer.exe".into());
        all[3].source = Source::Task;
        all[4].source = Source::FolderUser;
        all[5].source = Source::RunMachine;
        all[5].locked = Some("Only an administrator can change it");
        all
    }

    fn service(name: &str, run: Run, start: u32, care: Care) -> Service {
        Service {
            id: name.to_lowercase().replace(' ', ""),
            name: name.into(),
            about: format!("Looks after {name} for the programs that need it. If it is stopped, they cannot use it."),
            path: r"C:\Windows\System32\svchost.exe -k netsvcs -p".into(),
            pid: 0,
            run,
            start,
            driver: false,
            can_stop: run == Run::Running,
            care,
        }
    }

    fn services() -> Vec<Service> {
        let mut all = vec![
            service("Audio", Run::Running, 2, Care::Free),
            service("Bluetooth Support", Run::Stopped, 3, Care::Free),
            service(
                "Network List",
                Run::Running,
                2,
                Care::Warn("The network and the internet may stop working"),
            ),
            service("Remote Registry", Run::Stopped, DISABLED, Care::Free),
            service(
                "Sign-in Helper",
                Run::Running,
                2,
                Care::Never("Nobody can sign in without it"),
            ),
            service("Print Spooler", Run::Stopping, 2, Care::Free),
            service(
                "Update Orchestrator",
                Run::Running,
                2,
                Care::Never("Windows cannot check or install updates without it"),
            ),
        ];
        for i in 0..40 {
            let run = if i % 3 == 0 {
                Run::Running
            } else {
                Run::Stopped
            };
            all.push(service(
                &format!("Service {i:02}"),
                run,
                2 + i % 2,
                Care::Free,
            ));
        }
        let mut driver = service(
            "Disk Filter",
            Run::Running,
            0,
            Care::Never("Stopping a driver can crash Windows"),
        );
        driver.driver = true;
        all.push(driver);
        all
    }

    fn disks() -> Vec<Stored> {
        let stored = |kind, key: &str, name: &str, health| Stored {
            kind,
            key: key.into(),
            name: name.into(),
            t: unix_now() - 1200,
            health,
        };
        let good = Health {
            state: 0,
            known: true,
            temp_c: Some(41),
            wear: Some(3),
            spare: Some(100),
            hours: Some(5210),
            written: Some(18 << 40),
            errors: Some(0),
        };
        let bad = Health {
            state: disks::SPARE_LOW | disks::FAIL_PREDICTED,
            temp_c: None,
            errors: Some(14),
            ..good.clone()
        };
        vec![
            stored(DEV_DISK, "d0", "Contoso NVMe 1TB", good),
            stored(DEV_DISK, "d1", "Northwind SSD 500GB", bad),
            stored(DEV_DISK, "d2", "USB Stick", Health::default()),
            stored(DEV_DISK + 2, "v0", "C: Windows", Health::default()),
            stored(DEV_DISK + 2, "v1", "D: Data", Health::default()),
        ]
    }

    /// One look every hour for 20 days, getting fuller, but for 8 days away.
    fn space() -> Vec<(i64, u64, u64)> {
        let now = unix_now();
        let total = 500u64 << 30;
        let rows = (0..480).filter(|i| !(100..292).contains(i)).map(|i| {
            (
                now - (480 - i) * 3600,
                total - ((200 + i as u64 / 4) << 30),
                total,
            )
        });
        rows.collect()
    }

    fn found() -> Found {
        let holder = |pid, name: &str| Holder {
            key: ProcKey { pid, start: 1 },
            name: name.into(),
            service: None,
            critical: false,
        };
        let mut holders = vec![
            holder(4120, "Text Editor"),
            holder(988, "Backup"),
            holder(4, "System"),
        ];
        holders[1].service = Some("Backup Service".into());
        holders[2].critical = true;
        Found {
            holders,
            files: 1,
            complete: true,
        }
    }

    /// Answers the open question `ask`.
    fn reply(p: &mut System, ask: Ask, answer: Answer) -> bool {
        let id = p.asked.iter().find(|a| a.1 == ask).expect("not asked").0;
        p.on_reply(id, Reply::System(answer))
    }

    /// A page with its tab read and its lines made.
    pub(super) fn filled(tab: Tab) -> System {
        let mut p = page(tab);
        match tab {
            Tab::Startup => p.startup = Some(Ok(startup())),
            Tab::Services => p.services = Some(Ok(services())),
            Tab::Disks => {
                p.disks = Some(Ok(disks()));
                p.space.insert("v0".into(), space());
                p.space.insert("v1".into(), Vec::new());
            }
            Tab::Locks => {
                p.path.text = r"D:\Work\report.docx".into();
                p.found = Some(Ok(found()));
            }
        }
        p.build();
        p
    }

    fn names(p: &System) -> Vec<String> {
        let all = p.lines.iter().filter_map(|l| p.view(*l));
        all.map(|v| v.name.to_string()).collect()
    }

    fn number_of(p: &System, name: &str) -> u32 {
        let found = p
            .lines
            .iter()
            .find(|l| p.view(**l).is_some_and(|v| v.name == name));
        found.expect(name).n
    }

    #[test]
    fn lists_are_filtered_and_sorted() {
        let mut p = filled(Tab::Startup);
        let on_first = names(&p);
        assert_eq!(&on_first[..2], ["Chat", "Explorer"]);
        assert_eq!(on_first[4], "Cloud Drive", "off after on");
        p.on_event(&Event::Action(SORT_BY + 1));
        p.build();
        assert_eq!(names(&p)[0], "Cloud Drive");
        p.on_event(&Event::Action(SORT_BY + 2));
        p.build();
        assert_eq!(&names(&p)[..3], ["Chat", "Cloud Drive", "Explorer"]);
        // By name, publisher or command, without case.
        for (query, hits) in [("NORTH", 1), ("minimized", 6), ("chat", 1), ("zzz", 0)] {
            p.search.text = query.into();
            p.build();
            assert_eq!(p.lines.len(), hits, "{query}");
        }

        let mut p = filled(Tab::Services);
        assert_eq!(p.lines.len(), 47, "no drivers among the services");
        assert_eq!(names(&p)[0], "Audio");
        p.on_event(&Event::Action(SORT_BY + 1));
        p.build();
        let stopped = |p: &System, i: usize| p.service(p.lines[i].n).unwrap().run == Run::Stopped;
        assert!(!stopped(&p, 0) && stopped(&p, 46), "running first");
        p.on_event(&Event::Action(KIND_IS + 1));
        p.build();
        assert_eq!(names(&p), ["Disk Filter"]);
    }

    #[test]
    fn what_a_flag_is_about_is_found() {
        for (about, tab, name) in [
            (About::Startup(String::new()), Tab::Startup, "Updater"),
            (About::Service(String::new()), Tab::Services, "Audio"),
            (About::Driver(String::new()), Tab::Services, "Disk"),
        ] {
            let mut p = page(Tab::Disks);
            p.look_for(&about, name);
            assert_eq!((p.tab, p.search.text.as_str()), (tab, name));
            assert_eq!(p.kind == 1, matches!(about, About::Driver(_)));
        }
        // The way from an alert about a game that stuttered: every driver, and the check above them,
        // which waits for the user.
        let mut p = filled(Tab::Services);
        p.look_for(&About::Service(String::new()), "Audio");
        p.look_for(&About::Driver(String::new()), "");
        p.build();
        assert!(p.search.text.is_empty() && p.has_check());
        assert_eq!(names(&p), ["Disk Filter"]);
        assert_eq!(*lock(&p.shared.stutter), crate::stutter::State::Idle);
    }

    #[test]
    fn the_button_follows_state_and_care() {
        let never = Care::Never("No");
        let s = |run, start, care| service("A", run, start, care);
        let button = |s: &Service| service_button(s, s.run);
        let yes = |text| (Control::Button(text, true), "");
        assert_eq!(button(&s(Run::Stopped, 3, Care::Free)), yes("Start"));
        // What must not be stopped may be started.
        assert_eq!(button(&s(Run::Stopped, 2, never)), yes("Start"));
        assert_eq!(button(&s(Run::Running, 2, Care::Free)), yes("Stop"));
        assert_eq!(
            button(&s(Run::Paused, 2, Care::Warn("Why"))).0,
            Control::Button("Stop", false),
            "it does not accept it"
        );
        assert_eq!(button(&s(Run::Running, 2, Care::Warn("Why"))), yes("Stop"));
        assert_eq!(
            button(&s(Run::Running, 2, never)),
            (Control::Button("Stop", false), "No")
        );
        assert_eq!(
            button(&s(Run::Stopped, DISABLED, Care::Free)).0,
            Control::Button("Start", false)
        );
        for run in [Run::Starting, Run::Stopping] {
            assert_eq!(button(&s(run, 2, never)).0, Control::None);
        }
        let mut driver = s(Run::Stopped, 3, never);
        driver.driver = true;
        assert_eq!(button(&driver), (Control::Button("Start", false), "No"));

        // The row says why, and a refused one does nothing.
        let mut p = filled(Tab::Services);
        let n = number_of(&p, "Sign-in Helper");
        p.selected = Some(n);
        assert!(p.more().contains("Nobody can sign in without it"));
        p.use_row(n);
        assert!(p.asked.is_empty());
        let n = number_of(&p, "Remote Registry");
        let line = p.lines[p.line_of(Some(n)).unwrap()];
        assert_eq!(p.view(line).unwrap().word, "Disabled");
    }

    #[test]
    fn stopping_asks_when_it_can_do_harm() {
        let mut p = filled(Tab::Services);
        // Nothing against it: it is stopped at once, and the row says so until the list is new.
        let audio = number_of(&p, "Audio");
        p.use_row(audio);
        assert!(reply(
            &mut p,
            Ask::Before(audio),
            Answer::Dependents(Ok(Vec::new()))
        ));
        assert!(p.commands().is_empty());
        let line = p.lines[p.line_of(Some(audio)).unwrap()];
        let v = p.view(line).unwrap();
        assert_eq!((v.word, v.control), ("Stopping", Control::None));
        // It failed: the reason stays, and the list is read again.
        let failed = Answer::Done(Err("Audio did not stop.".into()));
        assert!(reply(&mut p, Ask::Service(audio, Run::Stopping), failed));
        assert_eq!(p.messages[Tab::Services as usize], "Audio did not stop.");
        assert_eq!(
            p.asked.iter().map(|a| a.1.clone()).collect::<Vec<_>>(),
            [Ask::List(Tab::Services)]
        );
        p.asked.clear();

        let net = number_of(&p, "Network List");
        p.use_row(net);
        let first = vec![
            ("a".into(), "Sharing".into()),
            ("b".into(), "Browser".into()),
        ];
        reply(&mut p, Ask::Before(net), Answer::Dependents(Ok(first)));
        let Some(Cmd::Ask(d)) = p.commands().pop() else {
            panic!("does not ask");
        };
        assert_eq!(
            (d.title.as_str(), d.owner, d.tag),
            ("Stop Network List?", 2, net)
        );
        assert_eq!(d.text, "The network and the internet may stop working.\n\nThese need it and stop first: Sharing, Browser.");
        let answer = |p: &mut System, button| {
            p.on_event(&Event::Answer {
                tag: net,
                button,
                checked: false,
            })
        };
        assert!(!answer(&mut p, 0) && p.asked.is_empty(), "Cancel");
        assert!(!answer(&mut p, 1), "asked only once");
        p.use_row(net);
        reply(&mut p, Ask::Before(net), Answer::Dependents(Ok(Vec::new())));
        assert!(answer(&mut p, 1));
        assert_eq!(p.asked[0].1, Ask::Service(net, Run::Stopping));
    }

    #[test]
    fn a_switch_shows_what_was_read() {
        let mut p = filled(Tab::Startup);
        let locked = number_of(&p, "Security Agent");
        p.use_row(locked);
        assert!(p.asked.is_empty(), "locked");
        let n = number_of(&p, "Chat");
        let control = |p: &System| {
            p.view(p.lines[p.line_of(Some(n)).unwrap()])
                .unwrap()
                .control
        };
        p.use_row(n);
        assert_eq!(
            control(&p),
            Control::Switch(true, false),
            "still on, and waiting"
        );
        p.use_row(n);
        assert_eq!(p.asked.len(), 1, "not twice");
        // Windows refused: it stays on and the reason is shown.
        reply(
            &mut p,
            Ask::Switch(n),
            Answer::Done(Err("Access is denied.".into())),
        );
        assert_eq!(p.messages[0], "Access is denied.");
        reply(
            &mut p,
            Ask::List(Tab::Startup),
            Answer::Startup(Ok(startup())),
        );
        p.build();
        assert_eq!(control(&p), Control::Switch(true, true));
    }

    #[test]
    fn a_program_that_holds_a_file_can_be_ended() {
        let mut p = filled(Tab::Locks);
        let press = |p: &mut System, name: &str| {
            let n = number_of(p, name);
            p.on_event(&Event::Action(BUTTONS + n));
            p.commands()
        };
        let key = ProcKey {
            pid: 4120,
            start: 1,
        };
        // One that nobody knows, and one that Windows needs.
        assert_eq!(press(&mut p, "Text Editor"), []);
        assert!(p.messages[Tab::Locks as usize].contains("has ended"));
        assert_eq!(press(&mut p, "System"), []);
        lock(&p.shared.live).procs.insert(key, 7);
        let end = Cmd::Act(7, Verb::KillOne(key));
        assert_eq!(press(&mut p, "Text Editor"), [end]);
        // It has ended, and so has the other one: the file is searched for again.
        lock(&p.shared.live).procs.clear();
        lock(&p.shared.live)
            .procs
            .insert(ProcKey { pid: 1, start: 1 }, 1);
        assert!(p.on_event(&Event::Tick));
        assert!(p.asked.iter().any(|a| a.1 == Ask::List(Tab::Locks)));
    }

    #[test]
    fn a_late_answer_changes_nothing() {
        let mut p = page(Tab::Services);
        p.load();
        p.load();
        assert_eq!(p.asked.len(), 1, "one question for one list");
        let id = p.asked[0].0;
        p.on_event(&Event::Action(TAB + Tab::Locks as u32));
        assert!(!p.on_reply(id, Reply::System(Answer::Services(Ok(services())))));
        assert!(p.services.is_none() && p.asked.is_empty());
        // The result of an action is kept for its tab.
        p.asked.push((7, Ask::Service(0, Run::Starting)));
        p.on_event(&Event::Action(TAB + Tab::Startup as u32));
        assert!(p.on_reply(7, Reply::System(Answer::Done(Err("No".into())))));
        assert_eq!(p.messages[Tab::Services as usize], "No");
        assert_eq!(p.asked.len(), 1, "only the list of the open tab");
        // A thread that ended badly is said, not shown as an empty list.
        let id = p.asked[0].0;
        assert!(p.on_reply(id, Reply::Failed));
        assert!(matches!(p.startup, Some(Err(_))));
    }

    #[test]
    fn unknown_is_never_a_number() {
        let facts = health_facts(&Health::default());
        assert!(facts.iter().all(|f| f.1 == "Not reported"));
        assert_eq!(
            health_words(&Health::default()),
            ("This drive does not report its health".into(), false)
        );
        let all = disks();
        assert_eq!(
            health_words(&all[0].health),
            ("Reports no problem".into(), false)
        );
        assert_eq!(
            health_words(&all[1].health),
            ("Expects to fail soon. Few spare blocks left".into(), true)
        );
        assert_eq!(health_facts(&all[1].health)[0].1, "Not reported");
        assert_eq!(health_facts(&all[1].health)[4].1, "14");

        let now = 1_000_000;
        let rows = [
            (now - 7200, 50, 100),
            (now - 3600, 0, 0),
            (now - 1800, 25, 100),
        ];
        let points = used_points(&rows, Some(DAY), now);
        // The beginning of the period, then the two looks that have a size.
        assert_eq!(points.len(), 3);
        assert_eq!((points[0].t, points[0].n), (now - DAY, 0));
        assert_eq!((points[1].avg, points[2].avg), (5000.0, 7500.0));
        assert!(used_points(&rows, Some(60), now).is_empty());
        // Four days without a look are a break, and not as full as before.
        let looks = |days: i64| (0..24).map(move |h| (now - days * DAY + h * 3600, 25, 100));
        let rows: Vec<_> = looks(5).chain(looks(1)).collect();
        let points = used_points(&rows, None, now);
        let axis = Axis::of(&points, 3600, 400.0).unwrap();
        assert_eq!(
            axis.breaks().collect::<Vec<_>>(),
            [(now - 4 * DAY, now - DAY)]
        );
    }

    pub(super) const SIZE: (f32, f32) = (853.0, 959.0);
    pub(super) const SMALLEST: (f32, f32) = (640.0, 600.0);

    /// Draws the page as the window does and checks its widgets.
    pub(super) fn draw(p: &mut System, size: (f32, f32), zoom: u32, t: &Theme) -> (Gfx, Ui) {
        let s = zoom as f32 / 100.0;
        let px = |v: f32| (v * s) as u32;
        let mut g = Gfx::offscreen(px(size.0), px(size.1), 96.0 * s).expect("gfx");
        let mut ui = Ui::default();
        // Beside the rail at the left and below the title bar.
        let r = rect(68.0, 44.0, size.0 - 68.0, size.1 - 44.0);
        for _ in 0..2 {
            let (w, h) = size;
            g.begin(t.bg_bottom);
            let all = [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)];
            g.gradient_fill(&all, t.bg_top, t.bg_bottom);
            g.rrect(rect(0.0, 44.0, 68.0, h - 44.0), 0.0, Some(t.panel), None);
            ui.begin();
            g.push_clip(r);
            p.draw(&mut g, &mut ui, r, t);
            g.pop_clip();
            if let Some(menu) = ui.menu.take() {
                menu.draw(&mut g, &mut ui, size, t);
                ui.menu = Some(menu);
            }
            assert!(!g.end(), "lost target");
        }
        if ui.menu.is_some() {
            return (g, ui);
        }
        for (i, a) in ui.widgets.iter().enumerate() {
            let ar = a.rect;
            assert!(ar.x >= r.x && ar.x + ar.w <= size.0, "{a:?}");
            assert!(ar.y >= r.y && ar.y + ar.h <= r.y + r.h + 0.01, "{a:?}");
            assert!(!a.name.is_empty(), "{a:?}");
            for b in &ui.widgets[i + 1..] {
                assert_ne!(a.id, b.id, "{a:?}");
                // The control of a row lies in it.
                let row = a.id >= ROWS && b.id == a.id - ROWS + BUTTONS;
                let apart = ar.x + ar.w <= b.rect.x + 0.01
                    || b.rect.x + b.rect.w <= ar.x + 0.01
                    || ar.y + ar.h <= b.rect.y + 0.01
                    || b.rect.y + b.rect.h <= ar.y + 0.01;
                assert!(apart || row, "{a:?} over {b:?}");
            }
        }
        (g, ui)
    }

    pub(super) fn light() -> Theme {
        resolve(Mode::Light, Accent::Teal)
    }

    fn press(p: &mut System, vk: VIRTUAL_KEY) -> bool {
        p.on_event(&Event::Key {
            vk: vk.0,
            ctrl: false,
            shift: false,
        })
    }

    #[test]
    fn everything_is_named_and_reached_by_keys() {
        let t = light();
        for tab in [Tab::Startup, Tab::Services, Tab::Disks, Tab::Locks] {
            let mut p = filled(tab);
            for size in [SIZE, SMALLEST] {
                let (_, ui) = draw(&mut p, size, 100, &t);
                let tabs = ui.widgets.iter().filter(|w| w.role == Role::Tab);
                assert_eq!(tabs.filter(|w| w.focusable()).count(), 4, "{tab:?}");
                for w in ui.widgets.iter().filter(|w| w.role == Role::Button) {
                    assert!(w.action != 0, "{w:?}");
                }
            }
        }
        // From the search box down into the list, and Enter does what the row's control does.
        let mut p = filled(Tab::Startup);
        p.on_event(&Event::Focus(Some(SEARCH_ID)));
        assert!(press(&mut p, VK_DOWN));
        let (_, ui) = draw(&mut p, SIZE, 100, &t);
        let row = ui.focused().expect("a row has the focus").clone();
        assert_eq!(
            (row.role, row.name.as_str(), row.selected),
            (Role::ListItem, "Chat", true)
        );
        assert!(
            row.value.starts_with("On, Startup folder, only you"),
            "{}",
            row.value
        );
        let switch = ui.get(row.id - ROWS + BUTTONS).unwrap();
        assert_eq!((switch.role, switch.tab), (Role::Switch, false));
        p.on_event(&Event::Focus(Some(row.id)));
        assert!(press(&mut p, VK_RETURN));
        assert_eq!(p.asked.len(), 1);
        // What is selected says the rest, and the rows below move down.
        assert!(ui.get(MORE).unwrap().name.contains("--minimized"));
        assert!(press(&mut p, VK_END));
        assert_eq!(
            p.selected,
            Some(number_of(
                &p,
                "Updater of a program with a very long name that does not fit"
            ))
        );

        // The tabs with the arrow keys.
        p.on_event(&Event::Focus(Some(TAB)));
        assert!(press(&mut p, VK_RIGHT));
        assert_eq!((p.tab, p.grab), (Tab::Services, Some(TAB + 1)));
        assert!(press(&mut p, VK_F5));

        // A card of the disks is opened and closed with its arrow.
        let mut p = filled(Tab::Disks);
        let (_, ui) = draw(&mut p, SIZE, 100, &t);
        assert!(ui.get(PERIOD).is_none() && ui.get(CARDS + 3).is_none());
        assert!(
            ui.get(CARDS + 2 * 16 + UNFOLD).is_none(),
            "nothing more is known"
        );
        for card in [0, 3] {
            p.on_event(&Event::Action(CARDS + card * 16 + UNFOLD));
        }
        let (_, ui) = draw(&mut p, SIZE, 100, &t);
        assert_eq!(ui.get(CARDS + 3).unwrap().name, "Temperature: 41 \u{b0}C");
        assert!(ui.get(PERIOD).is_some());
        assert_eq!(ui.get(CARDS + 3 * 16 + 2).unwrap().role, Role::Image);
        p.on_event(&Event::Action(CARDS + UNFOLD));
        assert_eq!(p.open, ["v0"]);
    }

    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn system_visual() {
        let mut contrast = resolve(Mode::Dark, Accent::Teal);
        window::contrast_theme(&mut contrast, |i| {
            use windows::Win32::Graphics::Gdi::{COLOR_HIGHLIGHT, COLOR_WINDOWTEXT};
            Color(match i {
                COLOR_WINDOWTEXT => 0xFFFF_FFFF,
                COLOR_HIGHLIGHT => 0xFF1A_EBFF,
                _ => 0xFF00_0000,
            })
        });
        let save = |name: &str, p: &mut System, size, zoom, t: &Theme| {
            let path = out_dir().join(format!("system-{name}.bmp"));
            draw(p, size, zoom, t).0.save_bmp(&path);
            println!("{}", path.display());
        };
        let themes = [
            ("light", light()),
            ("dark", resolve(Mode::Dark, Accent::Teal)),
            ("contrast", contrast),
        ];
        let tabs = [
            (Tab::Startup, "startup"),
            (Tab::Services, "services"),
            (Tab::Disks, "disks"),
            (Tab::Locks, "locks"),
        ];
        for (theme, t) in &themes {
            for (tab, name) in tabs {
                for zoom in [100, 150] {
                    let mut p = filled(tab);
                    match tab {
                        Tab::Disks => p.open = vec!["d1".into(), "v0".into()],
                        Tab::Locks => {}
                        _ => p.selected = Some(p.lines[2].n),
                    }
                    save(&format!("{theme}-{name}-{zoom}"), &mut p, SIZE, zoom, t);
                }
            }
        }
        let t = light();
        for (tab, name) in tabs {
            let mut p = filled(tab);
            save(&format!("small-{name}"), &mut p, SMALLEST, 100, &t);
            // Loading, failed, empty.
            let mut p = page(tab);
            p.load();
            if tab == Tab::Disks {
                p.disks = None;
            }
            save(&format!("state-{name}-loading"), &mut p, SIZE, 100, &t);
            let why = "Windows did not answer.".to_string();
            match tab {
                Tab::Startup => p.startup = Some(Err(why)),
                Tab::Services => p.services = Some(Err(why)),
                Tab::Disks => p.disks = Some(Err(lang::get(NO_HISTORY).into())),
                Tab::Locks => {
                    p.asked.clear();
                    p.found = Some(Err("This file or folder was not found.".into()));
                }
            }
            p.messages[tab as usize] =
                "Audio did not stop. It is still stopping: look again later.".into();
            save(&format!("state-{name}-failed"), &mut p, SIZE, 100, &t);
            p.messages[tab as usize].clear();
            match tab {
                Tab::Startup => p.startup = Some(Ok(Vec::new())),
                Tab::Services => {
                    p.services = Some(Ok(services()));
                    p.search.text = "printer".into();
                }
                Tab::Disks => p.disks = Some(Ok(Vec::new())),
                Tab::Locks => {
                    p.found = Some(Ok(Found {
                        holders: Vec::new(),
                        files: 1,
                        complete: true,
                    }))
                }
            }
            p.relist();
            save(&format!("state-{name}-empty"), &mut p, SIZE, 100, &t);
        }
        let mut p = filled(Tab::Services);
        p.on_event(&Event::Action(VIEW));
        save("light-services-menu", &mut p, SIZE, 100, &t);
    }
}
