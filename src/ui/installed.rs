//! The page Apps: what has run lately (`apps.rs`), and what is installed. U7.
//!
//! "Installed" is a tab here and not in System, because who wants to get rid of an app looks under
//! "Apps", as in the settings of Windows.
//!
//! Widget IDs and actions from `0x1C00_0000`, requests with owner 1: see `screens.rs`.
//!
//! While an app is being uninstalled, that takes the place of the list. What happens is in
//! `Shared::uninstall`, not here: a page is gone when the window closes. Nothing is ever removed
//! but by a button here and the question after it.

mod flow;
mod list;
mod words;

use std::collections::HashMap;
use std::mem::{discriminant, take};
use std::sync::Arc;

use windows::Win32::UI::Input::KeyboardAndMouse::{
    VIRTUAL_KEY, VK_DOWN, VK_END, VK_ESCAPE, VK_F5, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RIGHT,
    VK_SPACE, VK_UP,
};

use crate::lang;
use crate::recorder::{lock, Reply, Shared};
use crate::system::Answer;
use crate::ui::apps;
use crate::ui::gfx::{Gfx, Rect};
use crate::ui::kit::{self, edge, faded, rect};
use crate::ui::notifications::part::{Button, Part};
use crate::ui::parts::{self, BLEED, INDENT, MARGIN};
use crate::ui::screens::{Cmd, Screen};
use crate::ui::scroll::Scroll;
use crate::ui::theme::Theme;
use crate::ui::widgets::{Event, Role, TextBox, Ui, SEARCH_ID};
use crate::uninstall::run::Desk;
use crate::uninstall::{self, App, Backup, Class, Flow, Step, What};

use words::Sort;

pub fn open(shared: &Arc<Shared>) -> Option<Box<dyn Screen>> {
    Some(Box::new(Page::new(shared, apps::open(shared)?)))
}

const OWNER: u8 = 1;
const IDS: u32 = 0x1C00_0000;
/// The two tabs.
const TAB: u32 = IDS;
const REFRESH: u32 = IDS + 8;
const CLEAR: u32 = IDS + 9;
/// The button in place of the rows when the search finds nothing.
const RESET: u32 = IDS + 10;
const RETRY: u32 = IDS + 11;
const NOTE: u32 = IDS + 12;
const BAR: u32 = IDS + 13;
const MESSAGE: u32 = IDS + 14;
const STORE: u32 = IDS + 15;
const HELP: u32 = IDS + 17;
/// Opens the menu with the registry entries that can be put back.
const EARLIER: u32 = IDS + 16;
/// Heads of the columns, in the order of `Sort::ALL`.
const SORT: u32 = IDS + 0x20;
/// In the open row of an app.
const UNINSTALL: u32 = IDS + 0x30;
const FORCE: u32 = IDS + 0x31;
const FOLDER: u32 = IDS + 0x32;
/// While an app is being uninstalled.
const HEAD: u32 = IDS + 0x40;
const STEPS: u32 = IDS + 0x41;
const STATUS: u32 = IDS + 0x42;
const PROGRESS: u32 = IDS + 0x43;
const TICKED: u32 = IDS + 0x44;
const AGAIN: u32 = IDS + 0x45;
const BACK: u32 = IDS + 0x46;
/// Does not wait for the uninstaller, or removes nothing more.
const STOP: u32 = IDS + 0x47;
const REMOVE: u32 = IDS + 0x48;
const PUT_BACK: u32 = IDS + 0x49;
const KEPT_AGAIN: u32 = IDS + 0x4A;
const SHOW: u32 = IDS + 0x4B;
/// The two groups of finds, and the check box of each.
const GROUPS: u32 = IDS + 0x50;
const GROUP_TICKS: u32 = IDS + 0x58;
/// Rows of the menu of `EARLIER`.
const PUT: u32 = IDS + 0x80;
const TEXTS: u32 = IDS + 0x100;
/// Of what could not be removed.
const KEPT: u32 = IDS + 0x1_0000;
/// Apps, by the number that `nums` gives them.
const ROWS: u32 = 0x1D00_0000;
/// Finds, by their place in `Step::Finds`, and their check boxes.
const FINDS: u32 = 0x1E00_0000;
const TICKS: u32 = 0x1F00_0000;
const END: u32 = 0x2000_0000;
/// Added to the number of an app for `AppIcons`: far from the IDs of apps, and from System's.
const ICONS: u32 = 0xA000_0000;

/// Not looked at for so many seconds, the list is read again when it is seen.
const OLD: u32 = 30;
/// So many of the latest removals can be put back from the menu.
const EARLIER_MAX: usize = 10;
const TWO_LINES: f32 = 48.0;

// --- The page and its tabs ---

struct Page {
    apps: Box<dyn Screen>,
    installed: Installed,
    /// Whether that is shown.
    on: bool,
    focus: Option<u32>,
    grab: Option<u32>,
}

/// The list with when each was seen running last.
fn used(mut apps: Vec<App>, shared: &Shared) -> Vec<App> {
    uninstall::list::last_used(&mut apps, shared);
    apps
}

impl Page {
    fn new(shared: &Arc<Shared>, apps: Box<dyn Screen>) -> Page {
        let mut installed = Installed::new(shared);
        installed.take_flow();
        Page {
            apps,
            // An uninstallation goes on without the window.
            on: installed.flow.is_some(),
            installed,
            focus: None,
            grab: None,
        }
    }

    fn shown(&mut self) -> &mut dyn Screen {
        match self.on {
            true => &mut self.installed,
            false => &mut *self.apps,
        }
    }
}

impl Screen for Page {
    fn draw(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        if let Some(id) = self.grab.take() {
            (ui.focus, ui.keyboard) = (Some(id), true);
        }
        let y = r.y + 8.0;
        let next = parts::tab(g, ui, TAB, (r.x + MARGIN, y), (t!("Recent"), !self.on), t);
        let end = parts::tab(g, ui, TAB + 1, (next, y), (t!("Installed"), self.on), t);
        if let Some(flow) = self.installed.flow.as_ref().filter(|_| !self.on) {
            // It waits for the user, or will.
            g.rrect(
                rect(end - parts::TAB_GAP - 11.0, y + 7.0, 6.0, 6.0),
                3.0,
                Some(t.accent),
                None,
            );
            if let Some(w) = ui.widgets.last_mut() {
                w.value = tf!("Uninstalling {app}", app = flow.app.name);
            }
        }
        // Its own space at the top is what the tabs leave.
        let below = rect(r.x, r.y + 40.0, r.w, (r.h - 40.0).max(0.0));
        if self.on {
            self.installed
                .draw_tools(g, ui, rect(r.x + MARGIN, y, r.w - 2.0 * MARGIN, 32.0), t);
        }
        self.shown().draw(g, ui, below, t);
    }

    fn on_event(&mut self, ev: &Event) -> bool {
        match *ev {
            Event::Tick | Event::QueryDone | Event::Focus(_) => {
                if let Event::Focus(id) = *ev {
                    self.focus = id;
                }
                let (a, b) = (self.apps.on_event(ev), self.installed.on_event(ev));
                if self.on {
                    b
                } else {
                    a || self.installed.flow.is_some() && b
                }
            }
            Event::Action(a) if a == TAB || a == TAB + 1 => {
                self.on = a != TAB;
                true
            }
            Event::Action(IDS..END) | Event::Answer { .. } => self.installed.on_event(ev),
            Event::Key { vk, .. } if self.focus.is_some_and(|f| f == TAB || f == TAB + 1) => {
                match VIRTUAL_KEY(vk) {
                    VK_LEFT | VK_HOME => self.on = false,
                    VK_RIGHT | VK_END => self.on = true,
                    _ => return false,
                }
                self.grab = Some(TAB + u32::from(self.on));
                true
            }
            _ => self.shown().on_event(ev),
        }
    }

    fn on_reply(&mut self, id: u64, reply: Reply) -> bool {
        self.installed.on_reply(id, reply)
    }

    fn commands(&mut self) -> Vec<Cmd> {
        let mut all = self.apps.commands();
        all.extend(self.installed.commands());
        all
    }
}

// --- What is installed ---

/// What a request was for.
#[derive(Clone, PartialEq, Debug)]
enum Ask {
    Registry,
    Store,
    Backups,
    /// Of this app.
    PutBack(String),
    Reveal,
    /// Ends this app, which runs and shall be uninstalled.
    End(String),
}

/// What the uninstaller is told. It is the only way from a click to `uninstall`.
#[derive(Clone, PartialEq, Debug)]
enum Order {
    Begin(Box<App>, bool),
    StopWaiting,
    Close,
    Remove(Vec<What>),
}

/// An app that is to be uninstalled once the user has answered, or once it has ended.
#[derive(Clone, PartialEq, Debug)]
struct Wish {
    app: App,
    forced: bool,
    /// What of it runs: ID and name.
    running: Vec<(u32, String)>,
}

/// The dialogs.
const ASK_RUNNING: u32 = 1;
const ASK_STORE: u32 = 2;
const ASK_REMOVE: u32 = 3;
const ASK_PUT_BACK: u32 = 4;

/// What stands on the page, from top to bottom.
#[derive(Clone, PartialEq, Debug)]
enum Item {
    /// Place in `all`.
    App(usize),
    /// What happens now: icon, title and text.
    Status(&'static str, String, String),
    /// How many are through, of how many.
    Progress(u32, u32),
    Group(Class),
    /// Place in `Step::Finds`.
    Find(usize),
    /// Place in `Outcome::kept`.
    Kept(usize),
}

struct Placed {
    item: Item,
    top: f32,
    /// Of the row alone, without `card`.
    row_h: f32,
    /// What stands below the row, with the height of each.
    card: Vec<(Part, f32)>,
    h: f32,
}

struct Installed {
    shared: Arc<Shared>,
    /// `None` until there is an answer.
    registry: Option<Result<Vec<App>, String>>,
    store: Option<Result<Vec<App>, String>>,
    backups: Vec<Backup>,
    /// Both together, and those that the search leaves, in order.
    all: Vec<App>,
    lines: Vec<usize>,
    /// Numbers of the rows, which stay the same when the list is read again.
    nums: HashMap<String, u32>,
    search: TextBox,
    /// The other way round than the first click gives it.
    sort: (Sort, bool),
    /// ID of the app whose row is open.
    open: Option<String>,
    /// How the last thing went.
    message: String,
    /// Place of the button that opens the menu of the backups.
    earlier: Rect,

    /// As `Shared::uninstall`.
    flow: Option<Flow>,
    /// The finds, the largest first.
    order: Vec<usize>,
    /// The find whose row is open, and whether those that are not certain are shown.
    find: Option<usize>,
    unsure: bool,
    /// Asked to remove nothing more.
    stopping: bool,
    /// The registry entries of this flow are back.
    restored: bool,

    wish: Option<Wish>,
    putting: Option<Backup>,
    asked: Vec<(u64, Ask)>,
    focus: Option<u32>,
    /// Gets the focus with the next frame. False: only if the keyboard is in use.
    grab: Option<(u32, bool)>,
    /// The widget to scroll to.
    reveal: Option<u32>,
    scroll: Scroll,
    view: Rect,
    /// Width of each column with values.
    column: f32,
    /// Seconds since the last frame.
    unseen: u32,
    out: Vec<Cmd>,
}

impl Installed {
    fn new(shared: &Arc<Shared>) -> Installed {
        Installed {
            shared: shared.clone(),
            registry: None,
            store: None,
            backups: Vec::new(),
            all: Vec::new(),
            lines: Vec::new(),
            nums: HashMap::new(),
            search: TextBox::default(),
            sort: (Sort::Name, false),
            open: None,
            message: String::new(),
            earlier: Rect::default(),
            flow: None,
            order: Vec::new(),
            find: None,
            unsure: false,
            stopping: false,
            restored: false,
            wish: None,
            putting: None,
            asked: Vec::new(),
            focus: None,
            grab: None,
            reveal: None,
            scroll: Scroll::default(),
            view: Rect::default(),
            column: 0.0,
            // Nothing is read before it is looked at.
            unseen: OLD,
            out: Vec::new(),
        }
    }

    // --- Questions ---

    fn work(&mut self, ask: Ask, job: impl FnOnce() -> Answer + Send + 'static) {
        let id = Shared::new_id(OWNER);
        self.asked.push((id, ask));
        // Tests answer themselves.
        if !cfg!(test) {
            self.shared.work(id, move || Reply::System(job()));
        }
    }

    /// Reads the list. A question that is still open is not asked twice.
    fn load(&mut self) {
        let open = |s: &Self, ask| s.asked.iter().any(|a| a.1 == ask);
        if !open(self, Ask::Registry) {
            let shared = self.shared.clone();
            self.work(Ask::Registry, move || {
                let apps = Desk::read().and_then(|d| uninstall::list::registry(&d));
                Answer::Installed(apps.map(|a| used(a, &shared)))
            });
        }
        if !open(self, Ask::Store) {
            let shared = self.shared.clone();
            self.work(Ask::Store, move || {
                let apps = Desk::read().and_then(|d| uninstall::list::store(&d));
                Answer::InstalledStore(apps.map(|a| used(a, &shared)))
            });
        }
        if !open(self, Ask::Backups) {
            self.work(Ask::Backups, || Answer::Backups(uninstall::backups()));
        }
    }

    fn send(&mut self, order: Order) {
        #[cfg(test)]
        tests::ORDERS.with_borrow_mut(|all| all.push(order));
        #[cfg(not(test))]
        {
            let s = &self.shared;
            match order {
                Order::Begin(app, forced) => {
                    if let Err(why) = uninstall::begin(s, *app, forced) {
                        self.message = why;
                    }
                }
                Order::StopWaiting => uninstall::stop_waiting(s),
                Order::Close => uninstall::close(s),
                Order::Remove(ticked) => uninstall::remove(s, ticked),
            }
        }
        self.take_flow();
    }

    /// Takes over how far the uninstallation is. True when something has changed.
    fn take_flow(&mut self) -> bool {
        let new = {
            let new = lock(&self.shared.uninstall);
            if *new == self.flow {
                return false;
            }
            new.clone()
        };
        let step = |f: &Option<Flow>| f.as_ref().map(|f| discriminant(&f.step));
        let moved = step(&new) != step(&self.flow);
        self.flow = new;
        if let Some(Step::Finds(finds, _)) = self.flow.as_ref().map(|f| &f.step) {
            if moved || finds.len() != self.order.len() {
                self.order = (0..finds.len()).collect();
                let size = |i: &usize| std::cmp::Reverse(finds[*i].size);
                self.order.sort_by_key(size);
                // With nothing else to see, they are shown at once.
                self.unsure = finds.iter().all(|f| f.class == Class::Probably);
            }
        }
        if !moved {
            return true;
        }
        self.scroll = Scroll::default();
        (self.find, self.stopping, self.restored) = (None, false, false);
        self.message.clear();
        match self.flow.as_ref().map(|f| &f.step) {
            // Its app is gone from the list, or there is one more to put back.
            None => {
                self.open = None;
                self.grab = Some((SEARCH_ID, false));
                self.load();
            }
            Some(Step::Finds(finds, _)) => {
                self.grab = Some((if finds.is_empty() { BACK } else { REMOVE }, false));
            }
            Some(Step::Running { .. }) | Some(Step::Removing { .. }) => {
                self.grab = Some((STOP, false));
            }
            Some(Step::StillInstalled(_)) => self.grab = Some((AGAIN, false)),
            Some(Step::Done(_)) | Some(Step::Failed(_)) => self.grab = Some((BACK, false)),
            Some(Step::Preparing | Step::Searching) => {}
        }
        true
    }

    fn answer(&mut self, ask: Ask, reply: Reply) -> bool {
        let failed = t!("This did not work. Try again.");
        match (ask, reply) {
            (Ask::Registry, Reply::System(Answer::Installed(all))) => {
                self.registry = Some(all);
                self.merge();
            }
            (Ask::Registry, _) => {
                self.registry = Some(Err(failed.into()));
                self.merge();
            }
            (Ask::Store, Reply::System(Answer::InstalledStore(all))) => {
                self.store = Some(all);
                self.merge();
            }
            (Ask::Store, _) => {
                self.store = Some(Err(failed.into()));
                self.merge();
            }
            (Ask::Backups, Reply::System(Answer::Backups(all))) => self.backups = all,
            (Ask::Backups, _) => return false,
            (Ask::PutBack(app), reply) => {
                let done = match reply {
                    Reply::System(Answer::Done(done)) => done,
                    _ => Err(failed.into()),
                };
                self.restored = done.is_ok();
                self.message = match done {
                    Ok(()) => tf!("The registry entries of {app} are back.", app = app),
                    Err(why) => why,
                };
            }
            (Ask::Reveal, Reply::System(Answer::Done(Err(why)))) => self.message = why,
            (Ask::Reveal, Reply::System(_)) => return false,
            (Ask::Reveal, _) => self.message = failed.into(),
            (Ask::End(name), reply) => self.ended(&name, reply),
        }
        true
    }

    fn reveal(&mut self, path: std::path::PathBuf) {
        let data = self.shared.data_dir.clone();
        self.work(Ask::Reveal, move || {
            let path = path.display().to_string();
            Answer::Done(crate::control::reveal(&path, data.as_deref()))
        });
    }

    fn put_back(&mut self, b: Backup) {
        self.work(Ask::PutBack(b.app.clone()), move || {
            Answer::Done(uninstall::put_back(&b))
        });
    }

    // --- Events ---

    fn act(&mut self, a: u32) -> bool {
        match a {
            _ if self.flow.is_some() => return self.act_flow(a),
            REFRESH | RETRY => self.load(),
            ROWS..FINDS => self.act_list(a),
            CLEAR | RESET | EARLIER | SORT..=FOLDER | PUT..TEXTS => self.act_list(a),
            _ => return false,
        }
        true
    }

    fn key(&mut self, vk: VIRTUAL_KEY, ev: &Event) -> bool {
        let listed = self.flow.is_none();
        if vk == VK_F5 && listed {
            self.load();
            return true;
        }
        if vk == VK_ESCAPE {
            if listed && !self.search.text.is_empty() {
                self.search.clear();
                self.searched();
                return true;
            }
            let open = self.open.take().is_some() && listed;
            return self.find.take().is_some() || open;
        }
        let in_search = self.focus == Some(SEARCH_ID);
        if in_search && !matches!(vk, VK_DOWN | VK_NEXT) {
            return self.typed(ev);
        }
        if let (VK_SPACE, Some(i)) = (vk, self.focus.and_then(find_of)) {
            return self.act(TICKS + i as u32);
        }
        let rows: Vec<u32> = self.items().iter().filter_map(|i| self.row(&i.0)).collect();
        let Some(last) = rows.len().checked_sub(1) else {
            return self.scroll.key(vk.0);
        };
        let here = rows.iter().position(|id| Some(*id) == self.focus);
        let page = ((self.view.h / TWO_LINES) as usize)
            .saturating_sub(1)
            .max(1);
        let to = match (vk, here) {
            (VK_DOWN | VK_NEXT, None) if in_search => 0,
            (VK_DOWN, Some(i)) => (i + 1).min(last),
            (VK_UP, Some(i)) => i.saturating_sub(1),
            (VK_NEXT, Some(i)) => (i + page).min(last),
            (VK_PRIOR, Some(i)) => i.saturating_sub(page),
            (VK_HOME, Some(_)) => 0,
            (VK_END, Some(_)) => last,
            (VK_DOWN, None) if self.focus.is_none() => 0,
            // From a button the page moves.
            _ if self.focus.is_none_or(|f| (IDS..END).contains(&f)) => {
                return self.scroll.key(vk.0)
            }
            _ => return false,
        };
        (self.grab, self.reveal) = (Some((rows[to], true)), Some(rows[to]));
        true
    }

    /// The widget of a row that the arrow keys go to.
    fn row(&self, item: &Item) -> Option<u32> {
        match item {
            Item::App(i) => Some(ROWS + self.num(*i)),
            Item::Find(i) => Some(FINDS + *i as u32),
            Item::Group(Class::Probably) => Some(GROUPS + Class::Probably as u32),
            _ => None,
        }
    }

    // --- Layout ---

    /// What stands on the page, and what is open below each.
    fn items(&self) -> Vec<(Item, Vec<Part>)> {
        match &self.flow {
            Some(flow) => self.flow_items(flow),
            None => self.list_items(),
        }
    }

    /// Where everything stands for the width `w`, and how high all of it is.
    fn layout(&self, g: &mut Gfx, w: f32, t: &Theme) -> (Vec<Placed>, f32) {
        let mut top = 0.0;
        let mut out = Vec::new();
        for (item, parts) in self.items() {
            let row_h = match &item {
                Item::App(_) => parts::ROW_H,
                Item::Status(_, title, text) => flow::status_height(g, title, text, w),
                Item::Progress(..) => 28.0,
                Item::Group(_) => {
                    top += 12.0;
                    TWO_LINES + 4.0
                }
                Item::Find(_) | Item::Kept(_) => TWO_LINES,
            };
            let mut h = row_h;
            let mut card = Vec::new();
            for part in parts {
                let at = rect(0.0, 0.0, w - inset(&item) - 8.0, 0.0);
                let high = part.draw(g, None, 0, at, t);
                h += part.gap() + high;
                card.push((part, high));
            }
            if !card.is_empty() {
                h += if grounded(&item) { 20.0 } else { 12.0 };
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
        (out, top + MARGIN)
    }

    /// Top and bottom of the widget `id`.
    fn place_of(&self, all: &[Placed], id: u32) -> Option<(f32, f32)> {
        for p in all {
            if self.row(&p.item) == Some(id) {
                return Some((p.top, p.top + p.h));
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

    fn draw_items(&mut self, g: &mut Gfx, ui: &mut Ui, t: &Theme) {
        let (all, height) = self.layout(g, self.view.w, t);
        self.scroll.set(self.view, height);
        if let Some((top, bottom)) = self.reveal.take().and_then(|id| self.place_of(&all, id)) {
            self.scroll.reveal(top, bottom);
            self.scroll.set(self.view, height);
        }
        let view = self.view;
        let from = ui.widgets.len();
        g.push_clip(rect(view.x - BLEED, view.y, view.w + 2.0 * BLEED, view.h));
        let mut texts = TEXTS;
        for p in &all {
            let y = parts::snap(g, view.y - self.scroll.y + p.top);
            if y + p.h <= view.y || y >= view.y + view.h {
                continue;
            }
            let ground = grounded(&p.item) && !p.card.is_empty();
            if ground {
                let at = rect(view.x - BLEED, y, view.w + BLEED + 5.0, p.h - 4.0);
                g.rrect(at, 12.0, Some(faded(t.text, 0.04)), edge(t));
            }
            let row = rect(view.x, y, view.w, p.row_h);
            match &p.item {
                Item::App(i) => self.draw_app(g, ui, row, *i, ground, t),
                item => self.draw_flow_item(g, ui, row, item, ground, t),
            }
            let x = view.x + inset(&p.item);
            let mut y = y + p.row_h;
            for (part, h) in &p.card {
                y += part.gap();
                let at = rect(x, y, view.x + view.w - x - 8.0, 0.0);
                part.draw(g, Some(ui), texts, at, t);
                texts += 1;
                y += h;
            }
        }
        g.pop_clip();
        ui.cut(from, parts::row(view));
        self.scroll.draw(g, ui, BAR, t);
    }

    /// A line that says how the last thing went. Returns the lower end.
    fn draw_message(&self, g: &mut Gfx, ui: &mut Ui, (x, y, w): (f32, f32, f32), t: &Theme) -> f32 {
        if self.message.is_empty() {
            return y;
        }
        let text = &self.message;
        let h = g.paragraph(text, (x, y), w, parts::LABEL, Some(t.text));
        let at = rect(x, y, w, h);
        ui.add(crate::ui::widgets::Widget::new(
            MESSAGE,
            Role::Text,
            at,
            text.clone(),
        ));
        ui.strip.clone_from(text);
        y + h + 8.0
    }
}

/// Where what stands below a row begins.
fn inset(item: &Item) -> f32 {
    match item {
        Item::App(_) => INDENT,
        Item::Find(_) => flow::NAME_X,
        _ => flow::STATUS_X,
    }
}

/// Whether an open row and what stands below it lie on one ground.
fn grounded(item: &Item) -> bool {
    matches!(item, Item::App(_) | Item::Find(_))
}

/// The place of a find, by its row or its check box.
fn find_of(id: u32) -> Option<usize> {
    match id {
        FINDS..TICKS => Some((id - FINDS) as usize),
        TICKS..END => Some((id - TICKS) as usize),
        _ => None,
    }
}

/// A button whose action is its ID, for `Part::Buttons`.
fn button(id: u32, label: &'static str, main: bool) -> Button {
    Button {
        id,
        label: label.into(),
        name: label.into(),
        enabled: true,
        main,
    }
}

impl Screen for Installed {
    fn draw(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        if take(&mut self.unseen) >= OLD && self.flow.is_none() {
            self.load();
        }
        if let Some((id, _)) = self.grab.take().filter(|g| g.1 || ui.keyboard) {
            ui.focus = Some(id);
            ui.keyboard |= id != SEARCH_ID;
        }
        let r = rect(r.x + MARGIN, r.y, (r.w - 2.0 * MARGIN).max(0.0), r.h);
        match self.flow.clone() {
            Some(flow) => self.draw_flow(g, ui, r, &flow, t),
            None => self.draw_list(g, ui, r, t),
        }
    }

    fn on_event(&mut self, ev: &Event) -> bool {
        match *ev {
            Event::Tick => {
                self.unseen = self.unseen.saturating_add(1);
                let waits = |f: &Flow| matches!(f.step, Step::Running { .. });
                self.take_flow() || self.flow.as_ref().is_some_and(waits)
            }
            Event::QueryDone => self.take_flow(),
            Event::Action(a) => self.act(a),
            Event::Answer { tag, button, .. } => self.answered(tag, button),
            Event::Focus(id) => {
                self.focus = id;
                if id.is_some_and(|id| (IDS..END).contains(&id)) {
                    self.reveal = id;
                }
                id.is_some()
            }
            Event::Key { vk, .. } => self.key(VIRTUAL_KEY(vk), ev),
            Event::Char(_) => self.focus == Some(SEARCH_ID) && self.typed(ev),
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

    fn on_reply(&mut self, id: u64, reply: Reply) -> bool {
        let Some(at) = self.asked.iter().position(|a| a.0 == id) else {
            return false;
        };
        let ask = self.asked.remove(at).1;
        self.answer(ask, reply)
    }

    fn commands(&mut self) -> Vec<Cmd> {
        take(&mut self.out)
    }
}

#[cfg(test)]
pub(super) mod tests;
