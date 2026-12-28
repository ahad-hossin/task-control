//! Tests of pages, panel, dialogs and commands, with made-up screens and no window.

use super::*;
use crate::ui::actions::Verb;
use crate::ui::dialog::Look;
use crate::ui::gfx::testutil::{self, out_dir};
use crate::ui::widgets::TextBox;

mod film;
mod news;
mod setup;

type Log = Rc<RefCell<Vec<(u8, String)>>>;

/// A made-up screen: a search box on pages, and rows with a menu button each.
struct Dummy {
    owner: u8,
    log: Log,
    commands: Rc<RefCell<Vec<(u8, Cmd)>>>,
    search: TextBox,
    focus: Option<u32>,
    rows: u32,
    high: f32,
}

const ROWS: u32 = 0x1000;
const MENUS: u32 = 0x2000;
const PUSH: u32 = 0x3000;

/// ID of owner `o`.
fn id(o: u8, n: u32) -> u32 {
    u32::from(o) << 28 | n
}

impl Drop for Dummy {
    fn drop(&mut self) {
        self.log.borrow_mut().push((self.owner, "gone".into()));
    }
}

impl Screen for Dummy {
    fn draw(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        self.log.borrow_mut().push((self.owner, "draw".into()));
        let mut y = r.y + 12.0;
        if self.owner < 4 {
            let at = rect(r.x + 16.0, y, 200.0, 28.0);
            self.search
                .draw(g, at, "Search", self.focus == Some(SEARCH_ID), t);
            ui.add(Widget::new(SEARCH_ID, Role::Edit, at, "Search"));
            y += 40.0;
        }
        for i in 0..self.rows {
            let at = rect(r.x + 16.0, y, r.w - 32.0, 36.0);
            let button = rect(at.x, y, 40.0, 36.0);
            let row = rect(at.x + 40.0, y, at.w - 40.0, 36.0);
            g.text(&format!("Row {i}"), row, font(14, 400), t.text, Align::Left);
            let name = format!("Row {i}");
            ui.add(Widget {
                action: id(self.owner, MENUS + i),
                tab: false,
                ..Widget::new(id(self.owner, MENUS + i), Role::Button, button, "Menu")
            });
            ui.add(Widget::new(
                id(self.owner, ROWS + i),
                Role::ListItem,
                row,
                name,
            ));
            y += 40.0;
        }
        let at = rect(r.x + 16.0, y, 100.0, 28.0);
        let push = id(self.owner, PUSH);
        kit::button(g, ui, push, at, "Push", Look::Main, true, t);
        self.high = y + 40.0 - r.y;
    }

    fn on_event(&mut self, ev: &Event) -> bool {
        self.log.borrow_mut().push((self.owner, format!("{ev:?}")));
        match *ev {
            Event::Focus(id) => self.focus = id,
            Event::Key { vk, .. } if VIRTUAL_KEY(vk) == VK_ESCAPE => return self.search.clear(),
            Event::Char(_) => return self.search.on_event(ev),
            _ => {}
        }
        false
    }

    fn on_reply(&mut self, id: u64, _: Reply) -> bool {
        let text = format!("reply {}", id << 8 >> 8);
        self.log.borrow_mut().push((self.owner, text));
        true
    }

    fn commands(&mut self) -> Vec<Cmd> {
        let mut all = self.commands.borrow_mut();
        let mine = all.extract_if(.., |c| c.0 == self.owner);
        mine.map(|c| c.1).collect()
    }

    fn title(&self) -> screens::Title {
        screens::Title {
            icon: TitleIcon::Icon("shield"),
            text: format!("Panel {}", self.owner),
        }
    }

    fn height(&self) -> f32 {
        self.high
    }
}

fn dummy(owner: u8, rows: u32, log: &Log) -> Dummy {
    Dummy {
        owner,
        log: log.clone(),
        commands: Rc::default(),
        search: TextBox::default(),
        focus: None,
        rows,
        high: 0.0,
    }
}

/// For the picture tests with the real Monitor screen, whose cog has a menu.
pub(in crate::ui) fn panel(p: &Panel, _: &Arc<Shared>) -> Option<Box<dyn Screen>> {
    (*p != Panel::Settings).then(|| Box::new(dummy(p.owner(), 30, &Log::default())) as _)
}

struct Bench {
    win: Window,
    g: Gfx,
    size: (f32, f32),
    log: Log,
    commands: Rc<RefCell<Vec<(u8, Cmd)>>>,
}

impl Bench {
    fn new() -> Bench {
        Bench::sized((853.0, 700.0), 1.0)
    }

    fn sized(size: (f32, f32), scale: f32) -> Bench {
        Bench::with(Shared::new(None), size, scale)
    }

    fn with(shared: Arc<Shared>, size: (f32, f32), scale: f32) -> Bench {
        let log = Log::default();
        let commands = Rc::<RefCell<Vec<(u8, Cmd)>>>::default();
        let make = |rows: u32| {
            let (log, commands) = (log.clone(), commands.clone());
            move |owner: u8| -> Option<Box<dyn Screen>> {
                let mut screen = dummy(owner, rows, &log);
                screen.commands = commands.clone();
                Some(Box::new(screen))
            }
        };
        let (pages, panels) = (make(8), make(30));
        let make = Make {
            ready: Page::ALL.to_vec(),
            page: Box::new(move |p, _| pages(p.owner())),
            panel: Box::new(move |p, _| panels(p.owner())),
        };
        let mut win = Window::new(shared, make, Some((96.0 * scale) as u32));
        win.active = true;
        win.dirty = true;
        let px = |v: f32| (v * scale) as u32;
        let g = Gfx::offscreen(px(size.0), px(size.1), 96.0 * scale).expect("gfx");
        let mut b = Bench {
            win,
            g,
            size,
            log,
            commands,
        };
        b.draw();
        b
    }

    /// What `wndproc` does after a message: commands, then frames until nothing changes.
    fn draw(&mut self) {
        self.win.obey();
        for _ in 0..5 {
            if !self.win.dirty && !self.win.moved {
                return;
            }
            self.win.draw(&mut self.g, self.size, false);
            assert!(!self.g.end());
            self.win.tell_focus();
            self.win.obey();
        }
        panic!("it never stops drawing");
    }

    fn cmd(&mut self, from: u8, cmd: Cmd) {
        self.commands.borrow_mut().push((from, cmd));
        self.draw();
    }

    fn key(&mut self, vk: VIRTUAL_KEY) {
        self.win.key(vk.0, false, false, false);
        self.draw();
    }

    fn click(&mut self, x: f32, y: f32) {
        self.win.mouse_down(x, y);
        self.draw();
        self.win.mouse_up(x, y);
        self.draw();
    }

    fn click_on(&mut self, id: u32) {
        let r = self.win.ui.get(id).unwrap_or_else(|| panic!("no {id:x}"));
        let r = r.rect;
        self.click(r.x + r.w / 2.0, r.y + r.h / 2.0);
    }

    fn focus(&mut self, id: u32) {
        self.win.ui.focus = Some(id);
        self.win.ui.keyboard = true;
        self.win.tell_focus();
        self.draw();
    }

    /// Who got events that start like this since the last call, without duplicates.
    fn who(&self, what: &str) -> Vec<u8> {
        let mut who: Vec<u8> = Vec::new();
        for (o, _) in self
            .log
            .borrow_mut()
            .drain(..)
            .filter(|l| l.1.starts_with(what))
        {
            if !who.contains(&o) {
                who.push(o);
            }
        }
        who
    }

    fn open(&self) -> Option<Panel> {
        self.win.panel.as_ref().map(|p| p.what)
    }

    fn ask(&mut self, owner: u8, tag: u32) {
        let dialog = Dialog {
            owner,
            tag,
            title: format!("Kill app {tag}?"),
            text: "Work that is not saved is lost.".into(),
            check: Some("Don't ask again"),
            buttons: vec![
                ("Cancel".into(), Look::Plain),
                ("Kill".into(), Look::Danger),
            ],
        };
        self.cmd(owner, Cmd::Ask(dialog));
    }
}

const PAGE_AT: (f32, f32) = (100.0, 300.0);
const PANEL_AT: (f32, f32) = (600.0, 300.0);

#[test]
fn actions_and_replies_go_to_their_owner() {
    let mut b = Bench::new();
    // Every page once, so that three are hidden.
    for page in [Page::Apps, Page::System, Page::Events, Page::Monitor] {
        b.cmd(b.win.page.owner(), Cmd::Go(page));
        assert_eq!(b.win.page, page);
    }
    let shared = b.win.shared.clone();
    let reply = |b: &mut Bench, owner: u8| {
        lock(&shared.replies).push((u64::from(owner) << 56 | 7, Reply::Done));
        b.win.take_replies();
        b.who("reply 7")
    };
    for owner in 0..4 {
        b.who("");
        b.win.run(id(owner, PUSH));
        assert_eq!(b.who("Action"), [owner]);
        assert_eq!(reply(&mut b, owner), [owner]);
    }
    for panel in [Panel::App(1), Panel::Event(1), Panel::Settings, Panel::Cost] {
        let owner = panel.owner();
        b.cmd(0, Cmd::Open(panel));
        b.who("");
        b.win.run(id(owner, PUSH));
        assert_eq!(b.who("Action"), [owner]);
        assert_eq!(reply(&mut b, owner), [owner]);
        b.cmd(owner, Cmd::Close);
        assert_eq!(b.open(), None);
        assert_eq!(b.who("gone"), [owner]);
        // Nobody is there any more.
        assert_eq!(reply(&mut b, owner), []);
        b.win.run(id(owner, PUSH));
        assert_eq!(b.who("Action"), []);
        assert!(lock(&shared.replies).is_empty());
    }
    // The controller takes its own.
    lock(&shared.replies).push((u64::MAX, Reply::Failed));
    b.win.take_replies();
    assert_eq!(lock(&shared.replies).len(), 1);
    // The flow of actions opens what it is asked for.
    b.cmd(0, Cmd::Act(5, Verb::Details));
    assert_eq!(b.open(), Some(Panel::App(5)));
    b.cmd(4, Cmd::Act(5, Verb::Events));
    assert_eq!((b.win.page, b.open()), (Page::Events, None));
    assert_eq!(b.who("Filter(5)"), [3]);
    b.cmd(
        3,
        Cmd::Moment {
            t: 9,
            measure: crate::model::Measure::Gpu,
        },
    );
    assert_eq!(b.win.page, Page::Monitor);
    assert_eq!(b.who("Moment { t: 9, measure: Gpu"), [0]);
}

#[test]
fn a_hidden_page_goes_on_without_being_drawn() {
    let mut b = Bench::new();
    b.focus(id(0, ROWS));
    b.cmd(0, Cmd::Open(Panel::Cost));
    b.focus(id(0, ROWS + 1));
    b.win.run(NAV + 1);
    b.draw();
    assert_eq!(
        (b.win.page, b.open(), b.win.ui.focus),
        (Page::Apps, None, None)
    );
    assert_eq!(b.who("Focus(None)"), [0], "the old page has lost it");
    b.win.handle(WM_TICK, WPARAM(0), LPARAM(0));
    b.win.dirty = true;
    b.draw();
    let log = b.log.clone();
    let got = |o: u8, what: &str| log.borrow().iter().any(|l| l.0 == o && l.1 == what);
    assert!(got(0, "Tick") && got(1, "Tick") && got(1, "draw") && !got(0, "draw"));
    // It is the same page when it comes back, not a new one.
    b.who("");
    b.win.run(NAV);
    b.draw();
    assert_eq!(b.who("gone"), []);
    b.win.run(NAV);
    assert!(b.win.ui.get(NAV).unwrap().selected);
}

#[test]
fn the_mouse_goes_to_what_is_under_it() {
    let mut b = Bench::new();
    let (page, panel) = (PAGE_AT, PANEL_AT);
    let wheel = |b: &mut Bench, (x, y): (f32, f32)| {
        // As WM_MOUSEWHEEL does it.
        if let Some(to) = b.win.place(x, y).filter(|_| !b.win.popup_open()) {
            b.win.dirty |= b.win.send(to, &Event::Wheel { x, y, delta: -1.0 });
        }
        b.draw();
        b.who("Wheel")
    };
    // Page only.
    b.win.mouse_move(panel.0, panel.1);
    assert_eq!(b.who("MouseMove"), [0]);
    assert_eq!(wheel(&mut b, panel), [0]);

    b.cmd(0, Cmd::Open(Panel::App(1)));
    b.who("");
    b.win.mouse_move(panel.0 + 1.0, panel.1);
    let log = b.log.borrow().clone();
    assert_eq!(log[0], (0, "MouseLeave".into()), "the page has lost it");
    assert_eq!(b.who("MouseMove"), [4]);
    b.win.mouse_move(page.0, page.1);
    assert_eq!(b.who("MouseMove"), [0]);
    assert_eq!(wheel(&mut b, page), [0]);
    assert_eq!(wheel(&mut b, panel), [4]);
    assert!(b.win.panel.as_ref().unwrap().scroll.y > 0.0, "it scrolls");
    // A drag stays with who got the press, wherever it goes.
    for (from, to, who) in [(page, panel, 0), (panel, page, 4)] {
        b.win.mouse_down(from.0, from.1);
        b.who("");
        b.win.mouse_move(to.0, to.1);
        assert_eq!(b.who("MouseMove"), [who]);
        b.win.mouse_up(to.0, to.1);
        assert_eq!(b.who("MouseUp"), [who]);
    }

    // A dialog: nobody else, and a click beside it does nothing.
    b.ask(0, 1);
    b.who("");
    b.win.mouse_move(20.0, 200.0);
    b.click(20.0, 200.0);
    assert_eq!(b.who("Mouse"), []);
    assert_eq!(wheel(&mut b, page), []);
    assert_eq!(b.win.dialogs.len(), 1);
    b.click_on(dialog::BUTTON);
    assert_eq!(b.win.dialogs.len(), 0);
    // A menu: a click beside it closes it, and does nothing else.
    let owner = id(0, MENUS);
    b.cmd(
        0,
        Cmd::Menu(Menu {
            owner,
            anchor: rect(16.0, 100.0, 40.0, 36.0),
            items: vec![MenuItem::new("One", id(0, 1000))],
        }),
    );
    assert_eq!(wheel(&mut b, page), []);
    b.who("");
    b.click(300.0, 600.0);
    assert!(b.win.ui.menu.is_none());
    assert_eq!(b.who("MouseDown"), []);
}

#[test]
fn keys_go_to_the_owner_of_the_focus_or_the_panel() {
    let mut b = Bench::new();
    b.key(VK_F5);
    assert_eq!(b.who("Key {"), [0], "page only, no focus");
    b.focus(NAV);
    b.key(VK_F5);
    assert_eq!(b.who("Key {"), [0], "page only, focus in the bar");
    b.win.ui.focus = None;
    b.win.ui.keyboard = false;
    b.cmd(0, Cmd::Open(Panel::App(1)));
    assert_eq!(b.win.ui.focus, None, "opened by mouse");
    for (focus, who) in [
        (None, 4),
        (Some(id(4, ROWS)), 4),
        (Some(PANEL_CLOSE), 4),
        (Some(NAV), 4),
        (Some(id(0, ROWS)), 0),
        (Some(SEARCH_ID), 0),
    ] {
        b.win.ui.focus = focus;
        b.win.tell_focus();
        b.draw();
        b.who("");
        b.key(VK_F5);
        assert_eq!(b.who("Key {"), [who], "focus {focus:x?}");
    }
    // Typing goes to the box with the focus.
    b.win.char(u16::from(b'a'));
    assert_eq!(b.who("Char"), [0]);
    // A key that was held is let go everywhere.
    b.win.key_up(VK_CONTROL.0);
    assert_eq!(b.who("KeyUp"), [0, 4]);
    // Without a use in the panel, the arrow keys scroll it.
    b.win.ui.focus = None;
    b.key(VK_DOWN);
    assert!(b.win.panel.as_ref().unwrap().scroll.y > 0.0);
    // In front of all: nobody else.
    b.ask(0, 1);
    b.who("");
    b.key(VK_F5);
    assert_eq!(b.who("Key {"), []);
}

#[test]
fn the_items_below_open_and_close_their_panel() {
    let mut b = Bench::new();
    let mut open = |id| {
        b.win.run(id);
        b.win.panel.as_ref().map(|p| p.what)
    };
    assert_eq!(open(RUN), Some(Panel::Run));
    assert_eq!(open(COG), Some(Panel::Settings));
    assert_eq!(open(COG), None);
    assert_eq!(open(RUN), Some(Panel::Run));
    assert_eq!(open(RUN), None);
}

#[test]
fn tab_goes_through_what_can_be_seen() {
    let round = |b: &mut Bench| {
        b.win.ui.focus = None;
        let mut seen = Vec::new();
        loop {
            b.key(VK_TAB);
            let id = b.win.ui.focus.expect("a focus");
            if seen.contains(&id) {
                assert_eq!(seen[0], id);
                return seen;
            }
            let w = b.win.ui.focused().expect("it is there");
            assert!(w.rect.h > 0.0, "{id:x} is not in view");
            seen.push(id);
        }
    };
    let mut b = Bench::new();
    let bars = [MIN, MAX, CLOSE, NAV, RUN, COG];
    // One stop for all rows, although each has a menu button.
    let page = [SEARCH_ID, id(0, ROWS), id(0, PUSH)];
    assert_eq!(round(&mut b), [&bars[..], &page].concat());
    b.cmd(0, Cmd::Open(Panel::App(1)));
    let panel = [PANEL_CLOSE, id(4, ROWS), id(4, PUSH)];
    assert_eq!(round(&mut b), [&bars[..], &page, &panel].concat());
    // The page with only its right part covered keeps what can be seen of it.
    let edge = b.win.panel_rect(b.size).unwrap().x;
    for w in b.win.ui.widgets.iter().filter(|w| owner(w.id) == Some(0)) {
        assert!(w.rect.x + w.rect.w <= edge, "{} is under the panel", w.name);
    }
    // At 640 wide the button at the right of the page would be gone. A dialog leaves only itself.
    b.ask(4, 1);
    let own = [dialog::CHECK, dialog::BUTTON, dialog::BUTTON + 1];
    assert_eq!(round(&mut b), own);
    b.key(VK_ESCAPE);
    // Rows are reached one by one with the arrow keys, and scrolled into view.
    b.focus(id(4, ROWS));
    for i in 1..30 {
        b.key(VK_DOWN);
        assert_eq!(b.win.ui.focus, Some(id(4, ROWS + i)));
        assert_eq!(b.win.ui.focused().unwrap().rect.h, 36.0);
    }
}

#[test]
fn escape_closes_one_thing_at_a_time() {
    let mut b = Bench::new();
    b.focus(SEARCH_ID);
    b.win.char(u16::from(b'a'));
    b.key(VK_ESCAPE);
    assert_eq!(b.who("Key {"), [0], "page only");
    let text = |b: &mut Bench| b.win.screen.on_event(&Event::Char('\u{0}'));
    assert!(!text(&mut b));

    // Text in the search and the focus in the panel: the panel closes, the text stays.
    b.focus(SEARCH_ID);
    b.win.char(u16::from(b'a'));
    b.cmd(0, Cmd::Open(Panel::App(1)));
    assert_eq!(b.win.ui.focus, Some(PANEL_CLOSE), "opened by keyboard");
    b.who("");
    b.key(VK_ESCAPE);
    assert_eq!(b.who("Key {"), [4]);
    assert_eq!((b.open(), b.win.ui.focus), (None, Some(SEARCH_ID)));
    // Now the focus is in the search: first the text goes, then the panel.
    b.cmd(0, Cmd::Open(Panel::App(1)));
    b.focus(SEARCH_ID);
    b.key(VK_ESCAPE);
    assert!(b.open().is_some(), "the text was still there");
    b.key(VK_ESCAPE);
    assert!(b.open().is_none());
    assert_eq!(b.win.ui.focus, Some(SEARCH_ID));

    // Dialog over panel, menu over panel.
    b.cmd(0, Cmd::Open(Panel::App(1)));
    b.ask(4, 7);
    b.key(VK_ESCAPE);
    assert_eq!(b.who("Answer { tag: 7, button: 0, checked: false }"), [4]);
    assert!(b.open().is_some());
    b.cmd(
        4,
        Cmd::Menu(Menu {
            owner: id(4, MENUS),
            anchor: Rect::default(),
            items: vec![MenuItem::new("One", id(4, 1000))],
        }),
    );
    b.key(VK_ESCAPE);
    assert!(b.win.ui.menu.is_none() && b.open().is_some());
    assert_eq!(b.win.ui.focus, Some(id(4, MENUS)));
}

#[test]
fn the_focus_goes_back_to_what_opened_it() {
    let mut b = Bench::new();
    let opener = id(0, ROWS + 2);
    b.focus(opener);
    b.cmd(0, Cmd::Open(Panel::App(1)));
    assert_eq!(b.win.ui.focus, Some(PANEL_CLOSE));
    // Another app replaces it and keeps the first opener.
    b.cmd(4, Cmd::Open(Panel::App(2)));
    assert_eq!(b.open(), Some(Panel::App(2)));
    assert_eq!(b.who("gone"), [4]);
    b.key(VK_RETURN); // on the close button
    assert_eq!((b.open(), b.win.ui.focus), (None, Some(opener)));
    // The opener is gone: the list gets it.
    b.cmd(0, Cmd::Open(Panel::App(1)));
    b.win.panel.as_mut().unwrap().back = Some(id(0, ROWS + 99));
    b.key(VK_ESCAPE);
    assert_eq!(b.win.ui.focus, Some(id(0, ROWS)));
    // By mouse. What has the focus on the page keeps it when the panel closes.
    b.click_on(opener);
    b.cmd(0, Cmd::Open(Panel::App(1)));
    assert_eq!(b.win.ui.focus, Some(opener));
    b.click_on(id(0, ROWS + 4));
    b.cmd(0, Cmd::Open(Panel::App(3)));
    b.key(VK_ESCAPE);
    assert_eq!((b.open(), b.win.ui.focus), (None, Some(id(0, ROWS + 4))));
    // Close by a click: back to the opener.
    b.click_on(opener);
    b.cmd(0, Cmd::Open(Panel::App(1)));
    b.click_on(PANEL_CLOSE);
    assert_eq!((b.open(), b.win.ui.focus), (None, Some(opener)));

    // Dialogs, one after the other. The answer goes to who asked.
    b.focus(opener);
    b.ask(0, 1);
    b.ask(0, 2);
    assert!(b.win.ui.dialog.starts_with("Kill app 1?. Work"));
    assert_eq!(b.win.ui.focus, Some(dialog::BUTTON));
    b.click_on(dialog::CHECK);
    b.who("");
    b.click_on(dialog::BUTTON + 1);
    assert_eq!(b.who("Answer { tag: 1, button: 1, checked: true }"), [0]);
    // The window losing the keyboard closes a menu, not a dialog.
    b.win.handle(WM_KILLFOCUS, WPARAM(0), LPARAM(0));
    b.draw();
    assert!(b.win.ui.dialog.starts_with("Kill app 2?"));
    assert!(!b.win.ui.get(dialog::CHECK).unwrap().selected);
    b.key(VK_ESCAPE);
    assert!(b.win.ui.dialog.is_empty());
    assert_eq!(b.win.ui.focus, Some(opener));

    // One that comes while the card is open takes its place, so nobody answers what they cannot see.
    b.win.run(ABOUT);
    b.draw();
    b.ask(0, 3);
    assert!(!b.win.about);
    assert!(b.win.ui.get(dialog::BUTTON).is_some());
    b.key(VK_ESCAPE);
    assert!(!b.win.popup_open());
    assert_eq!(b.win.ui.focus, Some(COG));
}

#[test]
fn the_panel_gets_the_keys_of_what_it_covers() {
    let mut b = Bench::new();
    b.click_on(id(0, ROWS));
    b.cmd(0, Cmd::Open(Panel::App(1)));
    assert!(b.win.keys_to() == Spot::Page, "still to be seen beside it");
    b.win.ui.focus = Some(id(0, ROWS + 99)); // covered: not in the list of widgets
    assert!(b.win.keys_to() == Spot::Panel);
    b.key(VK_ESCAPE);
    assert_eq!(b.open(), None);
}

#[test]
fn the_menu_of_a_widget_opens_by_mouse_and_keyboard() {
    let mut b = Bench::new();
    b.cmd(0, Cmd::Open(Panel::App(1)));
    for owner in [0, 4] {
        let row = id(owner, ROWS + 1);
        let r = b.win.ui.get(row).unwrap().rect;
        b.who("");
        let (x, y) = (r.x + 5.0, r.y + 5.0);
        assert!(b.win.context(Some((x, y))));
        let ev = format!("{:?}", Event::Context { id: row, x, y });
        assert_eq!(b.who(&ev), [owner]);
        assert_eq!(b.win.ui.focus, Some(row));
        assert!(b.win.context(None));
        let (x, y) = (r.x, r.y + r.h);
        let ev = format!("{:?}", Event::Context { id: row, x, y });
        assert_eq!(b.who(&ev), [owner]);
    }
    assert!(!b.win.context(Some((300.0, 10.0))), "the title bar");
    b.ask(0, 1);
    b.who("");
    b.win.context(None);
    assert_eq!(b.who("Context"), []);
}

#[test]
fn nothing_overlaps_at_the_smallest_size() {
    for scale in [1.0, 1.5] {
        for size in [MINIMUM, DEFAULT] {
            let mut b = Bench::sized(size, scale);
            b.cmd(0, Cmd::Open(Panel::App(1)));
            let all = &b.win.ui.widgets;
            let seen = all.iter().filter(|w| w.rect.h > 0.0);
            let seen: Vec<&Widget> = seen.collect();
            for (i, a) in seen.iter().enumerate() {
                let r = a.rect;
                assert!(r.x >= 0.0 && r.y >= 0.0, "{}", a.name);
                assert!(r.x + r.w <= size.0 && r.y + r.h <= size.1, "{}", a.name);
                for c in &seen[..i] {
                    let q = c.rect;
                    let apart = r.x + r.w <= q.x + 0.01
                        || q.x + q.w <= r.x + 0.01
                        || r.y + r.h <= q.y + 0.01
                        || q.y + q.h <= r.y + 0.01;
                    assert!(apart, "{} and {}", a.name, c.name);
                }
            }
            b.ask(0, 1);
            for w in b.win.ui.active() {
                let r = w.rect;
                assert!(b.win.ui.in_front(r.x, r.y), "{}", w.name);
                assert!(b.win.ui.in_front(r.x + r.w - 0.1, r.y + r.h - 0.1));
            }
        }
    }
}

#[test]
#[ignore = "writes pictures to the temp folder"]
fn layers_visual() {
    for (name, mode) in [("light", 0), ("dark", 1), ("contrast", 2)] {
        for (scale, size) in [(1.0, DEFAULT), (1.5, MINIMUM)] {
            let mut b = Bench::sized(size, scale);
            b.win.theme = theme::resolve([Mode::Light, Mode::Dark, Mode::Dark][mode], Accent::Teal);
            if mode == 2 {
                contrast_theme(&mut b.win.theme, |i| {
                    Color(match i {
                        COLOR_WINDOWTEXT => 0xFFFF_FFFF,
                        COLOR_HIGHLIGHT => 0xFF1A_EBFF,
                        _ => 0xFF00_0000,
                    })
                });
            }
            let save = |b: &mut Bench, what: &str| {
                b.win.dirty = true;
                b.draw();
                let file = format!("layers-{name}-{}-{what}.bmp", scale * 100.0);
                b.g.save_bmp(&out_dir().join(file));
            };
            b.cmd(0, Cmd::Open(Panel::App(1)));
            b.focus(PANEL_CLOSE);
            save(&mut b, "panel");
            b.ask(0, 1);
            b.win.checked = true;
            save(&mut b, "dialog");
        }
    }
}

#[test]
fn a_moving_panel_acts_as_if_it_were_there_already() {
    let mut b = Bench::new();
    motion::set_on(true);
    b.cmd(0, Cmd::Open(Panel::App(1)));
    b.draw();
    let close = b.win.ui.get(PANEL_CLOSE).unwrap().rect;
    assert!(motion::moving());
    std::thread::sleep(Duration::from_secs(1));
    b.win.dirty = true; // as `paint` does
    b.draw();
    assert!(!motion::moving(), "nothing moves at rest");
    assert_eq!(b.win.ui.get(PANEL_CLOSE).unwrap().rect, close);

    // Closed: gone for input at once, still drawn on its way out.
    b.key(VK_ESCAPE);
    b.draw();
    assert!(b.win.ui.get(PANEL_CLOSE).is_none() && b.win.leaving.is_some());
    assert!(motion::moving());
    std::thread::sleep(Duration::from_secs(1));
    b.win.dirty = true; // as `paint` does
    b.draw();
    assert!(b.win.leaving.is_none() && !motion::moving());
    motion::set_on(false);
}

/// The real settings in a window of `size`, over a dummy page.
fn settings_in(size: (f32, f32), scale: f32) -> (Bench, std::sync::mpsc::Receiver<WriterMsg>) {
    let mut b = Bench::sized(size, scale);
    let (tx, rx) = std::sync::mpsc::channel();
    b.win.shared.writer.set(tx).ok().unwrap();
    b.win.make.panel = Box::new(screens::panel);
    (b, rx)
}

impl Bench {
    /// The widget of the panel with this name.
    fn named(&self, name: &str) -> Widget {
        let all = self.win.ui.widgets.iter();
        let mut mine = all.filter(|w| of_panel(w.id) && w.role != Role::Text);
        let found = mine.find(|w| w.name.starts_with(name));
        found.unwrap_or_else(|| panic!("no {name}")).clone()
    }

    fn there(&self, name: &str) -> bool {
        let mut all = self.win.ui.widgets.iter();
        all.any(|w| of_panel(w.id) && w.name.starts_with(name))
    }

    fn panel_title(&self) -> String {
        self.win
            .panel
            .as_ref()
            .map_or(String::new(), |p| p.screen.title().text)
    }

    fn scrolled(&self) -> f32 {
        self.win.panel.as_ref().unwrap().scroll.y
    }

    fn typed(&mut self, text: &str) {
        for c in text.chars() {
            self.win.char(c as u16);
            self.draw();
        }
    }
}

#[test]
fn settings_lead_in_and_back_step_by_step() {
    let (mut b, _rx) = settings_in(MINIMUM, 1.0);
    b.click_on(COG);
    assert_eq!(b.panel_title(), "Settings");
    // By mouse, from further down: the way back ends where it began.
    let (x, y) = (600.0, 300.0);
    b.win.dirty |= b.win.send(Spot::Panel, &Event::Wheel { x, y, delta: -1.0 });
    b.draw();
    let from = b.scrolled();
    assert!(from > 0.0);
    b.click_on(b.named("Safety").id);
    assert_eq!((b.panel_title().as_str(), b.scrolled()), ("Safety", 0.0));
    b.click_on(b.named("Back to Settings").id);
    assert_eq!((b.panel_title().as_str(), b.scrolled()), ("Settings", from));

    // By keyboard: in, and back to the same topic, one step for each key.
    let tile = b.named("Safety").id;
    b.focus(tile);
    for back in [VK_ESCAPE, VK_BACK] {
        b.key(VK_RETURN);
        assert_eq!(b.panel_title(), "Safety");
        assert_eq!(b.win.ui.focus, Some(b.named("Back to Settings").id));
        b.key(back);
        assert_eq!(b.panel_title(), "Settings");
        assert_eq!(b.win.ui.focus, Some(tile));
    }
    b.key(VK_BACK);
    assert_eq!(b.open(), None);

    // From a search: result, setting, results, nothing typed, closed.
    b.click_on(COG);
    b.click_on(b.named("Search settings").id);
    b.typed("euro");
    b.key(VK_RETURN);
    assert_eq!(b.panel_title(), "Power and cost");
    assert_eq!(b.win.ui.focus, Some(b.named("Price of one kWh").id));
    b.key(VK_ESCAPE);
    assert!(b.panel_title() == "Settings" && b.there("Electricity price"));
    assert!(!b.there("Look"));
    b.key(VK_ESCAPE);
    assert!(b.there("Look") && b.win.ui.focus == Some(b.named("Search settings").id));
    // Backspace in the empty field is for the text and closes nothing.
    b.key(VK_BACK);
    assert_eq!(b.open(), Some(Panel::Settings));
    b.key(VK_ESCAPE);
    assert_eq!(b.open(), None);
}

/// A link into a setting shows it, also in the smallest window; the way back is the start page.
#[test]
fn links_open_their_setting() {
    use crate::ui::settings::Row;
    let (mut b, _rx) = settings_in(MINIMUM, 1.0);
    for (row, title, name) in [
        (Row::Price, "Power and cost", "Price of one kWh"),
        (Row::Wall, "Power and cost", "Wall meter reading"),
        (Row::CpuTemp, "Temperature", "CPU temperature"),
        (Row::Tabs, "Look", "Show the tab Power"),
        (
            Row::Original,
            "Start and shortcuts",
            "Open Windows Task Manager",
        ),
        (Row::Exit, "Settings", "Exit Task Control"),
        (Row::Support, "Settings", "Support Task Control"),
    ] {
        b.cmd(0, Cmd::Open(Panel::Setting(row)));
        assert_eq!(b.panel_title(), title, "{row:?}");
        let r = b.named(name).rect;
        assert!(r.h >= 28.0 && r.y + r.h <= MINIMUM.1, "{row:?}: {r:?}");
        if title != "Settings" {
            b.key(VK_ESCAPE);
            assert_eq!(b.panel_title(), "Settings");
        }
        // The item of the rail closes it, wherever it was opened.
        b.click_on(COG);
        assert_eq!(b.open(), None);
    }
    // "Your AI" leads back to where it was opened, and only from there.
    b.click_on(COG);
    b.focus(b.named("Your AI").id);
    b.key(VK_RETURN);
    assert_eq!(b.open(), Some(Panel::Ai));
    b.key(VK_ESCAPE);
    assert_eq!(b.panel_title(), "Settings");
    b.cmd(0, Cmd::Open(Panel::Ai));
    b.key(VK_ESCAPE);
    assert_eq!(b.open(), None);
}

/// Tab gets to everything in every topic, and what has the focus can be seen.
#[test]
fn settings_can_be_used_by_keyboard_alone() {
    let (mut b, _rx) = settings_in(MINIMUM, 1.0);
    let topics = [
        "Look",
        "Temperature",
        "Power and cost",
        "History",
        "Start and shortcuts",
        "Safety",
    ];
    for topic in [None].into_iter().chain(topics.map(Some)) {
        b.click_on(COG);
        if let Some(topic) = topic {
            b.focus(b.named(topic).id);
            b.key(VK_RETURN);
        }
        let all = b.win.ui.widgets.iter();
        let mine = all.filter(|w| of_panel(w.id) && w.focusable());
        let mut left: Vec<Widget> = mine.cloned().collect();
        assert!(left.len() > 2, "{topic:?}");
        for _ in 0..60 {
            b.win.key(VK_TAB.0, false, false, false);
            b.draw();
            let Some(w) = b.win.ui.focused().filter(|w| of_panel(w.id)).cloned() else {
                continue;
            };
            assert!(w.rect.h >= 26.0, "{topic:?}: hidden: {w:?}");
            // One stop for those of which one is chosen.
            left.retain(|l| l.id != w.id && !(l.role == Role::Radio && w.role == Role::Radio));
        }
        assert!(left.is_empty(), "{topic:?}: {left:?}");
        b.click_on(COG);
    }
    // The arrow keys go between the topics as they stand.
    b.click_on(COG);
    b.focus(b.named("Search settings").id);
    for (key, name) in [
        (VK_DOWN, "Put this away"),
        (VK_DOWN, "Install Task Control"),
        (VK_DOWN, "Read the CPU temperature"),
        (VK_DOWN, "Temperature"),
        (VK_LEFT, "Look"),
        (VK_DOWN, "Power and cost"),
        (VK_RIGHT, "History"),
        (VK_DOWN, "Safety"),
        (VK_DOWN, "Your AI"),
        (VK_DOWN, "About Task Control"),
        (VK_RIGHT, "Exit Task Control"),
        (VK_DOWN, "Support Task Control"),
    ] {
        b.key(key);
        let now = b.win.ui.focused().map(|w| w.name.clone());
        assert_eq!(now.as_deref(), Some(name), "{key:?}");
    }
}

#[test]
fn a_limit_is_pulled_and_stored_once() {
    let (mut b, rx) = settings_in((853.0, 959.0), 1.0);
    b.cmd(
        0,
        Cmd::Open(Panel::Setting(crate::ui::settings::Row::Limits)),
    );
    let scale = b.named("Warn when the CPU is hotter than");
    assert_eq!(
        (scale.role, scale.value.as_str()),
        (Role::Slider, "No warning")
    );
    let (r, y) = (scale.rect, scale.rect.y + 13.0);
    b.win.mouse_down(r.x + 30.0, y);
    for x in [100.0, 200.0, r.w / 2.0] {
        b.win.mouse_move(r.x + x, y);
        b.draw();
    }
    assert!(rx.try_recv().is_err(), "nothing is stored on the way");
    assert_eq!(
        b.named("Warn when the CPU is hotter than").value,
        "80 \u{b0}C"
    );
    b.win.mouse_up(r.x + r.w / 2.0, y);
    b.draw();
    let stored = |rx: &std::sync::mpsc::Receiver<WriterMsg>| {
        let all = rx.try_iter().filter_map(|m| match m {
            WriterMsg::Setting(key, value) => Some(format!("{key}={value}")),
            _ => None,
        });
        all.collect::<Vec<_>>()
    };
    assert_eq!(stored(&rx), ["temp_max_cpu=80"]);
    // By keys, and not past the ends.
    b.focus(scale.id);
    for key in [VK_RIGHT, VK_PRIOR, VK_END, VK_RIGHT, VK_HOME, VK_LEFT] {
        b.key(key);
    }
    let all = ["81", "86", "120", "120", "40", "40"].map(|v| format!("temp_max_cpu={v}"));
    assert_eq!(stored(&rx), all);
    // The switch takes the warning away and begins it where it makes sense.
    let switch = b.named("Warn when the CPU gets too hot").id;
    b.click_on(switch);
    assert_eq!(
        b.named("Warn when the CPU is hotter than").value,
        "No warning"
    );
    b.click_on(switch);
    assert_eq!(stored(&rx), ["temp_max_cpu=", "temp_max_cpu=95"]);
}

/// The settings in the window with its glass, and on the way into a topic.
#[test]
#[ignore = "writes pictures to the temp folder"]
fn settings_window_visual() {
    for (mode, m) in [(Mode::Dark, "dark"), (Mode::Light, "light")] {
        for (size, scale, s) in [((853.0, 959.0), 1.0, "usual"), (MINIMUM, 1.5, "small")] {
            let shared = crate::ui::gallery::desk(true);
            let (tx, _rx) = std::sync::mpsc::channel();
            let _ = shared.writer.set(tx);
            let make = Make {
                ready: Page::ALL.to_vec(),
                panel: Box::new(screens::panel),
                ..Make::only(Box::new(crate::ui::monitor::Monitor::new(shared.clone())))
            };
            let mut win = Window::new(shared, make, Some((96.0 * scale) as u32));
            win.mode = mode;
            (win.active, win.glass, win.clear) = (true, true, true);
            win.theme = theme::resolve(mode, Accent::Teal).on_glass();
            let (w, h) = ((size.0 * scale) as u32, (size.1 * scale) as u32);
            let mut g = Gfx::offscreen_clear(w, h, 96.0 * scale).expect("gfx");
            let desktop = testutil::desktop(w as usize, h as usize, win.theme.dark);
            let mut save = |win: &mut Window, what: &str, frames: u32| {
                for _ in 0..frames {
                    win.dirty = true;
                    win.draw(&mut g, size, false);
                    assert!(!g.end());
                    win.tell_focus();
                }
                g.lay_over(&desktop);
                g.save_bmp(&out_dir().join(format!("setwin-{m}-{s}-{what}.bmp")));
            };
            win.open_panel(Panel::Settings);
            save(&mut win, "start", 3);
            win.ui.focus = Some(0x6000_1010);
            win.ui.keyboard = true;
            save(&mut win, "focus", 3);
            crate::ui::motion::set_on(true);
            win.activate(0x6000_1010);
            save(&mut win, "way0", 1);
            std::thread::sleep(Duration::from_millis(45));
            save(&mut win, "way1", 1);
            crate::ui::motion::set_on(false);
            win.close_panel(false);
            win.open_panel(Panel::Setting(crate::ui::settings::Row::Limits));
            save(&mut win, "heat", 3);
        }
    }
}
