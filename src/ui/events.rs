//! Events page. E7.
//!
//! Widget IDs and actions from `0x3000_0000`, requests with owner 3: see `screens.rs`.
//!
//! `load` runs in each frame and asks the database for what is missing: the first rows for a new
//! filter, all of them again after a change of `Shared::events_gen`, more of them near the end of
//! the list. There is one question at a time; a new filter makes the answer to the old one void.

use std::collections::HashMap;
use std::mem::take;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::Win32::UI::Input::KeyboardAndMouse::{
    VIRTUAL_KEY, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_NEXT, VK_PRIOR, VK_UP,
};

use crate::apps::Registry;
use crate::events::store::{self, Filter};
use crate::events::{self, Group, Kind, Stored};
use crate::recorder::{lock, Reply, Shared};
use crate::ui::dialog::{Dialog, Look};
use crate::ui::gfx::{Align, Font, Gfx, Rect};
use crate::ui::kit::{self, edge, font, mix, rect, AppLine};
use crate::ui::screens::{Cmd, Page, Panel, Screen};
use crate::ui::scroll::Scroll;
use crate::ui::theme::Theme;
use crate::ui::widgets::{
    high_contrast_theme, Event, Menu, MenuItem, Role, TextBox, Ui, Widget, SEARCH_ID,
};
use crate::ui::{fmt, WM_QUERY_DONE};

/// True once `open` gives a page. Then it has an item in the navigation bar.
pub const READY: bool = true;

pub fn open(shared: &Arc<Shared>) -> Option<Box<dyn Screen>> {
    Some(Box::new(Events::new(shared.clone())))
}

const OWNER: u8 = Page::Events as u8;
const IDS: u32 = 0x3000_0000;
const GROUP: u32 = IDS + 0x100;
const UNREAD: u32 = IDS + 0x101;
const READ_ALL: u32 = IDS + 0x102;
const CLEAR: u32 = IDS + 0x103;
const SEARCH_CLEAR: u32 = IDS + 0x104;
const ALL_APPS: u32 = IDS + 0x105;
const NOTE: u32 = IDS + 0x106;
const BAR: u32 = IDS + 0x107;
const MORE: u32 = IDS + 0x108;
const GROUP_CHIP: u32 = IDS + 0x109;
const UNREAD_CHIP: u32 = IDS + 0x10A;
/// Actions of the filter menu: everything, and then each of `GROUPS`.
const PICK: u32 = IDS + 0x200;
/// The heading of a day has this plus its date as a number.
const DAYS: u32 = IDS + 0x100_0000;
/// The row of an event has this plus its ID.
const ROWS: u32 = IDS + 0x800_0000;
const ROW_IDS: u32 = 0x800_0000;

/// Rows per question, and how close to the end of them the next ones are fetched.
const PAGE: u32 = 200;
const AHEAD: f32 = 800.0;
/// How long typing has to rest before a search starts: it reads every event.
const REST: Duration = Duration::from_millis(250);

const ROW_H: f32 = 40.0;
const DAY_H: f32 = 44.0;
/// Below the last row of a day, inside and outside of its card.
const CARD_END: f32 = 8.0;
const GAP: f32 = 12.0;

const TEXT: Font = font(14, 400);
const SMALL: Font = font(12, 500);

const GROUPS: [(Group, &str); 7] = [
    (Group::Apps, "New and updated apps"),
    (Group::Privacy, "Camera, microphone, location"),
    (Group::Startup, "Startup and services"),
    (Group::Browser, "Browser extensions"),
    (Group::Slow, "Slowdowns"),
    (Group::Crashes, "Crashes and restarts"),
    (Group::Hardware, "Temperature and disks"),
];

struct Asked {
    id: u64,
    filter: Filter,
    gen: u32,
    /// These follow the rows there are.
    more: bool,
    limit: u32,
}

/// One card: the events of a day, which are neighbors in `Events::rows`.
#[derive(PartialEq, Debug)]
struct Day {
    /// Local date as `2026-12-26`.
    date: String,
    top: f32,
    first: usize,
    end: usize,
}

impl Day {
    fn row_top(&self, row: usize) -> f32 {
        self.top + DAY_H + (row - self.first) as f32 * ROW_H
    }

    fn bottom(&self) -> f32 {
        self.row_top(self.end) + CARD_END
    }
}

struct Events {
    shared: Arc<Shared>,
    search: TextBox,
    /// When the search text was changed last, until it is searched for.
    typed: Option<Instant>,
    /// A thread waits for the end of `REST`.
    resting: Arc<AtomicBool>,
    filter: Filter,
    /// Newest first; equal events in a row are one.
    rows: Vec<Stored>,
    /// The other events that a row stands for.
    same: HashMap<i64, Vec<i64>>,
    /// How many events the database gave, and the oldest of them.
    had: usize,
    oldest: Option<(i64, i64)>,
    days: Vec<Day>,
    /// What `rows` are the answer to: filter and `events_gen`.
    loaded: Option<(Filter, u32)>,
    /// There are older ones in the database.
    more: bool,
    asked: Option<Asked>,
    failed: bool,
    /// Nothing is asked before the next tick, after a failure.
    hold: bool,
    scroll: Scroll,
    /// Where the rows are.
    view: Rect,
    /// Place of the filter button and of "More".
    anchor: Rect,
    more_at: Rect,
    focus: Option<u32>,
    selected: Option<i64>,
    /// Row number of the selected one, also when it is gone.
    at: usize,
    reveal: bool,
    /// Gets the focus in the next frame.
    grab: Option<u32>,
    /// Today's date and what the time zone does, as of the last tick.
    clock: Clock,
    out: Vec<Cmd>,
}

impl Events {
    fn new(shared: Arc<Shared>) -> Events {
        Events {
            shared,
            search: TextBox::default(),
            typed: None,
            resting: Arc::default(),
            filter: Filter::default(),
            rows: Vec::new(),
            same: HashMap::new(),
            had: 0,
            oldest: None,
            days: Vec::new(),
            loaded: None,
            more: false,
            asked: None,
            failed: false,
            hold: false,
            scroll: Scroll::default(),
            view: Rect::default(),
            anchor: Rect::default(),
            more_at: Rect::default(),
            focus: None,
            selected: None,
            at: 0,
            reveal: false,
            grab: None,
            clock: Clock::now(),
            out: Vec::new(),
        }
    }

    // --- Data ---

    fn load(&mut self) {
        let same = |f: &Filter| *f == self.filter;
        if self.hold || self.asked.as_ref().is_some_and(|a| same(&a.filter)) {
            return;
        }
        let gen = self.shared.events_gen.load(Relaxed);
        let (mut before, mut limit) = (None, PAGE);
        if let Some((_, had)) = self.loaded.as_ref().filter(|l| same(&l.0)) {
            if *had != gen {
                limit = PAGE.max(self.had as u32);
            } else {
                let left = self.height() - self.scroll.y - self.view.h;
                before = self.oldest;
                if !self.more || left > AHEAD || before.is_none() {
                    return;
                }
            }
        }
        let f = self.filter.clone();
        let job = Box::new(move |db: &mut crate::db::Db| {
            store::page(db.conn(), &f, before, limit).map(Reply::Events)
        });
        match self.shared.ask_db(OWNER, job) {
            Some(id) => {
                self.asked = Some(Asked {
                    id,
                    filter: self.filter.clone(),
                    gen,
                    more: before.is_some(),
                    limit,
                })
            }
            None => self.fail(),
        }
    }

    fn fail(&mut self) {
        (self.failed, self.hold) = (true, true);
        if self.loaded.as_ref().is_some_and(|l| l.0 != self.filter) {
            // They would pass for the answer to this filter.
            self.set_rows(Vec::new(), false);
            self.loaded = None;
        }
    }

    /// What was sent to the writer just now is in the answer to the next question.
    fn ask_again(&mut self) {
        self.asked = None;
        self.hold = false;
        if let Some((_, gen)) = &mut self.loaded {
            *gen = gen.wrapping_sub(1);
        }
    }

    /// `keep`: the view stays with the event at its upper edge, unless that is the newest.
    fn set_rows(&mut self, rows: Vec<Stored>, keep: bool) {
        let first = self.first_seen();
        let seen = (first..self.rows.len()).take(50);
        let seen: Vec<_> = seen
            .map(|i| (self.rows[i].id, self.top_of(i) - self.scroll.y))
            .collect();
        self.rows.clear();
        self.same.clear();
        self.had = 0;
        self.oldest = None;
        self.add(rows);
        self.relist();
        if !keep {
            self.scroll.y = 0.0;
        } else if self.scroll.y > 0.0 {
            let there = seen.iter().find_map(|(id, at)| Some((self.find(*id)?, at)));
            if let Some((i, at)) = there {
                self.scroll.y = self.top_of(i) - at;
            }
        }
    }

    /// Appends older events, joining equal ones that follow each other on a day.
    fn add(&mut self, older: Vec<Stored>) {
        self.had += older.len();
        self.oldest = older.last().map(|s| (s.ev.t, s.id)).or(self.oldest);
        for s in older {
            let equal = |a: &&mut Stored| {
                (a.ev.kind, a.app, &a.ev.subject) == (s.ev.kind, s.app, &s.ev.subject)
                    && date_of(a.ev.t) == date_of(s.ev.t)
            };
            match self.rows.last_mut().filter(equal) {
                Some(row) => {
                    row.ev.n = row.ev.n.saturating_add(s.ev.n);
                    row.read &= s.read;
                    self.same.entry(row.id).or_default().push(s.id);
                }
                None => self.rows.push(s),
            }
        }
    }

    /// Sorts the rows into days.
    fn relist(&mut self) {
        self.days.clear();
        // Where the day began, so that not every time has to be converted.
        let mut start = None;
        for (i, s) in self.rows.iter().enumerate() {
            let same = start.is_some_and(|start| s.ev.t >= start);
            let date = (!same).then(|| date_of(s.ev.t));
            match (self.days.last_mut(), date) {
                (Some(day), None) => day.end = i + 1,
                (Some(day), Some(date)) if day.date == date => day.end = i + 1,
                (last, date) => {
                    let date = date.unwrap_or_default();
                    start = fmt::parse_local(&format!("{date} 00:00"));
                    let day = Day {
                        top: last.map_or(0.0, |d| d.bottom() + GAP),
                        date,
                        first: i,
                        end: i + 1,
                    };
                    self.days.push(day);
                }
            }
        }
        if let Some(i) = self.selected.and_then(|id| self.find(id)) {
            self.at = i;
        }
    }

    fn height(&self) -> f32 {
        self.days.last().map_or(0.0, |d| d.bottom() + GAP)
    }

    fn find(&self, id: i64) -> Option<usize> {
        self.rows.iter().position(|s| s.id == id)
    }

    /// Upper edge of a row, from the top of the list.
    fn top_of(&self, row: usize) -> f32 {
        let day = self.days.partition_point(|d| d.end <= row);
        self.days.get(day).map_or(0.0, |d| d.row_top(row))
    }

    /// The first row that is not above the view.
    fn first_seen(&self) -> usize {
        let y = self.scroll.y;
        let day = self.days.partition_point(|d| d.row_top(d.end) <= y);
        self.days.get(day).map_or(0, |d| {
            let above = ((y - d.row_top(d.first)) / ROW_H).max(0.0) as usize;
            (d.first + above).min(d.end - 1)
        })
    }

    // --- Input ---

    fn set_filter(&mut self, change: impl FnOnce(&mut Filter)) {
        change(&mut self.filter);
        self.hold = false;
    }

    /// Starts the search once typing has rested. True when it did.
    fn searched(&mut self) -> bool {
        let Some(at) = self.typed else { return false };
        if at.elapsed() < REST {
            if !self.resting.swap(true, Relaxed) {
                let (resting, shared) = (self.resting.clone(), self.shared.clone());
                let run = move || {
                    thread::sleep(REST);
                    resting.store(false, Relaxed);
                    shared.post(WM_QUERY_DONE);
                };
                // Without the thread the next tick does it.
                let _ = thread::Builder::new().name("search".into()).spawn(run);
            }
            return false;
        }
        self.search_now();
        true
    }

    fn search_now(&mut self) {
        self.typed = None;
        let text = self.search.text.trim().to_string();
        self.set_filter(|f| f.text = text);
    }

    fn write(&mut self, ev: &Event) -> bool {
        let before = self.search.text.clone();
        let used = self.search.on_event(ev);
        if self.search.text != before {
            self.typed = Some(Instant::now());
            self.searched();
        }
        used
    }

    fn clear_search(&mut self) -> bool {
        let had = self.search.clear();
        if had {
            self.search_now();
        }
        had
    }

    fn select(&mut self, id: i64) {
        self.selected = Some(id);
        if let Some(i) = self.find(id) {
            self.at = i;
        }
        self.reveal = true;
    }

    /// Moves the selection by a key. False when it is none of those keys or there are no rows.
    fn step(&mut self, vk: VIRTUAL_KEY, entering: bool) -> bool {
        let Some(last) = self.rows.len().checked_sub(1) else {
            return false;
        };
        let page = ((self.view.h / ROW_H) as usize).saturating_sub(1).max(1);
        let here = self.selected.and_then(|id| self.find(id));
        let to = match (vk, here) {
            (VK_HOME, _) => 0,
            (VK_END, _) => last,
            (VK_DOWN | VK_NEXT, _) if entering => 0,
            (VK_DOWN, Some(i)) => (i + 1).min(last),
            (VK_NEXT, Some(i)) => (i + page).min(last),
            (VK_UP, Some(i)) => i.saturating_sub(1),
            (VK_PRIOR, Some(i)) => i.saturating_sub(page),
            // It is gone, or there never was one.
            (VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT, None) if self.selected.is_some() => {
                self.at.min(last)
            }
            (VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT, None) => self.first_seen(),
            _ => return false,
        };
        self.select(self.rows[to].id);
        self.grab = Some(row_id(self.rows[to].id));
        true
    }

    fn act(&mut self, action: u32) -> bool {
        match action {
            GROUP => {
                let item = |action, name, group| {
                    MenuItem::new(name, action).checked(self.filter.group == group)
                };
                let groups = GROUPS.iter().zip(PICK + 1..);
                let unread = MenuItem::new("Unread only", UNREAD).checked(self.filter.unread);
                let items = std::iter::once(item(PICK, "All events", None))
                    .chain(groups.map(|((g, name), id)| item(id, name, Some(*g))))
                    .chain([MenuItem::separator(), unread]);
                let menu = Menu {
                    owner: GROUP,
                    anchor: self.anchor,
                    items: items.collect(),
                };
                self.out.push(Cmd::Menu(menu));
            }
            UNREAD | UNREAD_CHIP => self.set_filter(|f| f.unread = !f.unread),
            GROUP_CHIP => self.set_filter(|f| f.group = None),
            MORE => {
                let read = MenuItem::new("Mark all as read", READ_ALL);
                let read = if events::unread(&self.shared) > 0 {
                    read
                } else {
                    read.disabled("Every event is read")
                };
                // With a filter nobody knows whether there are others.
                let clear = MenuItem::new("Clear all\u{2026}", CLEAR);
                let clear = if !self.rows.is_empty() || self.filter != Filter::default() {
                    clear
                } else {
                    clear.disabled("There are no events")
                };
                self.out.push(Cmd::Menu(Menu {
                    owner: MORE,
                    anchor: self.more_at,
                    items: vec![read, clear],
                }));
            }
            ALL_APPS => self.set_filter(|f| f.app = None),
            SEARCH_CLEAR => {
                self.grab = Some(SEARCH_ID);
                self.clear_search();
            }
            READ_ALL => {
                store::mark_read(&self.shared, None);
                self.ask_again();
            }
            CLEAR => self.out.push(Cmd::Ask(Dialog {
                owner: OWNER,
                tag: CLEAR,
                title: "Clear all events?".into(),
                text: "Every event is deleted, read or not, also those that a filter hides now. \
                       This cannot be undone.\nThe graphs and the history of your apps stay."
                    .into(),
                check: None,
                buttons: vec![
                    ("Cancel".into(), Look::Plain),
                    ("Clear all".into(), Look::Danger),
                ],
            })),
            ROWS.. => {
                let id = |s: &&mut Stored| row_id(s.id) == action;
                let Some(s) = self.rows.iter_mut().find(id) else {
                    return false;
                };
                // The panel stores it for the newest; the others of the row are stored here.
                s.read = true;
                let id = s.id;
                for &other in self.same.get(&id).into_iter().flatten() {
                    store::mark_read(&self.shared, Some(other));
                }
                self.selected = Some(id);
                self.out.push(Cmd::Open(Panel::Event(id)));
            }
            _ => {
                let Some(i) = action.checked_sub(PICK) else {
                    return false;
                };
                let group = i.checked_sub(1).and_then(|i| GROUPS.get(i as usize));
                self.set_filter(|f| f.group = group.map(|g| g.0));
            }
        }
        true
    }

    // --- Drawing ---

    fn draw_search(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        let mut field = r;
        let mut chip = None;
        if let Some(app) = self.filter.app {
            let name = lock(&self.shared.apps).meta(app).map(|m| m.name.clone());
            let name = name.unwrap_or("Unknown app".into());
            let text = format!("Only {name}");
            let w = (g.text_width(&text, SMALL).ceil() + 45.0).min(r.w * 0.45);
            field.w -= w + 8.0;
            let at = rect(field.x + field.w + 8.0, r.y, w, r.h);
            kit::pill(g, ui, ALL_APPS, at, t);
            let label = rect(at.x + 14.0, at.y, w - 44.0, at.h);
            g.text(&text, label, SMALL, t.text, Align::Left);
            let icon = rect(at.x + w - 26.0, at.y + at.h / 2.0 - 7.0, 14.0, 14.0);
            g.icon("close", icon, t.text);
            chip = Some(Widget {
                action: ALL_APPS,
                ..Widget::new(
                    ALL_APPS,
                    Role::Button,
                    at,
                    format!("{text}. Show all apps again"),
                )
            });
        }
        let focused = ui.focus == Some(SEARCH_ID);
        let line = edge(t).or(focused.then_some((t.focus, 1.0)));
        g.rrect(field, r.h / 2.0, Some(t.search), line);
        let icon = rect(field.x + 12.0, r.y + r.h / 2.0 - 8.0, 16.0, 16.0);
        g.icon("magnifier", icon, t.text_secondary);
        let clear = rect(field.x + field.w - 28.0, r.y + r.h / 2.0 - 11.0, 22.0, 22.0);
        let inner = rect(field.x + 36.0, r.y, (field.w - 70.0).max(0.0), r.h);
        self.search.draw(g, inner, "Search", focused, t);
        let has = !self.search.text.is_empty();
        if has {
            field.w -= 32.0;
        }
        ui.add(Widget {
            value: self.search.text.clone(),
            ..Widget::new(SEARCH_ID, Role::Edit, field, "Search events")
        });
        if has {
            let icon = ("close", 14.0);
            kit::icon_button(g, ui, SEARCH_CLEAR, clear, icon, "Clear search", t);
        }
        if let Some(chip) = chip {
            ui.add(chip);
        }
    }

    /// The filter button, a chip for each active filter, and "More" at the right.
    fn draw_filters(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        let group = GROUPS.iter().find(|x| Some(x.0) == self.filter.group);
        let text = group.map_or("All events", |x| x.1);
        let w = kit::choice_width(g, "Filter");
        self.anchor = rect(r.x, r.y, w, r.h);
        let name = format!("Filter: {text}");
        kit::choice(g, ui, GROUP, self.anchor, "Filter", name, t);
        let more_w = kit::button_width(g, "More");
        self.more_at = rect(r.x + r.w - more_w, r.y, more_w, r.h);
        let mut x = r.x + w + 8.0;
        let chips = [
            (GROUP_CHIP, group.map(|x| x.1)),
            (UNREAD_CHIP, self.filter.unread.then_some("Unread only")),
        ];
        for (id, text) in chips {
            let Some(text) = text else { continue };
            let most = (self.more_at.x - 8.0 - x).max(0.0);
            let w = (g.text_width(text, SMALL).ceil() + 45.0).min(most);
            let at = rect(x, r.y, w, r.h);
            kit::pill(g, ui, id, at, t);
            let label = rect(at.x + 14.0, at.y, w - 44.0, at.h);
            g.text(text, label, SMALL, t.text, Align::Left);
            let icon = rect(at.x + w - 26.0, at.y + at.h / 2.0 - 7.0, 14.0, 14.0);
            g.icon("close", icon, t.text);
            ui.add(Widget {
                action: id,
                ..Widget::new(id, Role::Button, at, format!("{text}. Remove this filter"))
            });
            x += w + 8.0;
        }
        kit::button(g, ui, MORE, self.more_at, "More", Look::Plain, true, t);
    }

    /// What to say in place of the rows.
    fn note(&self) -> (&'static str, &'static str) {
        match &self.loaded {
            _ if self.failed => (
                "Events cannot be read now",
                "The history file cannot be used. This page tries again by itself.",
            ),
            None => ("Reading events", ""),
            Some((f, _)) if *f == Filter::default() => (
                "No events yet",
                "New apps, use of the camera and microphone, crashes and other changes on this PC \
                 will be listed here.",
            ),
            Some(_) => (
                "No event matches",
                "Try another search or choose another filter.",
            ),
        }
    }

    fn draw_rows(&self, g: &mut Gfx, ui: &mut Ui, t: &Theme) {
        let view = self.view;
        let off = view.y - self.scroll.y;
        let names = lock(&self.shared.apps);
        for day in &self.days {
            let (top, bottom) = (day.top + off, day.bottom() + off);
            if bottom <= view.y {
                continue;
            }
            if top >= view.y + view.h {
                break;
            }
            if top + DAY_H > view.y {
                let at = rect(view.x + 16.0, top + 4.0, view.w - 32.0, DAY_H - 8.0);
                let number: String = day.date.chars().filter(char::is_ascii_digit).collect();
                let id = DAYS + number.parse::<u32>().unwrap_or(0) % (ROWS - DAYS);
                let name = self.clock.day_name(&day.date);
                g.text(&name, at, font(14, 700), t.text, Align::Left);
                ui.add(Widget::new(id, Role::Text, at, name));
            }
            let above = ((view.y - top - DAY_H) / ROW_H).max(0.0) as usize;
            for i in (day.first + above)..day.end {
                let y = day.row_top(i) + off;
                if y >= view.y + view.h {
                    break;
                }
                let s = &self.rows[i];
                let r = rect(view.x, y, view.w, ROW_H);
                draw_row(g, ui, r, s, &names, self.selected == Some(s.id), t);
            }
        }
    }
}

fn row_id(id: i64) -> u32 {
    ROWS + id.rem_euclid(i64::from(ROW_IDS)) as u32
}

/// `2026-12-26`, local. Empty for a time no calendar has.
fn date_of(t: i64) -> String {
    fmt::axis_time(t, i64::MAX)
}

pub(super) fn unix_now() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |d| d.as_secs() as i64)
}

/// The local calendar, as far as headings need it.
#[derive(Clone, PartialEq, Debug)]
pub(super) struct Clock {
    today: String,
    yesterday: String,
    /// Two times half a year apart: another zone moves at least one of them.
    zone: [Option<i64>; 2],
}

impl Clock {
    pub(super) fn now() -> Clock {
        Clock::at(unix_now())
    }

    fn at(now: i64) -> Clock {
        let today = date_of(now);
        // From noon, as a day can have 23 or 25 hours.
        let noon = fmt::parse_local(&format!("{today} 12:00")).unwrap_or(now);
        Clock {
            yesterday: date_of(noon - 86_400),
            zone: ["2026-01-01 12:00", "2026-07-01 12:00"].map(fmt::parse_local),
            today,
        }
    }

    /// `date` is as `date_of` gives it.
    fn day_name(&self, date: &str) -> String {
        if date == self.today {
            "Today".into()
        } else if date == self.yesterday {
            "Yesterday".into()
        } else if date.get(..5) == self.today.get(..5) {
            let noon = fmt::parse_local(&format!("{date} 12:00"));
            noon.map_or(date.into(), |t| fmt::axis_time(t, 366 * 86_400))
        } else {
            date.into()
        }
    }

    pub(super) fn day_of(&self, t: i64) -> String {
        self.day_name(&date_of(t))
    }
}

/// The sign of a kind, in `r`: in the text color, filled only when it needs attention.
pub(super) fn sign(g: &mut Gfx, kind: Kind, r: Rect, t: &Theme) {
    let ink = match kind {
        Kind::Crash | Kind::Unexpected | Kind::TempHigh | Kind::DiskHealth => {
            g.rrect(r, r.h * 0.3, Some(t.return_live), None);
            t.on_return_live
        }
        _ => t.text,
    };
    if kind == Kind::NewApp {
        g.text("+1", r, font(12, 700), ink, Align::Center);
    } else {
        let size = (r.h * 0.67).round();
        let (x, y) = (r.x + (r.w - size) / 2.0, r.y + (r.h - size) / 2.0);
        g.icon(kind.icon(), rect(x, y, size, size), ink);
    }
}

/// What an event is about, for a line of text.
pub(super) struct Subject {
    /// Name of the app, or else what the event says itself. Can be empty.
    pub name: String,
    /// What the event says besides the app, or else who the app is from.
    pub by: String,
    pub unsigned: bool,
    /// ID and path.
    pub app: Option<(u32, String)>,
}

pub(super) fn subject(names: &Registry, s: &Stored) -> Subject {
    let known = s.app.and_then(|id| Some((id, names.meta(id)?)));
    let Some((id, meta)) = known else {
        return Subject {
            name: s.ev.subject.clone(),
            by: String::new(),
            unsigned: false,
            app: None,
        };
    };
    // The app is the one that has added it, such as a browser.
    let item = matches!(s.ev.kind.group(), Group::Startup | Group::Browser);
    let item = item && !s.ev.subject.is_empty() && s.ev.subject != meta.name;
    let unsigned = !item && meta.by() == "Unsigned";
    let by = if item { &s.ev.subject } else { meta.by() };
    Subject {
        name: meta.name.clone(),
        by: by.into(),
        unsigned,
        app: Some((id, meta.path.clone())),
    }
}

fn draw_row(
    g: &mut Gfx,
    ui: &mut Ui,
    r: Rect,
    s: &Stored,
    names: &Registry,
    selected: bool,
    t: &Theme,
) {
    let id = row_id(s.id);
    if selected || ui.hot == Some(id) {
        let at = rect(r.x + 4.5, r.y + 0.5, r.w - 9.0, r.h - 1.0);
        let fill = (!high_contrast_theme(t)).then(|| mix(t.bg_bottom, t.text, 0.07));
        g.rrect(at, 6.0, fill, edge(t));
    }
    if !s.read {
        let dot = rect(r.x + 10.0, r.y + r.h / 2.0 - 3.0, 6.0, 6.0);
        g.rrect(dot, 3.0, Some(t.accent), None);
    }
    let what = subject(names, s);
    let time = fmt::axis_time(s.ev.t, 0);
    let at = rect(r.x + 24.0, r.y, 64.0, r.h);
    g.text(&time, at, TEXT, t.text_secondary, Align::Left);
    sign(g, s.ev.kind, rect(r.x + 98.0, r.y + 8.0, 24.0, 24.0), t);

    let title = s.ev.kind.title();
    let left = r.x + 134.0;
    let mut end = r.x + r.w - 16.0;
    // Without a name, the title is all there is to say.
    let name = if what.name.is_empty() {
        title
    } else {
        let w = (g.text_width(title, TEXT).ceil() + 1.0).min((end - left) * 0.5);
        let at = rect(end - w, r.y, w, r.h);
        g.text(title, at, TEXT, t.text_secondary, Align::Right);
        end -= w + 16.0;
        &what.name
    };
    let at = rect(left, r.y, (end - left).max(0.0), r.h);
    if let Some((app, path)) = &what.app {
        let tag_w = g.text_width("Unsigned", SMALL).ceil() + 29.0;
        let line = AppLine {
            app: *app,
            name,
            path,
            by: if what.unsigned { "" } else { &what.by },
            procs: s.ev.n,
            running: false,
        };
        let room = if what.unsigned { tag_w } else { 0.0 };
        let at = rect(at.x, at.y, (at.w - room).max(0.0), at.h);
        let x = kit::app_name(g, ui, at, &line, t);
        if what.unsigned {
            let at = (x + 12.0, r.y + r.h / 2.0);
            kit::tag(g, at, "Unsigned", (t.unsigned, t.on_unsigned), t);
        }
    } else {
        let count = (s.ev.n > 1).then(|| format!("\u{D7}{}", s.ev.n));
        let count_w = match &count {
            Some(c) => g.text_width(c, SMALL).ceil() + 1.0,
            None => 0.0,
        };
        let w = g.text_width(name, font(14, 700)).ceil() + 1.0;
        let w = w.min((at.w - count_w - 6.0).max(0.0));
        let name_at = rect(at.x, at.y, w, at.h);
        let weight = if s.read { 400 } else { 700 };
        g.text(name, name_at, font(14, weight), t.text, Align::Left);
        if let Some(count) = count {
            let at = rect(at.x + w + 6.0, at.y, count_w, at.h);
            g.text(&count, at, SMALL, t.text_secondary, Align::Left);
        }
    }
    let mut spoken = format!("{time}, {title}");
    for part in [&what.name, &what.by] {
        if !part.is_empty() {
            spoken += ", ";
            spoken += part;
        }
    }
    if s.ev.n > 1 {
        spoken += &format!(", {} times", s.ev.n);
    }
    ui.add(Widget {
        action: id,
        selected,
        value: if s.read { "" } else { "unread" }.into(),
        ..Widget::new(id, Role::ListItem, r, spoken)
    });
}

impl Screen for Events {
    fn draw(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        self.load();
        if let Some(id) = self.grab.take() {
            ui.focus = Some(id);
            ui.keyboard |= id != SEARCH_ID;
        }
        let wide = (r.w - 32.0).max(0.0);
        self.draw_search(g, ui, rect(r.x + 16.0, r.y + 18.0, wide, 32.0), t);
        self.draw_filters(g, ui, rect(r.x + 16.0, r.y + 62.0, wide, 28.0), t);
        self.view = rect(r.x + 16.0, r.y + 104.0, wide, (r.h - 104.0).max(0.0));
        self.scroll.set(self.view, self.height());
        if take(&mut self.reveal) {
            if let Some(i) = self.selected.and_then(|id| self.find(id)) {
                let top = self.top_of(i);
                // With the heading, if it is the first row.
                let above = if i == 0 { 0.0 } else { top };
                self.scroll.reveal(above, top + ROW_H + CARD_END);
                self.scroll.set(self.view, self.height());
            }
        }
        if self.rows.is_empty() {
            let (title, text) = self.note();
            let at = rect(self.view.x + 24.0, self.view.y + 48.0, wide - 48.0, 24.0);
            g.text(title, at, font(16, 700), t.text, Align::Center);
            let mut all = title.to_string();
            let y = at.y + 32.0;
            if !text.is_empty() {
                // Not wider than it is easy to read, and in the middle as a whole.
                let w = g.text_width(text, TEXT).ceil() + 1.0;
                let w = w.min(at.w).min(420.0);
                let x = at.x + (at.w - w) / 2.0;
                g.paragraph(text, (x, y), w, TEXT, Some(t.text_secondary));
                all = format!("{title}. {text}");
            }
            ui.add(Widget::new(
                NOTE,
                Role::Text,
                rect(at.x, at.y, at.w, 90.0),
                all,
            ));
            return;
        }
        let from = ui.widgets.len();
        g.push_clip(rect(r.x, self.view.y, r.w, self.view.h));
        self.draw_rows(g, ui, t);
        g.pop_clip();
        ui.cut(from, self.view);
        self.scroll.draw(g, ui, BAR, t);
    }

    fn on_event(&mut self, ev: &Event) -> bool {
        match *ev {
            Event::Tick => {
                self.hold = false;
                let clock = Clock::now();
                let turned = clock != self.clock;
                if turned {
                    self.clock = clock;
                    self.relist();
                }
                let gen = self.shared.events_gen.load(Relaxed);
                let old = self.loaded.as_ref().is_none_or(|l| l.1 != gen);
                self.searched() | turned | old
            }
            Event::QueryDone => self.searched(),
            Event::Action(a) => self.act(a),
            Event::Answer {
                tag: CLEAR,
                button: 1,
                ..
            } => {
                store::clear(&self.shared);
                self.ask_again();
                // The IDs start again, so an open event would become another.
                self.out.push(Cmd::Close);
                true
            }
            Event::Filter(app) => {
                self.search.clear();
                self.typed = None;
                self.set_filter(|f| {
                    *f = Filter {
                        app: Some(app),
                        ..Filter::default()
                    }
                });
                true
            }
            Event::Focus(id) => {
                self.focus = id;
                let row = id.filter(|id| (ROWS..ROWS + ROW_IDS).contains(id));
                let row = row.and_then(|id| self.rows.iter().find(|s| row_id(s.id) == id));
                let row = row.map(|s| s.id);
                if let Some(id) = row {
                    self.select(id);
                }
                row.is_some()
            }
            Event::Key { vk, .. } => {
                let vk = VIRTUAL_KEY(vk);
                if vk == VK_ESCAPE {
                    return self.clear_search();
                }
                let in_search = self.focus == Some(SEARCH_ID);
                let in_rows = (self.focus).is_none_or(|id| (ROWS..ROWS + ROW_IDS).contains(&id));
                let into = in_search && matches!(vk, VK_DOWN | VK_NEXT);
                if in_rows || into {
                    return self.step(vk, into);
                }
                in_search && self.write(ev)
            }
            Event::Char(_) => self.focus == Some(SEARCH_ID) && self.write(ev),
            Event::MouseDown { .. } => {
                // The row under the pointer has just got the focus. It must not move away.
                self.reveal = false;
                self.scroll.on_event(ev)
            }
            Event::Wheel { .. }
            | Event::MouseMove { .. }
            | Event::MouseUp { .. }
            | Event::MouseLeave => self.scroll.on_event(ev),
            _ => false,
        }
    }

    fn on_reply(&mut self, id: u64, reply: Reply) -> bool {
        let Some(asked) = self.asked.take_if(|a| a.id == id) else {
            return false; // for another filter
        };
        let Reply::Events(rows) = reply else {
            self.fail();
            return true;
        };
        self.failed = false;
        self.more = rows.len() >= asked.limit as usize;
        if asked.more {
            self.add(rows);
            self.relist();
        } else {
            let keep = self.loaded.as_ref().is_some_and(|l| l.0 == asked.filter);
            self.set_rows(rows, keep);
            self.loaded = Some((asked.filter, asked.gen));
        }
        true
    }

    fn commands(&mut self) -> Vec<Cmd> {
        take(&mut self.out)
    }

    fn badge(&self) -> u32 {
        events::unread(&self.shared)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::path::PathBuf;
    use std::thread::JoinHandle;

    use super::*;
    use crate::events::{on_db, test_writer, Who};
    use crate::recorder::WriterMsg;
    use crate::ui::gfx::testutil::out_dir;
    use crate::ui::theme::{resolve, Accent, Color, Mode};
    use crate::ui::widgets::popup;

    /// Noon of a day far from any change of the clocks.
    pub fn noon() -> i64 {
        fmt::parse_local("2026-12-16 12:00").unwrap()
    }

    pub fn event(kind: Kind, t: i64, app: Option<u32>, subject: &str) -> events::Event {
        events::Event {
            t,
            until: t,
            kind,
            who: app.map_or(Who::Nobody, Who::App),
            key: format!("{subject}{t}"),
            subject: subject.into(),
            detail: String::new(),
            n: 1,
        }
    }

    /// A screen with a real database behind it.
    pub struct Bench {
        pub shared: Arc<Shared>,
        pub screen: Box<dyn Screen>,
        pub ui: Ui,
        dir: PathBuf,
        thread: Option<JoinHandle<()>>,
    }

    impl Bench {
        pub fn new(name: &str, evs: Vec<events::Event>) -> Bench {
            let (shared, dir, thread) = test_writer(name);
            {
                let mut apps = lock(&shared.apps);
                for (exe, name, by) in [
                    ("note.exe", "Quick Notes", "Harbor Labs LLC"),
                    ("chat.exe", "Chatter", "Northwind Traders"),
                    ("web.exe", "Web Browser", "Soundworks"),
                ] {
                    let id = apps.intern(&format!(r"C:\Apps\{exe}"));
                    apps.set_info(id, name, by);
                }
            }
            let b = Bench {
                screen: open(&shared).unwrap(),
                shared,
                ui: Ui::default(),
                dir,
                thread: Some(thread),
            };
            b.put(evs);
            b
        }

        pub fn put(&self, evs: Vec<events::Event>) {
            let to = self.shared.clone();
            on_db(&self.shared, move |c| {
                store::put(c, &evs).unwrap();
                store::refresh(&to, c).unwrap();
            })
            .unwrap();
        }

        pub fn frame(&mut self) {
            let mut g = Gfx::offscreen(853, 843, 96.0).unwrap();
            let t = resolve(Mode::Light, Accent::Teal);
            self.ui.begin();
            g.begin(t.bg_bottom);
            let r = rect(0.0, 0.0, 853.0, 843.0);
            self.screen.draw(&mut g, &mut self.ui, r, &t);
            assert!(!g.end());
        }

        /// Hands over what the database has answered. False when there was nothing.
        pub fn replies(&mut self) -> bool {
            on_db(&self.shared, |_| ()).unwrap();
            let all = take(&mut *lock(&self.shared.replies));
            let any = !all.is_empty();
            for (id, reply) in all {
                self.screen.on_reply(id, reply);
            }
            any
        }

        /// A tick, and frames until nothing is asked any more.
        pub fn settle(&mut self) {
            self.screen.on_event(&Event::Tick);
            self.frame();
            while self.replies() {
                self.frame();
            }
            let focus = self.ui.focus;
            self.screen.on_event(&Event::Focus(focus));
        }

        pub fn names(&self, role: Role) -> Vec<String> {
            let all = self.ui.widgets.iter().filter(|w| w.role == role);
            all.map(|w| w.name.clone()).collect()
        }

        pub fn press(&mut self, name: &str) -> Vec<Cmd> {
            let w = self.ui.widgets.iter().find(|w| w.name.contains(name));
            let w = w.unwrap_or_else(|| panic!("no {name}"));
            assert!(w.enabled && w.action != 0, "{w:?}");
            let action = w.action;
            self.screen.on_event(&Event::Action(action));
            self.settle();
            self.screen.commands()
        }

        fn key(&mut self, vk: VIRTUAL_KEY) -> bool {
            let ev = Event::Key {
                vk: vk.0,
                ctrl: false,
                shift: false,
            };
            let used = self.screen.on_event(&ev);
            self.settle();
            used
        }
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let writer = self.shared.writer.get().unwrap();
            let _ = writer.send(WriterMsg::Stop);
            let _ = self.thread.take().unwrap().join();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn stored(id: i64, t: i64) -> Stored {
        Stored {
            id,
            ev: event(Kind::Hang, t, None, &id.to_string()),
            app: None,
            read: true,
        }
    }

    #[test]
    fn days_are_those_of_the_local_calendar() {
        let at = |s: &str| fmt::parse_local(s).unwrap();
        let mut page = Events::new(Shared::new(None));
        page.set_rows(
            vec![
                stored(5, at("2026-12-16 00:00")),
                stored(4, at("2026-12-16 00:00") - 1),
                stored(3, at("2026-12-15 00:00")),
                stored(2, at("2026-12-14 09:00")),
                stored(1, at("2025-12-16 09:00")),
            ],
            false,
        );
        let days = page.days.iter().map(|d| (d.date.as_str(), d.first, d.end));
        assert_eq!(
            days.collect::<Vec<_>>(),
            [
                ("2026-12-16", 0, 1),
                ("2026-12-15", 1, 3),
                ("2026-12-14", 3, 4),
                ("2025-12-16", 4, 5)
            ]
        );
        let names = |now: i64| {
            let clock = Clock::at(now);
            let days = page.days.iter().map(|d| clock.day_name(&d.date));
            days.collect::<Vec<_>>().join(", ")
        };
        let day = "2026-12-16 23:59";
        assert_eq!(names(at(day)), "Today, Yesterday, Dec 14, 2025-12-16");
        // One minute later all of it has moved on.
        assert_eq!(names(at(day) + 60), "Yesterday, Dec 15, Dec 14, 2025-12-16");
        // Places go up from one to the next, and back from place to row.
        for (row, y) in [(0, 44.0), (1, 148.0), (2, 188.0), (3, 292.0)] {
            assert_eq!(page.top_of(row), y);
            page.scroll.y = y;
            assert_eq!(page.first_seen(), row);
        }
    }

    #[test]
    fn filters_and_search() {
        let t = noon();
        let mut b = Bench::new(
            "page-filters",
            vec![
                event(Kind::NewApp, t, Some(1), "Quick Notes"),
                event(Kind::Mic, t + 1, Some(2), "chat.exe"),
                event(Kind::ExtAdded, t + 2, Some(3), "Dark Reader"),
                event(Kind::Crash, t + 3, Some(9), "lost.exe"),
                event(Kind::Sleep, t + 4, None, ""),
            ],
        );
        b.settle();
        let rows = |b: &Bench| {
            let all = b.names(Role::ListItem);
            all.iter().map(|n| n[10..].to_string()).collect::<Vec<_>>()
        };
        let all = [
            "PC went to sleep",
            "App crashed, lost.exe",
            "Browser extension added, Web Browser, Dark Reader",
            "Microphone used, Chatter, Northwind Traders",
            "New app, Quick Notes, Harbor Labs LLC",
        ];
        assert_eq!(rows(&b), all);
        assert_eq!(b.screen.badge(), 4);

        let menu = b.press("Filter: All events");
        assert!(matches!(&menu[..], [Cmd::Menu(m)] if m.owner == GROUP));
        for (i, (group, name)) in GROUPS.iter().enumerate() {
            b.screen.on_event(&Event::Action(PICK + 1 + i as u32));
            b.settle();
            let want = Kind::ALL.iter().filter(|k| k.group() == *group);
            let want: Vec<_> = want.map(|k| k.title()).collect();
            let of_group = |n: &&&str| want.iter().any(|w| n.starts_with(w));
            assert_eq!(
                rows(&b),
                all.iter().filter(of_group).copied().collect::<Vec<_>>(),
                "{name}"
            );
            assert!(b.ui.get(GROUP).unwrap().name.contains(name));
        }
        // Nothing of the last group: says so, and that is not "none yet".
        assert!(b.names(Role::Text)[0].starts_with("No event matches"));
        b.screen.on_event(&Event::Action(PICK));
        b.screen.on_event(&Event::Action(UNREAD));
        b.settle();
        assert_eq!(rows(&b), all[1..]);
        b.screen.on_event(&Event::Action(READ_ALL));
        b.settle();
        assert_eq!((rows(&b).len(), b.screen.badge()), (0, 0));
        assert_eq!(crate::events::unread(&b.shared), 0);
        b.screen.on_event(&Event::Action(UNREAD));
        b.settle();
        assert_eq!(rows(&b), all);

        // Typing searches only after a pause.
        b.ui.focus = Some(SEARCH_ID);
        b.settle();
        for c in "READER".chars() {
            assert!(b.screen.on_event(&Event::Char(c)));
        }
        b.frame();
        assert!(!b.replies(), "asked while typing");
        thread::sleep(REST);
        b.settle();
        assert_eq!(rows(&b), all[2..3]);
        assert!(b.key(VK_ESCAPE) && !b.key(VK_ESCAPE));
        assert_eq!(rows(&b), all);

        // From another page, only one app.
        b.screen.on_event(&Event::Action(UNREAD));
        b.settle();
        b.screen.on_event(&Event::Filter(2));
        b.settle();
        assert_eq!(rows(&b), all[3..4]);
        b.press("Only Chatter");
        assert_eq!(rows(&b), all);

        // Opening one marks it at once.
        b.put(vec![event(Kind::Mic, t + 9, Some(2), "chat.exe")]);
        b.settle();
        assert_eq!(b.ui.get(row_id(6)).unwrap().value, "unread");
        assert_eq!(b.press("12:00:09"), [Cmd::Open(Panel::Event(6))]);
        let row = b.ui.get(row_id(6)).unwrap();
        assert!(row.value.is_empty() && row.selected);
    }

    #[test]
    fn keys_go_through_more_than_was_loaded() {
        let t = noon();
        let evs = (0..250).map(|i| event(Kind::Hang, t - i * 600, None, &format!("a{i}.exe")));
        let mut b = Bench::new("page-keys", evs.collect());
        b.settle();
        assert!(b.names(Role::ListItem).len() < 25, "only what is seen");
        for n in 0..250 {
            assert!(b.key(VK_DOWN));
            // The first press takes the first row.
            let row = b.ui.focused().expect("a row that is drawn");
            assert_eq!((row.id, row.rect.h), (row_id(n + 1), ROW_H));
        }
        assert!(b.key(VK_HOME));
        assert_eq!(b.ui.focus, Some(row_id(1)));
        assert!(b.key(VK_END) && b.key(VK_PRIOR));
        assert!(b.ui.focused().is_some());
    }

    #[test]
    fn new_events_do_not_move_what_is_looked_at() {
        let t = noon();
        let evs = (0..300).map(|i| event(Kind::Hang, t - i * 600, None, &format!("a{i}.exe")));
        let mut b = Bench::new("page-place", evs.collect());
        b.settle();
        // At the top a new one is seen at once.
        b.put(vec![event(Kind::Hang, t + 1, None, "b.exe")]);
        b.settle();
        assert!(b.names(Role::ListItem)[0].ends_with("b.exe"));
        let (x, y) = (300.0, 400.0);
        let delta = -13.7;
        b.screen.on_event(&Event::Wheel { x, y, delta });
        b.settle();
        let places = |b: &Bench| {
            let rows = b.ui.widgets.iter().filter(|w| w.role == Role::ListItem);
            rows.map(|w| (w.id, w.rect.y)).collect::<Vec<_>>()
        };
        let before = places(&b);
        assert!(before.len() > 10);
        // Of today, and of a new day.
        for t in [t + 2, t + 86_400] {
            b.put(vec![event(Kind::Hang, t, None, "c.exe")]);
            b.settle();
            assert_eq!(places(&b), before);
        }
        // Without them the view goes to what is left.
        on_db(&b.shared, |c| c.execute("DELETE FROM event WHERE id>9", []))
            .unwrap()
            .unwrap();
        b.put(Vec::new());
        b.settle();
        assert_eq!(places(&b).len(), 9);
    }

    #[test]
    fn late_and_failed_answers() {
        let t = noon();
        let mut b = Bench::new("page-late", vec![event(Kind::Hang, t, None, "a.exe")]);
        b.frame();
        assert!(b.names(Role::Text)[0].starts_with("Reading"));
        // The question without a filter is on its way when a filter comes.
        b.screen.on_event(&Event::Action(PICK + 1));
        b.frame();
        on_db(&b.shared, |_| ()).unwrap();
        let mut all = take(&mut *lock(&b.shared.replies)).into_iter();
        let (id, reply) = all.next().unwrap();
        assert!(!b.screen.on_reply(id, reply));
        b.frame();
        assert!(b.names(Role::ListItem).is_empty());
        let (id, _) = all.next().unwrap();
        // One that fails is told, is not "none", and is asked again only at the next tick.
        assert!(b.screen.on_reply(id, Reply::Failed));
        b.frame();
        assert!(b.names(Role::Text)[0].starts_with("Events cannot be read"));
        assert!(!b.replies());
        b.settle();
        assert!(b.names(Role::Text)[0].starts_with("No event matches"));

        // Without a history file.
        let mut page = Events::new(Shared::new(None));
        page.load();
        assert!(page.failed && page.note().0.starts_with("Events cannot"));
    }

    #[test]
    fn equal_events_in_a_row_are_one() {
        let t = noon();
        let hang = |at, who| event(Kind::Hang, at, None, who);
        let mut evs = vec![
            hang(t, "a"),
            hang(t - 1, "a"),
            hang(t - 2, "b"),
            hang(t - 3, "a"),
        ];
        for (e, n) in evs.iter_mut().zip(0..) {
            e.key = format!("{n}");
        }
        let mut b = Bench::new("page-join", evs);
        b.settle();
        let rows = b.names(Role::ListItem);
        assert_eq!(rows.len(), 3);
        assert!(rows[0].ends_with("2 times"), "{rows:?}");
        // Opening the row reads all of it.
        let first =
            b.ui.widgets
                .iter()
                .find(|w| w.role == Role::ListItem)
                .unwrap();
        let action = first.action;
        b.screen.on_event(&Event::Action(action));
        b.settle();
        assert_eq!(crate::events::unread(&b.shared), 3);
    }

    #[test]
    fn clear_all_asks_first() {
        let t = noon();
        let mut b = Bench::new("page-clear", vec![event(Kind::Hang, t, None, "a.exe")]);
        b.settle();
        b.screen.on_event(&Event::Action(CLEAR));
        let asked = b.screen.commands();
        let [Cmd::Ask(d)] = &asked[..] else {
            panic!("{asked:?}");
        };
        assert_eq!((d.owner, d.buttons[0].0.as_str()), (OWNER, "Cancel"));
        let answer = |button| Event::Answer {
            tag: CLEAR,
            button,
            checked: false,
        };
        b.screen.on_event(&answer(0));
        b.settle();
        assert_eq!(b.names(Role::ListItem).len(), 1);
        b.screen.on_event(&answer(1));
        b.settle();
        assert_eq!(b.screen.commands(), [Cmd::Close]);
        assert!(b.names(Role::Text)[0].starts_with("No events yet"));
    }

    // --- Pictures ---

    pub fn contrast() -> Theme {
        let (black, white) = (Color(0xFF00_0000), Color(0xFFFF_FFFF));
        let mark = Color(0xFF1A_EBFF);
        let mut t = resolve(Mode::Dark, Accent::Teal);
        for c in [
            &mut t.bg_top,
            &mut t.bg_bottom,
            &mut t.nav,
            &mut t.nav_pill,
            &mut t.tab_idle,
            &mut t.period_button,
            &mut t.search,
            &mut t.panel,
            &mut t.card,
            &mut t.tile,
            &mut t.unread_row,
            &mut t.unsigned,
            &mut t.on_accent,
            &mut t.on_badge,
            &mut t.on_return_live,
            &mut t.on_clear_all,
        ] {
            *c = black;
        }
        for c in [&mut t.text, &mut t.text_secondary, &mut t.on_unsigned] {
            *c = white;
        }
        for c in [
            &mut t.accent,
            &mut t.event_badge,
            &mut t.new_badge,
            &mut t.return_live,
            &mut t.clear_all,
        ] {
            *c = mark;
        }
        t
    }

    /// Made-up events of every kind over several days, with the newest at `now`.
    pub fn sample(now: i64) -> Vec<events::Event> {
        let mut out = Vec::new();
        for (i, kind) in (0i64..).zip(Kind::ALL) {
            let app = match kind.group() {
                Group::Apps | Group::Privacy | Group::Slow | Group::Browser => {
                    Some(1 + i as u32 % 3)
                }
                Group::Crashes if i % 2 == 0 => Some(1),
                _ => None,
            };
            let subject = match kind {
                Kind::ServiceAdded => "7 services",
                Kind::ExtAdded => "Dark pages for every site, with a very long name of its own",
                Kind::StartupAdded => "Harbor Updater",
                Kind::DiskHealth => "Samsung SSD 990 PRO 2TB",
                Kind::Start | Kind::Shutdown | Kind::Sleep | Kind::Wake | Kind::Unexpected => "",
                _ => "Something",
            };
            let mut e = event(kind, now - i * i * 700, app, subject);
            e.n = [1, 1, 12, 1, 300][i as usize % 5];
            e.until = e.t + [0, 95, 4000][i as usize % 3];
            e.detail = match i % 3 {
                0 => String::new(),
                1 => "From: 1.2.0\nTo: 1.3.0\nFolder: C:\\Users\\Somebody\\AppData\\Local\\Programs\\\
                      a-very-long-folder-name-without-spaces\\another-long-one\\app-1.3.0"
                    .into(),
                _ => "Read and change all your data on all websites\nPublisher: Harbor Labs LLC\n\
                      Permissions: tabs, storage, cookies, downloads, history, bookmarks"
                    .into(),
            };
            out.push(e);
        }
        out
    }

    /// Draws the page, and `panel` over its right part as the window does.
    pub fn picture(
        name: &str,
        b: &mut Bench,
        panel: Option<&mut Bench>,
        (w, h): (f32, f32),
        zoom: u32,
        t: &Theme,
    ) {
        let s = zoom as f32 / 100.0;
        let mut g = Gfx::offscreen((w * s) as u32, (h * s) as u32, 96.0 * s).unwrap();
        g.begin(t.bg_bottom);
        let all = [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)];
        g.gradient_fill(&all, t.bg_top, t.bg_bottom);
        g.rrect(rect(0.0, h - 72.0, w, 72.0), 0.0, Some(t.nav), None);
        let r = rect(0.0, 44.0, w, h - 116.0);
        b.ui.begin();
        g.push_clip(r);
        b.screen.draw(&mut g, &mut b.ui, r, t);
        for (i, a) in b.ui.widgets.iter().enumerate() {
            let ar = a.rect;
            let inside = ar.x >= 0.0 && ar.x + ar.w <= w && ar.y >= r.y && ar.y + ar.h <= r.y + r.h;
            assert!(inside && !a.name.is_empty(), "{name}: {a:?}");
            for b in &b.ui.widgets[i + 1..] {
                let apart = ar.x + ar.w <= b.rect.x + 0.01
                    || b.rect.x + b.rect.w <= ar.x + 0.01
                    || ar.y + ar.h <= b.rect.y + 0.01
                    || b.rect.y + b.rect.h <= ar.y + 0.01;
                assert!(apart && a.id != b.id, "{name}: {a:?} over {b:?}");
            }
        }
        if let Some(b) = panel {
            let pw = (w - 140.0).min(500.0);
            let p = rect(w - pw, r.y, pw, r.h);
            popup(&mut g, rect(p.x, p.y, p.w + 20.0, p.h + 20.0), 12.0, t);
            let title = b.screen.title();
            if let crate::ui::screens::TitleIcon::Icon(name) = title.icon {
                g.icon(name, rect(p.x + 15.0, p.y + 18.0, 20.0, 20.0), t.text);
            }
            let at = rect(p.x + 46.0, p.y, p.w - 100.0, 56.0);
            g.text(&title.text, at, font(16, 700), t.text, Align::Left);
            b.ui.begin();
            let all = rect(p.x + 16.0, p.y + 56.0, p.w - 32.0, p.h - 56.0);
            b.screen.draw(&mut g, &mut b.ui, all, t);
        }
        g.pop_clip();
        assert!(!g.end());
        let path = out_dir().join(format!("events-{name}.bmp"));
        g.save_bmp(&path);
        println!("{}", path.display());
    }

    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn events_visual() {
        let (default, smallest) = ((853.0, 959.0), (640.0, 600.0));
        let light = resolve(Mode::Light, Accent::Teal);
        let dark = resolve(Mode::Dark, Accent::Teal);
        let mut empty = Bench::new("pic-empty", Vec::new());
        empty.settle();
        let mut b = Bench::new("pic", sample(unix_now()));
        let unsigned = crate::facts::Facts {
            sign: crate::facts::Sign::None,
            ..Default::default()
        };
        lock(&b.shared.apps).set_facts(1, &unsigned);
        store::mark_read(&b.shared, Some(4));
        store::mark_read(&b.shared, Some(1));
        b.settle();
        for (name, t) in [
            ("light", &light),
            ("dark", &dark),
            ("contrast", &contrast()),
        ] {
            for zoom in [100, 150] {
                picture(&format!("{name}-{zoom}"), &mut b, None, default, zoom, t);
            }
            picture(&format!("{name}-empty"), &mut empty, None, default, 100, t);
        }
        b.screen.on_event(&Event::Filter(1));
        b.screen.on_event(&Event::Action(PICK + 2));
        for c in "mi".chars() {
            b.screen.on_event(&Event::Focus(Some(SEARCH_ID)));
            b.screen.on_event(&Event::Char(c));
        }
        thread::sleep(REST);
        b.settle();
        b.ui.hot = Some(ALL_APPS);
        picture("light-small", &mut b, None, smallest, 100, &light);
        picture("dark-small", &mut b, None, smallest, 150, &dark);
    }
}
