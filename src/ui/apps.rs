//! Apps page: every app that was ever seen, one card for each signer. A8.
//!
//! Widget IDs and actions from `0x1000_0000`, requests with owner 1: see `screens.rs`.
//!
//! **Cost.** A tick only compares what is known about the apps with what is shown. The rows are
//! made again in the next frame, and only after a change; a frame draws those in view.
//!
//! **Place.** When rows come, go or move to another card, the first row in view that is still in
//! its card stays where it is.

use std::collections::{HashMap, HashSet};
use std::mem::take;
use std::sync::atomic::Ordering::Acquire;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::UI::Input::KeyboardAndMouse::{
    VIRTUAL_KEY, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RIGHT, VK_UP,
};

use crate::apps::{self, AppMeta};
use crate::control::{Prio, State};
use crate::facts::Sign;
use crate::recorder::{lock, Shared};
use crate::ui::gfx::{Align, Font, Gfx, Rect};
use crate::ui::kit::{self, edge, font, mix, rect, AppLine};
use crate::ui::list::{filter, RowVm, ROW_H};
use crate::ui::screens::{Cmd, Panel, Screen};
use crate::ui::scroll::Scroll;
use crate::ui::theme::Theme;
use crate::ui::widgets::{Event, Menu, MenuItem, Role, TextBox, Ui, Widget, SEARCH_ID};

/// True once `open` gives a page. Then it has an item in the navigation bar.
pub const READY: bool = true;

pub fn open(shared: &Arc<Shared>) -> Option<Box<dyn Screen>> {
    Some(Box::new(Apps::new(shared)))
}

const CLEAR: u32 = 0x1000_0000;
const NOTE: u32 = CLEAR + 1;
const BAR: u32 = CLEAR + 2;
const ACTIVITY: u32 = CLEAR + 3;
const VIEW: u32 = CLEAR + 4;
/// Filters that are on or off, in the order of `ONLY`.
const ONLY_IDS: u32 = CLEAR + 8;
/// Rows of the menu of `ACTIVITY`: no filter, any, and each of `ACTIVITIES`.
const ACTIVITY_BY: u32 = CLEAR + 0x10;
const EXPAND: u32 = CLEAR + 0x20;
const COLLAPSE: u32 = CLEAR + 0x21;
const OLDER: u32 = CLEAR + 0x22;
/// Cards, in the order in which they were first shown.
const HEADS: u32 = 0x1100_0000;
/// Plus the app ID.
const ROWS: u32 = 0x1400_0000;
const MENUS: u32 = 0x1800_0000;
/// Apps from this ID on have no widget ID.
const MOST: u32 = MENUS - ROWS;

const ONLY: [&str; 3] = ["Disabled", "Network blocked", "CPU Priority"];

/// Apps that were not seen for longer are "older".
const OLD: i64 = 30 * 86_400;
/// Between two cards.
const GAP: f32 = 12.0;

const TEXT: Font = font(14, 400);
const LABEL: Font = font(13, 500);
const COUNT: Font = font(12, 500);

pub fn unix_now() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |d| d.as_secs() as i64)
}

// --- State and activity. Stand-ins until those of `list.rs` are there. ---

/// By `control::Activity`: icon and name.
pub const ACTIVITIES: [(&str, &str); 4] = [
    ("global", "Network"),
    ("microphone", "Microphone"),
    ("camera", "Camera"),
    ("map_point", "Location"),
];

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub enum Used {
    #[default]
    Never,
    Once,
    /// In the last hour.
    Lately,
    Now,
}

/// `last` is a value of `Shared::activity`.
pub fn used(last: i64, now: i64) -> Used {
    match last {
        0 => Used::Never,
        i64::MAX => Used::Now,
        t if t > now - 3600 => Used::Lately,
        _ => Used::Once,
    }
}

pub fn prio_name(p: Prio) -> &'static str {
    match p {
        Prio::Low => "Low",
        Prio::BelowNormal => "Below normal",
        Prio::Normal => "Normal",
        Prio::AboveNormal => "Above normal",
        Prio::High => "High",
    }
}

/// What is in force for an app, in words.
pub fn state_marks(s: &State) -> Vec<String> {
    let mut out = Vec::new();
    let mut add = |on: bool, text: &str| {
        if on {
            out.push(text.to_string());
        }
    };
    add(s.paused, "Paused");
    add(s.disabled == Some(true), "Disabled");
    add(s.blocked == Some(true), "No network");
    let lost = [s.disabled, s.blocked].contains(&Some(false));
    add(lost, "Rule removed");
    if let Some(p) = s.prio {
        add(true, &format!("{} priority", prio_name(p)));
    }
    out
}

/// Width that `draw_marks` needs.
pub fn marks_width(g: &mut Gfx, marks: &[String]) -> f32 {
    let one = |m: &String| g.text_width(m, COUNT).ceil() + 23.0;
    marks.iter().map(one).sum()
}

/// Draws `state_marks` from `x` on, each with a gap before it.
pub fn draw_marks(g: &mut Gfx, mut x: f32, mid: f32, marks: &[String], t: &Theme) {
    for m in marks {
        x = kit::tag(g, (x + 6.0, mid), m, (t.tile, t.text), t);
    }
}

/// Draws an icon for each activity of the last hour, with the right end at `right`: on a filled
/// ground while it goes on. Returns where they begin.
pub fn activity_icons(g: &mut Gfx, right: f32, mid: f32, all: &[Used; 4], t: &Theme) -> f32 {
    let mut x = right;
    for (used, (icon, _)) in all.iter().zip(ACTIVITIES).rev() {
        if *used < Used::Lately {
            continue;
        }
        x -= 24.0;
        let ink = if *used == Used::Now {
            g.rrect(rect(x, mid - 12.0, 24.0, 24.0), 12.0, Some(t.accent), None);
            t.on_accent
        } else {
            t.text_secondary
        };
        g.icon(icon, rect(x + 4.0, mid - 8.0, 16.0, 16.0), ink);
        x -= 4.0;
    }
    x
}

/// The same for a screen reader.
fn spoken_activity(all: &[Used; 4]) -> String {
    let one = |(used, (_, name)): (&Used, (&str, &str))| match used {
        Used::Now => format!(", {name} in use"),
        Used::Lately => format!(", {name} used in the last hour"),
        _ => String::new(),
    };
    all.iter().zip(ACTIVITIES).map(one).collect()
}

// --- Rows ---

/// Which card an app is in. Only a signature that was checked names a publisher: what the file
/// says of itself could be anything.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
enum Group {
    Unsigned,
    Unknown,
    /// The package was checked, but not who it is from.
    Package,
    /// Lower case for the order, then the name.
    By(String, String),
}

impl Group {
    fn of(meta: &AppMeta) -> Group {
        match meta.sign {
            Sign::None | Sign::Bad => Group::Unsigned,
            Sign::Unknown => Group::Unknown,
            Sign::Valid if meta.signer.is_empty() => Group::Package,
            Sign::Valid => Group::By(meta.signer.to_lowercase(), meta.signer.clone()),
        }
    }

    fn name(&self) -> &str {
        match self {
            Group::Unsigned => "Unsigned",
            Group::Unknown => "Not checked yet",
            Group::Package => "App packages",
            Group::By(_, name) => name,
        }
    }
}

struct Card {
    group: Group,
    id: u32,
    /// Apps in it that are left by search and filters.
    count: usize,
    open: bool,
    top: f32,
    bottom: f32,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum What {
    Head,
    /// Index in `Apps::rows`.
    Row(usize),
}

/// A line of the list, `ROW_H` high.
#[derive(Clone, Copy, Debug)]
struct Line {
    /// From the top of the content.
    y: f32,
    /// Widget ID.
    id: u32,
    card: usize,
    what: What,
}

pub struct Apps {
    shared: Arc<Shared>,
    /// All apps that the filters leave, by card and name, and the card of each.
    rows: Vec<RowVm>,
    groups: Vec<Group>,
    /// What the search leaves of them.
    cards: Vec<Card>,
    lines: Vec<Line>,
    height: f32,
    /// Number of each card that was ever shown.
    ids: HashMap<Group, u32>,

    search: TextBox,
    /// `Some(None)` is any activity.
    activity: Option<Option<usize>>,
    /// As `ONLY`.
    only: [bool; 3],
    older: bool,
    /// Cards that are closed, and those closed while searching: a search starts with all open.
    closed: HashSet<Group>,
    closed_in_search: HashSet<Group>,

    /// What the rows were made from: processes by app, `Registry::changes`, `rules_gen`, states
    /// and activities.
    procs: HashMap<u32, u32>,
    changes: u32,
    rules_gen: u32,
    states: HashMap<u32, State>,
    used: HashMap<u32, [Used; 4]>,
    /// The rows have to be made again.
    changed: bool,

    scroll: Scroll,
    list: Rect,
    /// Where the buttons of the two menus are.
    anchors: [Rect; 2],
    /// Widget of the line that had the focus last.
    selected: Option<u32>,
    reveal: bool,
    /// Widget that gets the focus in the next frame.
    grab: Option<u32>,
    focus: Option<u32>,
    commands: Vec<Cmd>,
}

impl Apps {
    fn new(shared: &Arc<Shared>) -> Apps {
        let mut s = Apps {
            shared: shared.clone(),
            rows: Vec::new(),
            groups: Vec::new(),
            cards: Vec::new(),
            lines: Vec::new(),
            height: 0.0,
            ids: HashMap::new(),
            search: TextBox::default(),
            activity: None,
            only: [false; 3],
            older: false,
            closed: HashSet::new(),
            closed_in_search: HashSet::new(),
            procs: HashMap::new(),
            changes: 0,
            rules_gen: 0,
            states: HashMap::new(),
            used: HashMap::new(),
            changed: true,
            scroll: Scroll::default(),
            list: Rect::default(),
            anchors: [Rect::default(); 2],
            selected: None,
            reveal: false,
            grab: None,
            focus: None,
            commands: Vec::new(),
        };
        s.look();
        s
    }

    /// Compares what is known now with what is shown. True when something is to be drawn again.
    fn look(&mut self) -> bool {
        let mut procs: HashMap<u32, u32> = HashMap::new();
        for app in lock(&self.shared.live).procs.values() {
            *procs.entry(*app).or_default() += 1;
        }
        let changes = lock(&self.shared.apps).changes();
        let gen = self.shared.rules_gen.load(Acquire);
        let now = unix_now();
        let class = |(app, last): (&u32, &[i64; 4])| (*app, last.map(|t| used(t, now)));
        let used: HashMap<_, _> = lock(&self.shared.activity).iter().map(class).collect();

        let same_apps =
            procs.len() == self.procs.len() && procs.keys().all(|a| self.procs.contains_key(a));
        let new_rules = gen != self.rules_gen;
        if new_rules {
            self.states.clone_from(&lock(&self.shared.rules).apps);
        }
        let new_use = used != self.used;
        self.changed |= !same_apps
            || new_rules
            || changes != self.changes
            || new_use && self.activity.is_some();
        let new_counts = procs != self.procs;
        if new_counts && !self.changed {
            for row in &mut self.rows {
                row.procs = procs.get(&row.app).copied().unwrap_or(0);
            }
        }
        (self.procs, self.used) = (procs, used);
        (self.changes, self.rules_gen) = (changes, gen);
        self.changed || new_counts || new_use
    }

    /// Whether the filters leave an app that is shown at all. Each one takes away more.
    fn passes(&self, app: u32) -> bool {
        let state = self.states.get(&app);
        let has = [
            state.is_some_and(|s| s.disabled.is_some()),
            state.is_some_and(|s| s.blocked.is_some()),
            state.is_some_and(|s| s.prio.is_some()),
        ];
        let used = self.used.get(&app).copied().unwrap_or_default();
        let active = match self.activity {
            None => true,
            Some(None) => used.iter().any(|u| *u != Used::Never),
            Some(Some(i)) => used[i] != Used::Never,
        };
        active && self.only.iter().zip(has).all(|(only, has)| !only || has)
    }

    fn build(&mut self) {
        let since = unix_now() - OLD;
        let mut all: Vec<(Group, String, RowVm)> = Vec::new();
        {
            let reg = lock(&self.shared.apps);
            for (app, path) in reg.all() {
                let Some(meta) = reg.meta(app).filter(|_| app < MOST) else {
                    continue;
                };
                let procs = self.procs.get(&app).copied().unwrap_or(0);
                let state = self.states.get(&app);
                let ruled = state.is_some_and(|s| !state_marks(s).is_empty());
                let shown = procs > 0 || ruled || self.older || meta.last_seen > since;
                if !shown || !self.passes(app) {
                    continue;
                }
                let group = Group::of(meta);
                let row = RowVm {
                    app,
                    name: meta.name.clone(),
                    publisher: group.name().into(),
                    kind: apps::kind(&path, false),
                    path,
                    value: None,
                    procs,
                    running: procs > 0,
                };
                all.push((group, row.name.to_lowercase(), row));
            }
        }
        all.sort_unstable_by(|a, b| (&a.0, &a.1, a.2.app).cmp(&(&b.0, &b.1, b.2.app)));
        // What is in view, to find it again.
        let (top, view) = (self.scroll.y, self.list.h);
        let seen = self.lines.iter().filter(|l| l.y + ROW_H > top);
        let seen = seen.take_while(|l| l.y < top + view);
        let seen: Vec<_> = seen
            .map(|l| (l.id, self.cards[l.card].id, l.y - top))
            .collect();

        self.rows.clear();
        self.groups.clear();
        for (group, _, row) in all {
            self.groups.push(group);
            self.rows.push(row);
        }
        self.relist();
        if top > 0.0 {
            let now: HashMap<_, _> = self
                .lines
                .iter()
                .map(|l| ((l.id, self.cards[l.card].id), l.y))
                .collect();
            let place = |s: &(u32, u32, f32)| now.get(&(s.0, s.1)).map(|y| y - s.2);
            if let Some(y) = seen.iter().find_map(place) {
                self.scroll.y = y.max(0.0);
            }
        }
    }

    /// The cards that are closed now.
    fn closed(&mut self) -> &mut HashSet<Group> {
        if self.search.text.trim().is_empty() {
            &mut self.closed
        } else {
            &mut self.closed_in_search
        }
    }

    /// Makes cards and lines from the rows, after these, the search or what is open has changed.
    fn relist(&mut self) {
        let closed = take(self.closed());
        self.cards.clear();
        self.lines.clear();
        let mut y = 0.0;
        let mut all = self.rows.iter().enumerate();
        for hit in filter(&self.rows, self.search.text.trim()) {
            let Some((at, _)) = all.find(|(_, r)| std::ptr::eq(*r, hit)) else {
                break;
            };
            let group = &self.groups[at];
            if self.cards.last().is_none_or(|c| c.group != *group) {
                if let Some(last) = self.cards.last() {
                    y = last.bottom + GAP;
                }
                let next = HEADS + self.ids.len() as u32;
                let id = *self.ids.entry(group.clone()).or_insert(next);
                self.lines.push(Line {
                    y,
                    id,
                    card: self.cards.len(),
                    what: What::Head,
                });
                self.cards.push(Card {
                    group: group.clone(),
                    id,
                    count: 0,
                    open: !closed.contains(group),
                    top: y,
                    bottom: y + ROW_H,
                });
                y += ROW_H;
            }
            let card = self.cards.len() - 1;
            let c = &mut self.cards[card];
            c.count += 1;
            if c.open {
                self.lines.push(Line {
                    y,
                    id: ROWS + hit.app,
                    card,
                    what: What::Row(at),
                });
                y += ROW_H;
                c.bottom = y;
            }
        }
        self.height = self.cards.last().map_or(0.0, |c| c.bottom + GAP);
        *self.closed() = closed;
    }

    fn line(&self, id: Option<u32>) -> Option<usize> {
        self.lines.iter().position(|l| Some(l.id) == id)
    }

    fn set_open(&mut self, card: usize, open: bool) {
        let group = self.cards[card].group.clone();
        if open {
            self.closed().remove(&group);
        } else {
            self.closed().insert(group);
        }
        self.relist();
    }

    /// Moves the focus by a key, or opens and closes a card. False when it does nothing.
    fn step(&mut self, vk: VIRTUAL_KEY, entering: bool) -> bool {
        let Some(last) = self.lines.len().checked_sub(1) else {
            return false;
        };
        let here = self.line(self.selected).filter(|_| !entering);
        if let (Some(at), VK_LEFT | VK_RIGHT) = (here, vk) {
            let line = self.lines[at];
            let open = self.cards[line.card].open;
            match (line.what, vk == VK_RIGHT) {
                (What::Head, right) if right != open => self.set_open(line.card, right),
                (What::Head, true) => self.go(at + 1),
                (What::Row(_), false) => {
                    self.go(self.line(Some(self.cards[line.card].id)).unwrap_or(0))
                }
                _ => return false,
            }
            return true;
        }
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
                let first = self.lines.iter().position(|l| l.y >= self.scroll.y);
                first.unwrap_or(last)
            }
            _ => return false,
        };
        self.go(to);
        true
    }

    fn go(&mut self, line: usize) {
        self.selected = Some(self.lines[line].id);
        self.grab = self.selected;
        self.reveal = true;
    }

    /// The search text may have changed from `before`.
    fn searched(&mut self, before: &str) -> bool {
        let changed = self.search.text != before;
        if changed {
            self.closed_in_search.clear();
            self.scroll.y = 0.0;
            self.relist();
        }
        changed
    }

    fn clear_search(&mut self) -> bool {
        let before = self.search.text.clone();
        self.search.clear();
        self.searched(&before)
    }

    fn typed(&mut self, ev: &Event) -> bool {
        let before = self.search.text.clone();
        let used = self.search.on_event(ev);
        self.searched(&before) || used
    }

    fn refilter(&mut self) {
        self.scroll.y = 0.0;
        self.changed = true;
    }

    fn activity_menu(&self) -> Menu {
        let item = |i: u32, name: &str, on: bool| MenuItem::new(name, ACTIVITY_BY + i).checked(on);
        let mut items = vec![
            item(0, "No filter", self.activity.is_none()),
            MenuItem::separator(),
            item(1, "Any activity", self.activity == Some(None)),
        ];
        for (i, (icon, name)) in ACTIVITIES.into_iter().enumerate() {
            let on = self.activity == Some(Some(i));
            items.push(item(2 + i as u32, name, on).icon(icon));
        }
        Menu {
            owner: ACTIVITY,
            anchor: self.anchors[0],
            items,
        }
    }

    fn view_menu(&self) -> Menu {
        let mut expand = MenuItem::new("Expand all", EXPAND);
        if self.cards.iter().all(|c| c.open) {
            expand = expand.disabled("All cards are open");
        }
        let mut collapse = MenuItem::new("Collapse all", COLLAPSE);
        if self.cards.iter().all(|c| !c.open) {
            collapse = collapse.disabled("All cards are closed");
        }
        Menu {
            owner: VIEW,
            anchor: self.anchors[1],
            items: vec![
                expand,
                collapse,
                MenuItem::separator(),
                MenuItem::new("Show older apps", OLDER).checked(self.older),
                MenuItem::note("Not seen in the last 30 days"),
            ],
        }
    }

    fn action(&mut self, a: u32) -> bool {
        match a {
            CLEAR => {
                self.grab = Some(SEARCH_ID);
                self.clear_search();
            }
            ACTIVITY => self.commands.push(Cmd::Menu(self.activity_menu())),
            VIEW => self.commands.push(Cmd::Menu(self.view_menu())),
            EXPAND => {
                self.closed().clear();
                self.relist();
            }
            COLLAPSE => {
                let all: Vec<_> = self.cards.iter().map(|c| c.group.clone()).collect();
                self.closed().extend(all);
                self.scroll.y = 0.0;
                self.relist();
            }
            OLDER => {
                self.older = !self.older;
                self.changed = true;
            }
            _ if (ONLY_IDS..ONLY_IDS + ONLY.len() as u32).contains(&a) => {
                let on = &mut self.only[(a - ONLY_IDS) as usize];
                *on = !*on;
                self.refilter();
            }
            _ if (ACTIVITY_BY..ACTIVITY_BY + 2 + ACTIVITIES.len() as u32).contains(&a) => {
                self.activity = match (a - ACTIVITY_BY) as usize {
                    0 => None,
                    i => Some(i.checked_sub(2)),
                };
                self.refilter();
            }
            _ if (HEADS..ROWS).contains(&a) => {
                let Some(card) = self.cards.iter().position(|c| c.id == a) else {
                    return false;
                };
                self.set_open(card, !self.cards[card].open);
            }
            _ if (ROWS..MENUS).contains(&a) => {
                self.commands.push(Cmd::Open(Panel::App(a - ROWS)));
            }
            _ if (MENUS..MENUS + MOST).contains(&a) => {
                let id = Some(ROWS + (a - MENUS));
                let Some(line) = self.line(id).map(|i| self.lines[i]) else {
                    return false;
                };
                let y = self.list.y + line.y - self.scroll.y;
                self.commands.push(Cmd::AppMenu {
                    app: a - MENUS,
                    owner: a,
                    anchor: menu_button(rect(self.list.x, y, self.list.w, ROW_H)),
                });
            }
            _ => return false,
        }
        true
    }
}

/// The app of a row or of its menu button.
fn app_of(id: u32) -> Option<u32> {
    match id {
        ROWS..MENUS => Some(id - ROWS),
        _ => id.checked_sub(MENUS).filter(|app| *app < MOST),
    }
}

/// Place of the menu button in the row `r`.
fn menu_button(r: Rect) -> Rect {
    rect(r.x + 44.0, r.y + (r.h - 28.0) / 2.0, 52.0, 28.0)
}

impl Screen for Apps {
    fn draw(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        if take(&mut self.changed) {
            self.build();
        }
        if let Some(id) = self.grab.take() {
            ui.focus = Some(id);
            ui.keyboard |= id != SEARCH_ID;
        }
        let (x, w) = (r.x + 16.0, (r.w - 32.0).max(0.0));
        self.draw_search(g, ui, rect(x, r.y + 12.0, w, 32.0), t);
        self.draw_filters(g, ui, rect(x, r.y + 54.0, w, 28.0), t);
        self.list = rect(x, r.y + 94.0, w, (r.h - 94.0).max(0.0));
        self.scroll.set(self.list, self.height);
        if take(&mut self.reveal) {
            if let Some(line) = self.line(self.selected).map(|i| self.lines[i]) {
                self.scroll.reveal(line.y, line.y + ROW_H);
            }
        }
        if self.lines.is_empty() {
            let filtered = self.activity.is_some() || self.only.contains(&true);
            let text = if !self.rows.is_empty() {
                let what = self.search.text.trim();
                format!("No app matches \u{201C}{what}\u{201D}")
            } else if filtered {
                "No app matches these filters".into()
            } else {
                "Waiting for values from Windows".into()
            };
            let at = rect(x + 8.0, self.list.y, w - 16.0, ROW_H);
            g.text(&text, at, TEXT, t.text_secondary, Align::Left);
            ui.add(Widget::new(NOTE, Role::Text, at, text));
            return;
        }
        self.draw_lines(g, ui, t);
        self.scroll.draw(g, ui, BAR, t);
    }

    fn on_event(&mut self, ev: &Event) -> bool {
        match *ev {
            Event::Tick | Event::QueryDone => self.look(),
            Event::Action(a) => self.action(a),
            Event::Focus(id) => {
                self.focus = id;
                let row = |id| app_of(id).map(|app| ROWS + app);
                let line = id.and_then(|id| row(id).or((HEADS..ROWS).contains(&id).then_some(id)));
                if line.is_some() {
                    self.selected = line;
                }
                line.is_some()
            }
            Event::Context { id, x, y } => {
                let Some(app) = app_of(id) else {
                    return false;
                };
                self.commands.push(Cmd::AppMenu {
                    app,
                    owner: ROWS + app,
                    anchor: rect(x, y, 0.0, 0.0),
                });
                true
            }
            Event::Key { vk, .. } => {
                let vk = VIRTUAL_KEY(vk);
                let in_search = self.focus == Some(SEARCH_ID);
                let in_list = |id: u32| app_of(id).is_some() || (HEADS..ROWS).contains(&id);
                if vk == VK_ESCAPE {
                    return self.clear_search();
                }
                let into = in_search && matches!(vk, VK_DOWN | VK_NEXT);
                if into || self.focus.is_none_or(in_list) {
                    return self.step(vk, into);
                }
                in_search && self.typed(ev)
            }
            Event::Char(_) => self.focus == Some(SEARCH_ID) && self.typed(ev),
            Event::Wheel { .. }
            | Event::MouseDown { .. }
            | Event::MouseMove { .. }
            | Event::MouseUp { .. }
            | Event::MouseLeave => self.scroll.on_event(ev),
            _ => false,
        }
    }

    fn commands(&mut self) -> Vec<Cmd> {
        take(&mut self.commands)
    }
}

// --- Drawing ---

impl Apps {
    fn draw_search(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        let focused = ui.focus == Some(SEARCH_ID);
        g.rrect(r, r.h / 2.0, Some(t.search), edge(t));
        let icon = rect(r.x + 12.0, r.y + 8.0, 16.0, 16.0);
        g.icon("magnifier", icon, t.text_secondary);
        let clear = !self.search.text.is_empty();
        let mut field = r;
        if clear {
            field.w -= 36.0;
        }
        let line = rect(r.x + 36.0, r.y, (field.w - 48.0).max(0.0), r.h);
        self.search.draw(g, line, "Search", focused, t);
        ui.add(Widget {
            value: self.search.text.clone(),
            ..Widget::new(SEARCH_ID, Role::Edit, field, "Search apps")
        });
        if clear {
            let at = rect(r.x + r.w - 32.0, r.y + 4.0, 24.0, 24.0);
            kit::icon_button(g, ui, CLEAR, at, ("close", 14.0), "Clear search", t);
        }
    }

    fn draw_filters(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        let mut x = r.x;
        let on = self.activity.is_some();
        let text = match self.activity {
            None => "Activities",
            Some(None) => "Any activity",
            Some(Some(i)) => ACTIVITIES[i].1,
        };
        let at = filter_pill(g, ui, ACTIVITY, (x, r.y), text, on, true, t);
        self.anchors[0] = at;
        ui.add(Widget {
            action: ACTIVITY,
            expanded: Some(false),
            value: if on { text } else { "No filter" }.into(),
            ..Widget::new(ACTIVITY, Role::Button, at, "Activities")
        });
        x += at.w + 8.0;
        for (i, name) in ONLY.into_iter().enumerate() {
            let id = ONLY_IDS + i as u32;
            let at = filter_pill(g, ui, id, (x, r.y), name, self.only[i], false, t);
            ui.add(Widget {
                action: id,
                selected: self.only[i],
                ..Widget::new(id, Role::Switch, at, format!("Only {name}"))
            });
            x += at.w + 8.0;
        }
        let w = kit::choice_width(g, "View");
        let at = rect(r.x + r.w - w, r.y, w, r.h);
        self.anchors[1] = at;
        kit::choice(g, ui, VIEW, at, "View", "View", t);
    }

    fn draw_lines(&self, g: &mut Gfx, ui: &mut Ui, t: &Theme) {
        let r = self.list;
        // On whole pixels, or icons and thin lines get soft.
        let snap = |g: &Gfx, y: f32| (y * g.scale()).round() / g.scale();
        let base = r.y - self.scroll.y;
        let bottom = r.y + r.h;
        g.push_clip(r);
        let first = self.cards.partition_point(|c| base + c.bottom <= r.y);
        for c in &self.cards[first..] {
            if base + c.top >= bottom {
                break;
            }
            // A card can be very high: its ends are drawn only near the view.
            let top = snap(g, base + c.top).max(r.y - 20.0);
            let end = snap(g, base + c.bottom).min(bottom + 20.0);
            kit::card(g, rect(r.x, top, r.w, end - top), t);
        }
        let first = self.lines.partition_point(|l| base + l.y + ROW_H <= r.y);
        for line in &self.lines[first..] {
            let y = snap(g, base + line.y);
            if y >= bottom {
                break;
            }
            let all = rect(r.x, y, r.w, ROW_H);
            let cut = |a: Rect| {
                let top = a.y.max(r.y);
                rect(a.x, top, a.w, (a.y + a.h).min(bottom) - top)
            };
            let seen = cut(all);
            if seen.h <= 0.0 {
                continue;
            }
            let id = line.id;
            let menu = app_of(id).map(|app| MENUS + app);
            let hot = ui.hot.is_some_and(|h| h == id || Some(h) == menu);
            if hot || ui.focus == Some(id) {
                let fill = rect(r.x + 4.0, y + 1.0, r.w - 8.0, ROW_H - 2.0);
                g.rrect(fill, 8.0, Some(mix(t.card, t.text, 0.06)), edge(t));
            }
            let widget = Widget {
                action: id,
                selected: self.selected == Some(id),
                ..Widget::new(id, Role::ListItem, seen, "")
            };
            match line.what {
                What::Head => {
                    let c = &self.cards[line.card];
                    draw_head(g, all, c, t);
                    let many = if c.count == 1 { "" } else { "s" };
                    let open = if c.open { "open" } else { "closed" };
                    ui.add(Widget {
                        name: c.group.name().into(),
                        value: format!("{} app{many}, {open}", c.count),
                        ..widget
                    });
                }
                What::Row(i) => {
                    let row = &self.rows[i];
                    let marks = self.states.get(&row.app).map(state_marks);
                    let marks = marks.unwrap_or_default();
                    let used = self.used.get(&row.app).copied().unwrap_or_default();
                    draw_row(g, ui, all, row, &marks, &used, t);
                    ui.add(Widget {
                        name: row.name.clone(),
                        value: spoken(row, &marks, &used),
                        ..widget
                    });
                    let at = cut(menu_button(all));
                    if at.h > 0.0 {
                        let id = MENUS + row.app;
                        ui.add(Widget {
                            action: id,
                            expanded: Some(false),
                            tab: false,
                            ..Widget::new(id, Role::Button, at, format!("Menu of {}", row.name))
                        });
                    }
                }
            }
        }
        g.pop_clip();
    }
}

/// Draws a filter with its upper left corner at a point. A check mark says that it is on.
#[allow(clippy::too_many_arguments)]
fn filter_pill(
    g: &mut Gfx,
    ui: &Ui,
    id: u32,
    (x, y): (f32, f32),
    text: &str,
    on: bool,
    menu: bool,
    t: &Theme,
) -> Rect {
    let text_w = g.text_width(text, LABEL).ceil() + 1.0;
    let (before, after) = (if on { 18.0 } else { 0.0 }, if menu { 18.0 } else { 0.0 });
    let r = rect(x, y, text_w + before + after + 24.0, 28.0);
    let ink = if on {
        let hot = ui.hot == Some(id);
        let fill = if hot {
            mix(t.accent, t.on_accent, 0.12)
        } else {
            t.accent
        };
        g.rrect(r, 14.0, Some(fill), None);
        g.icon("check", rect(x + 11.0, y + 7.0, 14.0, 14.0), t.on_accent);
        t.on_accent
    } else {
        kit::pill(g, ui, id, r, t);
        t.text
    };
    let at = rect(x + 12.0 + before, y, text_w, 28.0);
    g.text(text, at, LABEL, ink, Align::Left);
    if menu {
        let at = rect(at.x + text_w + 5.0, y + 7.0, 14.0, 14.0);
        g.icon("alt_arrow_down", at, ink);
    }
    r
}

fn draw_head(g: &mut Gfx, r: Rect, c: &Card, t: &Theme) {
    let icon = if c.open {
        "alt_arrow_down"
    } else {
        "alt_arrow_right"
    };
    let mid = r.y + r.h / 2.0;
    g.icon(icon, rect(r.x + 16.0, mid - 8.0, 16.0, 16.0), t.text);
    let count = c.count.to_string();
    let count_w = g.text_width(&count, COUNT).ceil() + 1.0;
    let name = c.group.name();
    let bold = font(14, 700);
    let room = (r.w - 44.0 - 16.0 - count_w - 10.0).max(0.0);
    let w = (g.text_width(name, bold).ceil() + 1.0).min(room);
    let at = rect(r.x + 44.0, r.y, w, r.h);
    g.text(name, at, bold, t.text, Align::Left);
    let at = rect(at.x + w + 10.0, r.y, count_w, r.h);
    g.text(&count, at, COUNT, t.text_secondary, Align::Left);
}

fn draw_row(
    g: &mut Gfx,
    ui: &mut Ui,
    r: Rect,
    row: &RowVm,
    marks: &[String],
    used: &[Used; 4],
    t: &Theme,
) {
    let mid = r.y + r.h / 2.0;
    let button = menu_button(r);
    let id = MENUS + row.app;
    let open = ui.menu.as_ref().is_some_and(|m| m.owner == id);
    let fill = if open || ui.hot == Some(id) {
        t.nav_pill
    } else {
        t.menu_button
    };
    g.rrect(button, 14.0, Some(fill), edge(t));
    g.icon(
        "menu_dots",
        rect(button.x + 9.0, mid - 8.0, 16.0, 16.0),
        t.text,
    );
    g.icon(
        "alt_arrow_down",
        rect(button.x + 29.0, mid - 7.0, 14.0, 14.0),
        t.text,
    );

    let end = activity_icons(g, r.x + r.w - 16.0, mid, used, t) - 8.0;
    let x = button.x + button.w + 12.0;
    // The marks stay whole: the name gives way.
    let marks_w = marks_width(g, marks);
    let hollow = if row.running { 0.0 } else { 14.0 };
    let app = AppLine {
        app: row.app,
        name: &row.name,
        path: &row.path,
        by: "",
        procs: row.procs,
        running: row.running,
    };
    let at = rect(x, r.y, (end - x - marks_w - hollow).max(0.0), r.h);
    let mut x = kit::app_name(g, ui, at, &app, t);
    if !row.running {
        let left = x + 8.0;
        let shape = [
            (left, mid - 3.5),
            (left + 5.5, mid),
            (left, mid + 3.5),
            (left, mid - 3.5),
        ];
        g.polyline(&shape, t.text_secondary, 1.0);
        x += hollow;
    }
    draw_marks(g, x + 2.0, mid, marks, t);
}

/// What a screen reader says after the name.
fn spoken(row: &RowVm, marks: &[String], used: &[Used; 4]) -> String {
    let mut out = match row.procs {
        0 => "not running".to_string(),
        1 => "running".into(),
        n => format!("running, {n} processes"),
    };
    for m in marks {
        out = format!("{out}, {m}");
    }
    out + &spoken_activity(used)
}

#[cfg(test)]
pub(super) mod tests {
    use std::time::Instant;

    use super::*;
    use crate::facts::Facts;
    use crate::model::ProcKey;
    use crate::ui::gfx::testutil::*;
    use crate::ui::theme::{resolve, Accent, Color, Mode};

    const PAGE: Rect = Rect {
        x: 0.0,
        y: 44.0,
        w: 853.0,
        h: 843.0,
    };

    fn facts(name: &str, company: &str, sign: Sign, signer: &str) -> Facts {
        Facts {
            name: name.into(),
            company: company.into(),
            sign,
            signer: signer.into(),
            ..Facts::default()
        }
    }

    /// Name, the company it claims, signature and signer.
    type App<'a> = (&'a str, &'a str, Sign, &'a str);

    /// A PC on which each of these apps runs once.
    fn pc(apps: &[App]) -> Arc<Shared> {
        let shared = Shared::new(None);
        for (i, (name, company, sign, signer)) in apps.iter().enumerate() {
            let mut reg = lock(&shared.apps);
            let id = reg.intern(&format!(r"C:\Apps\{i}\{name}.exe"));
            reg.set_facts(id, &facts(name, company, *sign, signer));
            drop(reg);
            start(&shared, id, 1);
        }
        shared
    }

    fn start(shared: &Shared, app: u32, n: u32) {
        let mut live = lock(&shared.live);
        for i in 0..n {
            let pid = app * 100 + i;
            live.procs.insert(ProcKey { pid, start: 1 }, app);
        }
    }

    fn end(shared: &Shared, app: u32) {
        lock(&shared.live).procs.retain(|_, a| *a != app);
    }

    fn rule(shared: &Shared, app: u32, state: State) {
        lock(&shared.rules).apps.insert(app, state);
        shared.rules_gen.fetch_add(1, Acquire);
    }

    /// A page that has drawn once, without drawing.
    fn page(shared: &Arc<Shared>) -> Apps {
        let mut p = Apps::new(shared);
        p.list = rect(16.0, 138.0, 821.0, 400.0);
        settle(&mut p);
        p
    }

    fn settle(p: &mut Apps) {
        if take(&mut p.changed) {
            p.build();
        }
        p.scroll.set(p.list, p.height);
    }

    fn act(p: &mut Apps, action: u32) {
        assert!(p.on_event(&Event::Action(action)));
        settle(p);
    }

    /// The lines as text, a card as `[name count]`.
    fn text(p: &Apps) -> Vec<String> {
        let line = |l: &Line| match l.what {
            What::Head => {
                let c = &p.cards[l.card];
                format!("[{} {}]", c.group.name(), c.count)
            }
            What::Row(i) => p.rows[i].name.clone(),
        };
        p.lines.iter().map(line).collect()
    }

    fn press(p: &mut Apps, vk: VIRTUAL_KEY) -> bool {
        let used = p.on_event(&Event::Key {
            vk: vk.0,
            ctrl: false,
            shift: false,
        });
        // As the window does after the next frame.
        if let Some(id) = p.grab.take() {
            p.on_event(&Event::Focus(Some(id)));
        }
        used
    }

    fn typed(p: &mut Apps, text: &str) {
        p.on_event(&Event::Focus(Some(SEARCH_ID)));
        for c in text.chars() {
            assert!(p.on_event(&Event::Char(c)));
        }
    }

    const SOME: [App; 7] = [
        ("zeta", "", Sign::Valid, "beta GmbH"),
        ("Fake", "Microsoft Corporation", Sign::None, ""),
        ("Notepad", "Other", Sign::Valid, "Microsoft Corporation"),
        ("broken", "Alpha", Sign::Bad, ""),
        ("New", "Alpha", Sign::Unknown, ""),
        ("Store", "Microsoft Corporation", Sign::Valid, ""),
        ("Trick", "", Sign::Valid, "Unsigned"),
    ];

    #[test]
    fn only_a_checked_signature_names_a_card() {
        let p = page(&pc(&SOME));
        let want = [
            "[Unsigned 2]",
            "broken",
            "Fake",
            "[Not checked yet 1]",
            "New",
            "[App packages 1]",
            "Store",
            "[beta GmbH 1]",
            "zeta",
            "[Microsoft Corporation 1]",
            "Notepad",
            "[Unsigned 1]",
            "Trick",
        ];
        assert_eq!(text(&p), want);
    }

    #[test]
    fn filters_alone_and_together() {
        let shared = pc(&SOME);
        let state = |f: &dyn Fn(&mut State)| {
            let mut s = State::default();
            f(&mut s);
            s
        };
        rule(&shared, 1, state(&|s| s.disabled = Some(true)));
        rule(
            &shared,
            2,
            state(&|s| (s.disabled, s.blocked) = (Some(false), Some(true))),
        );
        rule(&shared, 3, state(&|s| s.prio = Some(Prio::Low)));
        lock(&shared.activity).insert(2, [5, 0, 0, 0]);
        lock(&shared.activity).insert(3, [0, i64::MAX, 0, 0]);
        lock(&shared.activity).insert(4, [0; 4]);
        let mut p = page(&shared);
        let names = |p: &Apps| p.rows.iter().map(|r| r.app).collect::<Vec<_>>();
        act(&mut p, ONLY_IDS);
        assert_eq!(names(&p), [2, 1], "also a rule that Windows has lost");
        act(&mut p, ONLY_IDS + 1);
        assert_eq!(names(&p), [2]);
        act(&mut p, ONLY_IDS);
        act(&mut p, ONLY_IDS + 1);
        act(&mut p, ONLY_IDS + 2);
        assert_eq!(names(&p), [3]);
        act(&mut p, ACTIVITY_BY + 1);
        assert_eq!(names(&p), [3]);
        act(&mut p, ONLY_IDS + 2);
        assert_eq!(names(&p), [2, 3], "any activity");
        act(&mut p, ACTIVITY_BY + 3);
        assert_eq!(names(&p), [3], "microphone");
        act(&mut p, ACTIVITY_BY + 4);
        assert!(names(&p).is_empty(), "camera");
        act(&mut p, ACTIVITY_BY);
        assert_eq!(p.rows.len(), 7);
        // With the search, which also knows the names of the cards.
        act(&mut p, ONLY_IDS);
        typed(&mut p, "unsigned");
        assert_eq!(text(&p), ["[Unsigned 1]", "Fake"]);
    }

    #[test]
    fn older_apps_are_shown_when_asked_for() {
        let shared = pc(&SOME[..4]);
        for app in 1..=4 {
            end(&shared, app);
        }
        lock(&shared.apps).saw(1, unix_now() - OLD - 100);
        lock(&shared.apps).saw(2, unix_now() - OLD + 100);
        rule(
            &shared,
            3,
            State {
                blocked: Some(true),
                ..State::default()
            },
        );
        let mut p = page(&shared);
        assert_eq!(
            text(&p),
            [
                "[Unsigned 1]",
                "Fake",
                "[Microsoft Corporation 1]",
                "Notepad"
            ]
        );
        assert!(p.rows.iter().all(|r| !r.running));
        act(&mut p, OLDER);
        assert_eq!(p.rows.len(), 4);
        act(&mut p, OLDER);
        assert_eq!(p.rows.len(), 2);
        start(&shared, 1, 1);
        assert!(p.on_event(&Event::Tick));
        settle(&mut p);
        assert_eq!(p.rows.len(), 3);
    }

    #[test]
    fn rows_are_made_again_only_after_a_change() {
        let shared = pc(&SOME);
        let mut p = page(&shared);
        assert!(!p.on_event(&Event::Tick) && !p.changed);
        start(&shared, 1, 3);
        assert!(p.on_event(&Event::Tick) && !p.changed, "only the number");
        assert_eq!(p.rows.iter().find(|r| r.app == 1).unwrap().procs, 3);
        lock(&shared.activity).insert(1, [i64::MAX, 0, 0, 0]);
        assert!(p.on_event(&Event::Tick) && !p.changed);
        rule(&shared, 1, State::default());
        assert!(p.on_event(&Event::Tick) && p.changed);
        settle(&mut p);
        lock(&shared.apps).set_info(1, "Other name", "");
        assert!(p.on_event(&Event::Tick) && p.changed);
        settle(&mut p);
        assert!(!p.on_event(&Event::Tick));
    }

    #[test]
    fn what_is_in_view_stays_when_facts_arrive() {
        let names: Vec<String> = (0..60).map(|i| format!("App {i:02}")).collect();
        let app = |(i, n)| match i {
            0..10 => (n, "", Sign::Unknown, ""),
            _ => (n, "", Sign::Valid, "Maker"),
        };
        let apps: Vec<App> = names
            .iter()
            .map(String::as_str)
            .enumerate()
            .map(app)
            .collect();
        let shared = pc(&apps);
        let mut p = page(&shared);
        let y_of = |p: &Apps, app: u32| {
            let at = p.line(Some(ROWS + app)).unwrap();
            p.lines[at].y - p.scroll.y
        };
        p.scroll.y = 1000.0;
        settle(&mut p);
        let (before, in_view) = (y_of(&p, 25), y_of(&p, 1));
        assert!((0.0..400.0).contains(&before) && in_view < 0.0);
        let known = facts("App 00", "Claimed", Sign::None, "");
        lock(&shared.apps).set_facts(1, &known);
        p.on_event(&Event::Tick);
        settle(&mut p);
        assert_eq!(text(&p)[..2], ["[Unsigned 1]", "App 00"]);
        assert_eq!(y_of(&p, 25), before);
        // The first one in view moves away: the others stay.
        let first = p.lines.iter().find(|l| l.y >= p.scroll.y).unwrap().id - ROWS;
        let next = y_of(&p, first + 1);
        lock(&shared.apps).set_facts(first, &facts("Gone", "", Sign::None, ""));
        p.on_event(&Event::Tick);
        settle(&mut p);
        assert!((y_of(&p, first + 1) - next).abs() <= ROW_H);
        assert_eq!(p.groups[0], Group::Unsigned);
        // At the top it stays at the top.
        p.scroll.y = 0.0;
        lock(&shared.apps).set_facts(2, &facts("AAA", "", Sign::None, ""));
        p.on_event(&Event::Tick);
        settle(&mut p);
        assert_eq!(p.scroll.y, 0.0);
    }

    #[test]
    fn keys_go_across_cards_and_open_them() {
        let mut p = page(&pc(&SOME));
        let here = |p: &Apps| text(p)[p.line(p.selected).unwrap()].clone();
        p.on_event(&Event::Focus(Some(SEARCH_ID)));
        assert!(press(&mut p, VK_DOWN));
        assert_eq!(here(&p), "[Unsigned 2]");
        for want in ["broken", "Fake", "[Not checked yet 1]"] {
            assert!(press(&mut p, VK_DOWN));
            assert_eq!(here(&p), want);
        }
        assert!(press(&mut p, VK_UP) && press(&mut p, VK_LEFT));
        assert_eq!(here(&p), "[Unsigned 2]", "from a row to its card");
        assert!(press(&mut p, VK_LEFT));
        assert_eq!(text(&p)[..2], ["[Unsigned 2]", "[Not checked yet 1]"]);
        assert!(!press(&mut p, VK_LEFT), "closed already");
        assert!(press(&mut p, VK_DOWN));
        assert_eq!(here(&p), "[Not checked yet 1]");
        assert!(press(&mut p, VK_UP) && press(&mut p, VK_RIGHT));
        assert_eq!(here(&p), "[Unsigned 2]");
        assert!(press(&mut p, VK_RIGHT));
        assert_eq!(here(&p), "broken");
        assert!(press(&mut p, VK_END));
        assert_eq!(here(&p), "Trick");
        assert!(press(&mut p, VK_HOME));
        assert_eq!(here(&p), "[Unsigned 2]");
        // A key after the menu of a row goes on from there.
        p.on_event(&Event::Focus(Some(MENUS + 2)));
        assert!(press(&mut p, VK_DOWN));
        assert_eq!(here(&p), "[Not checked yet 1]");
    }

    #[test]
    fn closed_cards_do_not_hide_what_is_searched() {
        let mut p = page(&pc(&SOME));
        act(&mut p, COLLAPSE);
        assert!(text(&p).iter().all(|l| l.starts_with('[')));
        assert_eq!(p.lines.len(), 6);
        typed(&mut p, "note");
        assert_eq!(text(&p), ["[Microsoft Corporation 1]", "Notepad"]);
        let head = p.lines[0].id;
        act(&mut p, head);
        assert_eq!(p.lines.len(), 1);
        assert!(press(&mut p, VK_ESCAPE));
        assert_eq!(p.lines.len(), 6, "as before the search");
        assert!(!press(&mut p, VK_ESCAPE), "for the panel");
        act(&mut p, head);
        assert_eq!(p.lines.len(), 7);
        act(&mut p, EXPAND);
        assert_eq!(p.lines.len(), 13);
    }

    #[test]
    fn rows_ask_for_panel_and_menu() {
        let mut p = page(&pc(&SOME));
        act(&mut p, ROWS + 3);
        assert_eq!(p.commands(), [Cmd::Open(Panel::App(3))]);
        act(&mut p, MENUS + 2);
        let [Cmd::AppMenu {
            app: 2,
            owner,
            anchor,
        }] = p.commands()[..]
        else {
            panic!()
        };
        assert_eq!((owner, anchor.w), (MENUS + 2, 52.0));
        for id in [ROWS + 2, MENUS + 2] {
            assert!(p.on_event(&Event::Context { id, x: 5.0, y: 6.0 }));
            let [Cmd::AppMenu { app: 2, owner, .. }] = p.commands()[..] else {
                panic!()
            };
            assert_eq!(owner, ROWS + 2);
        }
        let none = Event::Context {
            id: HEADS,
            x: 0.0,
            y: 0.0,
        };
        assert!(!p.on_event(&none));
        for id in [ACTIVITY, VIEW] {
            act(&mut p, id);
            let [Cmd::Menu(menu)] = &p.commands()[..] else {
                panic!()
            };
            assert_eq!(menu.owner, id);
        }
    }

    // --- Pictures ---

    pub(in crate::ui) fn contrast() -> Theme {
        let (black, white) = (Color(0xFF00_0000), Color(0xFFFF_FFFF));
        let mut t = resolve(Mode::Dark, Accent::Teal);
        for c in [
            &mut t.bg_top,
            &mut t.bg_bottom,
            &mut t.nav,
            &mut t.nav_pill,
            &mut t.tab_idle,
            &mut t.period_button,
            &mut t.menu_button,
            &mut t.panel,
            &mut t.card,
            &mut t.tile,
            &mut t.search,
            &mut t.action_button,
            &mut t.action_button_disabled,
            &mut t.on_accent,
        ] {
            *c = black;
        }
        (t.text, t.text_secondary, t.focus) = (white, white, white);
        t.accent = Color(0xFF1A_EBFF);
        t
    }

    fn busy() -> Arc<Shared> {
        let long = "Quick Assist and Remote Support Session Host for Enterprise Desktops With a Very Long Name";
        let mut apps: Vec<App> = vec![
            ("Field Notes", "", Sign::None, ""),
            ("Old Tool", "Microsoft Corporation", Sign::Bad, ""),
            (long, "", Sign::None, ""),
            ("Just installed", "Somebody", Sign::Unknown, ""),
            ("Photos", "Microsoft", Sign::Valid, ""),
            ("Harbor Browser", "Harbor", Sign::Valid, "Harbor Labs LLC"),
            ("Updater", "Harbor", Sign::Valid, "Harbor Labs LLC"),
            (
                "\u{97F3}\u{697D}\u{30D7}\u{30EC}\u{30FC}\u{30E4}\u{30FC}",
                "",
                Sign::Valid,
                "\u{682A}\u{5F0F}\u{4F1A}\u{793E}",
            ),
        ];
        let many: Vec<String> = (0..30).map(|i| format!("Windows Part {i:02}")).collect();
        apps.extend(
            many.iter()
                .map(|n| (&**n, "", Sign::Valid, "Microsoft Windows")),
        );
        let shared = pc(&apps);
        start(&shared, 6, 13);
        for app in [2, 7, 12] {
            end(&shared, app);
            lock(&shared.apps).saw(app, unix_now());
        }
        let now = unix_now();
        lock(&shared.activity).extend([
            (1, [now - 100, i64::MAX, 0, 0]),
            (3, [i64::MAX, now - 60, i64::MAX, now - 60]),
            (6, [i64::MAX, 0, 0, 0]),
        ]);
        let state = State::default;
        rule(
            &shared,
            2,
            State {
                disabled: Some(true),
                blocked: Some(true),
                ..state()
            },
        );
        rule(
            &shared,
            3,
            State {
                paused: true,
                prio: Some(Prio::BelowNormal),
                ..state()
            },
        );
        rule(
            &shared,
            7,
            State {
                disabled: Some(false),
                ..state()
            },
        );
        shared
    }

    /// Draws the page as the window does and checks that everything is inside.
    fn picture(name: &str, p: &mut Apps, size: (f32, f32), zoom: u32, t: &Theme) -> Ui {
        let s = zoom as f32 / 100.0;
        let (w, h) = size;
        let mut g = Gfx::offscreen((w * s) as u32, (h * s) as u32, 96.0 * s).expect("gfx");
        let mut ui = Ui::default();
        let r = rect(0.0, 44.0, w, h - 116.0);
        for _ in 0..2 {
            ui.focus = p.focus;
            g.begin(t.bg_bottom);
            let all = [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)];
            g.gradient_fill(&all, t.bg_top, t.bg_bottom);
            g.rrect(rect(0.0, h - 72.0, w, 72.0), 0.0, Some(t.nav), None);
            ui.begin();
            p.draw(&mut g, &mut ui, r, t);
            for cmd in p.commands() {
                if let Cmd::Menu(menu) = cmd {
                    ui.open_menu(menu);
                }
            }
            if let Some(menu) = ui.menu.take() {
                menu.draw(&mut g, &mut ui, size, t);
                ui.menu = Some(menu);
            }
            assert!(!g.end(), "{name}: lost target");
        }
        for (i, a) in ui.widgets.iter().enumerate().filter(|_| ui.menu.is_none()) {
            assert!(a.rect.x >= 0.0 && a.rect.x + a.rect.w <= w, "{name}: {a:?}");
            assert!(!a.name.is_empty(), "{name}: {a:?}");
            assert!(a.rect.y >= r.y && a.rect.y + a.rect.h <= r.y + r.h + 0.01);
            for b in &ui.widgets[i + 1..] {
                assert_ne!(a.id, b.id);
                let apart = a.rect.x + a.rect.w <= b.rect.x + 0.01
                    || b.rect.x + b.rect.w <= a.rect.x + 0.01
                    || a.rect.y + a.rect.h <= b.rect.y + 0.01
                    || b.rect.y + b.rect.h <= a.rect.y + 0.01;
                // The menu button lies on its row.
                let own = app_of(a.id).is_some() && app_of(a.id) == app_of(b.id);
                assert!(apart || own, "{name}: {a:?} over {b:?}");
            }
        }
        let path = out_dir().join(format!("apps-{name}.bmp"));
        g.save_bmp(&path);
        println!("{}", path.display());
        ui
    }

    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn apps_visual() {
        let light = resolve(Mode::Light, Accent::Teal);
        let dark = resolve(Mode::Dark, Accent::Teal);
        let (default, small) = ((853.0, 959.0), (640.0, 600.0));
        for (name, t) in [
            ("light", &light),
            ("dark", &dark),
            ("contrast", &contrast()),
        ] {
            let mut p = Apps::new(&busy());
            picture(name, &mut p, default, 100, t);
            picture(&format!("{name}-150"), &mut p, default, 150, t);
            act(&mut p, ONLY_IDS);
            act(&mut p, ONLY_IDS + 1);
            act(&mut p, ONLY_IDS + 2);
            act(&mut p, ACTIVITY_BY + 3);
            picture(&format!("{name}-filters-small"), &mut p, small, 100, t);
            act(&mut p, ONLY_IDS);
            act(&mut p, ONLY_IDS + 1);
            act(&mut p, ONLY_IDS + 2);
            p.on_event(&Event::Action(ACTIVITY));
            picture(&format!("{name}-menu"), &mut p, small, 100, t);
            act(&mut p, ACTIVITY_BY);
            p.on_event(&Event::Action(VIEW));
            picture(&format!("{name}-view"), &mut p, small, 100, t);
            p.on_event(&Event::Focus(Some(ROWS + 6)));
            p.scroll.y = 300.0;
            picture(&format!("{name}-focus-small"), &mut p, small, 100, t);
        }
        let mut p = Apps::new(&busy());
        typed(&mut p, "nothing like it");
        picture("light-none", &mut p, default, 100, &light);
    }

    /// Run it in a release build.
    #[test]
    #[ignore = "measures"]
    fn apps_speed() {
        let names: Vec<String> = (0..3000).map(|i| format!("App {i}")).collect();
        let makers: Vec<String> = (0..300).map(|i| format!("Maker {i}")).collect();
        let app = |(i, n): (usize, &String)| (n.clone(), makers[i % 300].clone());
        let all: Vec<(String, String)> = names.iter().enumerate().map(app).collect();
        let apps: Vec<App> = all
            .iter()
            .map(|(n, m)| (&**n, "", Sign::Valid, &**m))
            .collect();
        let mut p = Apps::new(&pc(&apps));
        let t = resolve(Mode::Light, Accent::Teal);
        let mut g = Gfx::offscreen(853, 959, 96.0).unwrap();
        let mut ui = Ui::default();
        let ms = |from: Instant| from.elapsed().as_secs_f64() * 1e3;
        let (mut ticks, mut builds, mut frames) = (vec![], vec![], vec![]);
        for i in 0..100 {
            let start = Instant::now();
            p.on_event(&Event::Tick);
            ticks.push(ms(start));
            let start = Instant::now();
            p.build();
            builds.push(ms(start));
            p.scroll.y = i as f32 * 900.0;
            g.begin(t.bg_top);
            ui.begin();
            let start = Instant::now();
            p.draw(&mut g, &mut ui, PAGE, &t);
            frames.push(ms(start));
            g.end();
        }
        println!(
            "3000 apps: tick {:.2} ms, rows {:.2} ms, frame {:.2} ms",
            median(ticks),
            median(builds),
            median(frames)
        );
    }
}
