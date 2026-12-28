//! Main window lifetime, title bar, hit test, scaling, input routing. T14.
//!
//! No state is borrowed while Windows is asked to do something that sends messages back, and a
//! message that arrives in the middle of another one gets default handling (see `wndproc`).

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::mem::{replace, take, ManuallyDrop};
use std::ops::Range;
use std::rc::Rc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::{w, Owned, Result, BOOL};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForWindow, GetSystemMetricsForDpi, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{SHAppBarMessage, ABM_GETAUTOHIDEBAREX, APPBARDATA};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::events;
use crate::lang;
use crate::place;
use crate::recorder::{lock, Notice, Query, Reply, Shared, WriterMsg};
use crate::steady;
use crate::ui::actions::Flow;
use crate::ui::dialog::{self, Dialog};
use crate::ui::gfx::{Align, Gfx, Rect};
use crate::ui::kit::{self, edge, faded, font, rect, Look};
use crate::ui::motion::{self, Animated};
use crate::ui::notifications::Key;
use crate::ui::screens::{self, owner, Cmd, Page, Panel, Screen, TitleIcon};
use crate::ui::scroll::Scroll;
use crate::ui::theme::{self, Accent, Color, Mode, Theme};
use crate::ui::welcome::{self, Welcome};
use crate::ui::widgets::{
    high_contrast_theme, inside, popup, rule, Event, Menu, MenuItem, Role, Ui, Widget, SEARCH_ID,
    WINDOW_IDS,
};
use crate::ui::{ai_panel, make_icon, notifications, settings, uia};
use crate::ui::{WM_QUERY_DONE, WM_SETTINGS, WM_TICK};
use crate::update::{self, Shown};
use ground::Ground;

mod ground;

/// Runs (`lparam` 0) or focuses (`lparam` 1) the widget whose ID is `wparam`. For `uia`.
pub const WM_WIDGET: u32 = WM_APP + 16;

/// Where the window gets its screens from.
pub struct Make {
    /// Pages with an item in the navigation bar.
    pub ready: Vec<Page>,
    pub page: MakePage,
    pub panel: MakePanel,
}

type MakePage = Box<dyn Fn(Page, &Arc<Shared>) -> Option<Box<dyn Screen>>>;
type MakePanel = Box<dyn Fn(&Panel, &Arc<Shared>) -> Option<Box<dyn Screen>>>;

impl Make {
    /// The real ones.
    fn all() -> Make {
        Make {
            ready: Page::ALL
                .into_iter()
                .filter(|p| screens::ready(*p))
                .collect(),
            page: Box::new(screens::page),
            panel: Box::new(screens::panel),
        }
    }

    /// For tests: `screen` in place of Monitor, and nothing else.
    #[cfg(test)]
    pub(super) fn only(screen: Box<dyn Screen>) -> Make {
        let screen = Cell::new(Some(screen));
        Make {
            ready: vec![Page::Monitor],
            page: Box::new(move |_, _| screen.take()),
            panel: Box::new(|_, _| None),
        }
    }
}

// Sizes in DIPs.
const DEFAULT: (f32, f32) = (853.0, 959.0);
const MINIMUM: (f32, f32) = (640.0, 600.0);
const TITLE_H: f32 = 44.0;
const BUTTON_W: f32 = 48.0;
/// Width of the navigation rail at the left. The longest name fits into an item with some room.
pub(super) const RAIL_W: f32 = 68.0;
/// Room at both sides of an item.
pub(super) const RAIL_EDGE: f32 = 6.0;
/// Height of an item of the rail, and the distance from one to the next.
const RAIL_ITEM: (f32, f32) = (52.0, 56.0);
/// The panel goes this much further out than it is wide, and its shadow with it.
const SHADE: f32 = 40.0;
/// Title and close button of the panel.
const HEAD_H: f32 = 60.0;

// Widget IDs of the window. For all but `CARD` the action has the same number.
/// Settings, at the bottom of the rail.
const COG: u32 = WINDOW_IDS + 1;
/// Run, above it.
const RUN: u32 = WINDOW_IDS + 5;
const MIN: u32 = WINDOW_IDS + 2;
const MAX: u32 = WINDOW_IDS + 3;
const CLOSE: u32 = WINDOW_IDS + 4;
/// Item of the first page in the rail, plus the place in `Page::ALL`.
const NAV: u32 = WINDOW_IDS + 0x10;
const DISMISS: u32 = WINDOW_IDS + 6;
/// The strip that tells of something new in Alerts: its text and its buttons.
const STRIP: u32 = WINDOW_IDS + 7;
const STRIP_SHOW: u32 = WINDOW_IDS + 8;
const STRIP_CLOSE: u32 = WINDOW_IDS + 9;
const STRIP_ACT: u32 = WINDOW_IDS + 10;
/// First line of the About card.
const CARD: u32 = WINDOW_IDS + 0x20;
// Actions of the menu of Settings, for the settings panel too.
pub const ABOUT: u32 = WINDOW_IDS + 0x40;
/// Ends the program.
pub const EXIT: u32 = WINDOW_IDS + 0x41;
/// Action of "Run the setup again" in the About card.
const SETUP: u32 = WINDOW_IDS + 0x42;
/// "Check now" in the About card, and what stands there instead when there is more to see.
const CHECK: u32 = WINDOW_IDS + 0x43;
const UPDATE: u32 = WINDOW_IDS + 0x44;
/// What the About card says of updates.
const UPDATE_TEXT: u32 = WINDOW_IDS + 0x45;
/// Plus the place in `MODES`.
pub const THEME: u32 = WINDOW_IDS + 0x50;
/// Plus the place in `ACCENTS`. Changes the accent of the theme that is shown.
pub const ACCENT: u32 = WINDOW_IDS + 0x60;
// The frame of the panel, whose owner number is 7. Its content is numbered by whoever draws it.
const PANEL_TITLE: u32 = 0x7000_0000;
const PANEL_CLOSE: u32 = PANEL_TITLE + 1;
const PANEL_BAR: u32 = PANEL_TITLE + 2;

const RETRY_TIMER: usize = 1;
/// Draws what the last move of the mouse has changed: see `Window::hold`.
const FRAME_TIMER: usize = 2;
/// A saved position that arrives later than this after opening is kept for the next time.
const LATE: Duration = Duration::from_millis(500);
/// How long the taskbar has to say whether it hides itself.
const BARS_WAIT: Duration = Duration::from_millis(100);

/// Setting, name for the user, mode.
pub const MODES: [(&str, &str, Mode); 3] = [
    ("light", n!("Light"), Mode::Light),
    ("dark", n!("Dark"), Mode::Dark),
    ("system", n!("System"), Mode::System),
];
pub const ACCENTS: [(&str, &str, Accent); 6] = [
    ("teal", n!("Teal"), Accent::Teal),
    ("purple", n!("Purple"), Accent::Purple),
    ("blue", n!("Blue"), Accent::Blue),
    ("green", n!("Green"), Accent::Green),
    ("orange", n!("Orange"), Accent::Orange),
    ("pink", n!("Pink"), Accent::Pink),
];
/// Setting keys. The accent of the light theme is at `ACCENT_KEYS[0]`, of the dark one at 1.
const PLACE_KEY: &str = "window";
pub const THEME_KEY: &str = "theme";
pub const ACCENT_KEYS: [&str; 2] = ["accent_light", "accent_dark"];

/// Position of the window when not maximized, in screen pixels at `dpi`.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Place {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    dpi: u32,
    max: bool,
}

impl Place {
    fn save(&self) -> String {
        let Place {
            x,
            y,
            w,
            h,
            dpi,
            max,
        } = self;
        format!("{x} {y} {w} {h} {dpi} {}", u8::from(*max))
    }

    /// `None` for anything that is not a usable position.
    fn parse(s: &str) -> Option<Place> {
        let v: Vec<i32> = s
            .split(' ')
            .map(|n| n.parse().ok())
            .collect::<Option<_>>()?;
        let &[x, y, w, h, dpi, max] = v.as_slice() else {
            return None;
        };
        let sane = [x, y].iter().all(|v| v.abs() < 1 << 20)
            && [w, h].iter().all(|v| (1..1 << 20).contains(v))
            && (48..=960).contains(&dpi);
        sane.then_some(Place {
            x,
            y,
            w,
            h,
            dpi: dpi as u32,
            max: max != 0,
        })
    }
}

/// The settings as last read or changed in this run, so that only the first window of a run
/// depends on how fast the database answers.
#[derive(Clone, Copy)]
struct Saved {
    place: Option<Place>,
    mode: Option<Mode>,
    accents: [Option<Accent>; 2],
}

/// Handle and state of the window.
type Open = (HWND, Rc<RefCell<Window>>);

thread_local! {
    /// For the window that opens next, as it begins again in another language: page, whether
    /// Settings is open, and whether the keyboard is in use.
    static RESUME: Cell<Option<(Page, bool, bool)>> = const { Cell::new(None) };
    static SAVED: Cell<Saved> = const {
        Cell::new(Saved { place: None, mode: None, accents: [None; 2] })
    };
    /// The one open window. Its handle is null while it is being created.
    ///
    /// Never dropped with the thread: by then Windows holds a lock under which letting go of
    /// Direct2D hangs. A window still open at the end of the thread is left to Windows.
    static OPEN: ManuallyDrop<RefCell<Option<Open>>> =
        const { ManuallyDrop::new(RefCell::new(None)) };
}

fn update_saved(f: impl FnOnce(&mut Saved)) {
    let mut saved = SAVED.get();
    f(&mut saved);
    SAVED.set(saved);
}

/// The theme and accent that are chosen now, for the settings panel.
pub fn chosen(t: &Theme) -> (Mode, Accent) {
    let saved = SAVED.get();
    let accent = saved.accents[usize::from(t.dark)];
    let mode = saved.mode.unwrap_or(Mode::System);
    (mode, accent.unwrap_or(Accent::Teal))
}

/// The open side panel.
struct Side {
    what: Panel,
    screen: Box<dyn Screen>,
    scroll: Scroll,
    /// What had the focus before the first panel opened.
    back: Option<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Spot {
    Page,
    Panel,
    /// The setup, which leaves only the title bar in use.
    Setup,
}

/// What is in front of page and panel. One that has been closed is still drawn on its way out.
enum Front {
    Menu(Menu),
    About,
    /// And whether its check box is on.
    Dialog(Dialog, bool),
}

impl Front {
    /// Where it grows from: what opened it, or the middle of a window of `size` DIPs.
    fn source(&self, size: (f32, f32)) -> (f32, f32) {
        match self {
            Front::Menu(m) => {
                let a = m.anchor;
                (a.x + a.w.min(80.0) / 2.0, a.y + a.h / 2.0)
            }
            _ => (size.0 / 2.0, size.1 / 2.0),
        }
    }

    /// The same one, whatever its rows say by now.
    fn is(&self, other: &Front) -> bool {
        match (self, other) {
            (Front::Menu(a), Front::Menu(b)) => (a.owner, a.anchor) == (b.owner, b.anchor),
            (Front::About, Front::About) => true,
            (Front::Dialog(a, _), Front::Dialog(b, _)) => a == b,
            _ => false,
        }
    }
}

/// All per-window state. Dropped, with every graphics object, in `WM_NCDESTROY`.
pub struct Window {
    hwnd: HWND,
    shared: Arc<Shared>,
    make: Make,
    /// The page that is shown.
    page: Page,
    screen: Box<dyn Screen>,
    /// The others that were shown before.
    hidden: Vec<(Page, Box<dyn Screen>)>,
    panel: Option<Side>,
    /// A closed panel on its way out. It is only drawn.
    leaving: Option<Side>,
    /// How far the panel is in: 0 outside, 1 in its place.
    slide: Animated,
    /// How far what is in front has appeared, and what it is. It stays until it has faded out.
    pop: Animated,
    front: Option<Front>,
    /// Top of the mark of the chosen page in the rail.
    mark: Animated,
    /// The page it is at.
    mark_of: Option<Page>,
    /// When the blurred page behind what is in front was last made, or found not to be wanted.
    frosted: Option<Instant>,
    /// Surfaces may be glass, as found by `check_glass` at that time.
    glass: bool,
    looked: Option<Instant>,
    /// The desktop shows through: what is drawn has an alpha.
    clear: bool,
    /// What makes it so. Missing after it failed, until glass is off and on again.
    ground: Option<Ground>,
    ground_failed: bool,
    /// The setup over page and panel, how far it has appeared, and what is still seen of it.
    setup: Option<Welcome>,
    setup_in: Animated,
    setup_out: Option<Welcome>,
    /// Menu and questions of `actions.rs`.
    flow: Flow,
    /// Open dialogs. The first one is shown.
    dialogs: VecDeque<Dialog>,
    /// Its check box is on.
    checked: bool,
    /// What had the focus before it.
    before: Option<u32>,
    /// The focus was given back: if that widget is gone, the list gets it.
    restore: bool,
    /// The panel is scrolled to the widget with the focus.
    reveal: bool,
    /// What the strip over the page says, until it is closed or Notifications is opened.
    strip: Option<notifications::Strip>,
    /// What there is to see of updates, read only when it can have changed.
    update: Option<Shown>,
    /// Numbers in the navigation bar, as last drawn.
    badges: [u32; 5],
    /// Made by the first paint, and again after it was lost.
    gfx: Option<Gfx>,
    /// Frames in a row that could not be drawn.
    lost: u32,
    ui: Ui,
    theme: Theme,
    mode: Mode,
    accents: [Accent; 2],
    dpi_override: Option<u32>,
    about: bool,
    /// Has the keyboard.
    active: bool,
    /// The frame on screen is out of date, and all of it has to be drawn.
    dirty: bool,
    /// The screen wants a frame after a mouse move. `Screen::over` says how much of one.
    moved: bool,
    /// Which widgets came from `Screen::draw_over`.
    on_top: Range<usize>,
    /// Focus as last told to the screen.
    told: Option<u32>,
    /// Widget the mouse button went down on.
    press: Option<u32>,
    /// Where the mouse button went down: that screen gets every move until it is released.
    drag: Option<Spot>,
    /// The screen the pointer is over.
    over: Option<Spot>,
    /// Size in DIPs of the frame that was last drawn.
    size: (f32, f32),
    /// Last pointer position, while Windows tracks it.
    pointer: Option<(f32, f32)>,
    /// The key just pressed was used up, so the character it types is dropped.
    eat: bool,
    /// First half of a character outside the basic plane.
    high: u16,
    /// Settings asked for, with their request IDs.
    asked: Vec<(u64, &'static str)>,
    /// Settings to ask for again.
    failed: Vec<&'static str>,
    tries: u32,
    /// Start of the last frame.
    drawn: Option<Instant>,
    /// `FRAME_TIMER` runs.
    held: bool,
    /// Moves of the mouse draw no more often than this, a little less than the time between two
    /// refreshes of the screen. A mouse can send 1000 a second.
    apart: Duration,
    opened: Instant,
    /// Position after opening. It is saved on closing only when it changed.
    placed: Option<Place>,
    /// For the taskbar and Alt+Tab, which do not make copies.
    icons: Vec<Owned<HICON>>,
}

impl Window {
    /// Creates and shows the main window. `dpi_override` forces a scale for screenshots.
    ///
    /// Call it on the thread that runs the message loop. With a window already open it returns
    /// that one. Bringing it to the front is up to the caller.
    pub fn open(shared: Arc<Shared>, dpi_override: Option<u32>) -> Result<HWND> {
        open_with(shared, Make::all(), dpi_override, true)
    }

    /// Destroys the window, which frees every graphics object.
    pub fn close(hwnd: HWND) {
        // SAFETY: fails and does nothing else when the window is gone.
        let _ = unsafe { DestroyWindow(hwnd) };
    }

    /// Notes where the user is, for the window that is opened after this one is closed. False
    /// when this one cannot go now.
    pub fn remember(hwnd: HWND) -> bool {
        let mut can = false;
        change(hwnd, |win| {
            can = win.dialogs.is_empty() && win.setup.is_none();
            if can {
                let now = place_of(hwnd);
                update_saved(|s| s.place = now.or(s.place));
                let settings = win.owner_of_panel() == Some(Panel::Settings.owner());
                RESUME.set(Some((win.page, settings, win.ui.keyboard)));
            }
        });
        can
    }

    fn new(shared: Arc<Shared>, make: Make, dpi_override: Option<u32>) -> Window {
        let screen = (make.page)(Page::Monitor, &shared);
        let mut win = Window {
            hwnd: HWND::default(),
            flow: Flow::new(&shared),
            shared,
            make,
            page: Page::Monitor,
            screen: screen.expect("Monitor is always there"),
            hidden: Vec::new(),
            panel: None,
            leaving: None,
            slide: Animated::new(0.0),
            pop: Animated::new(0.0),
            front: None,
            mark: Animated::new(0.0),
            mark_of: None,
            frosted: None,
            glass: false,
            looked: None,
            clear: false,
            ground: None,
            ground_failed: false,
            setup: None,
            setup_in: Animated::new(0.0),
            setup_out: None,
            dialogs: VecDeque::new(),
            checked: false,
            before: None,
            restore: false,
            reveal: false,
            strip: None,
            update: None,
            badges: [0; 5],
            gfx: None,
            lost: 0,
            ui: Ui::default(),
            theme: theme::resolve(Mode::Light, Accent::Teal),
            mode: Mode::System,
            accents: [Accent::Teal; 2],
            dpi_override: dpi_override.map(|d| d.clamp(48, 960)),
            about: false,
            active: false,
            dirty: false,
            moved: false,
            on_top: 0..0,
            told: None,
            press: None,
            drag: None,
            over: None,
            size: (0.0, 0.0),
            pointer: None,
            eat: false,
            high: 0,
            asked: Vec::new(),
            failed: Vec::new(),
            tries: 0,
            drawn: None,
            held: false,
            apart: refresh(HWND::default()),
            opened: Instant::now(),
            placed: None,
            icons: Vec::new(),
        };
        win.retheme();
        win.read_update();
        // Something was done there that made the program begin again.
        if place::has_news() {
            win.open_panel(Panel::Setting(settings::Row::History));
        }
        if let Some((page, settings, keyboard)) = RESUME.take() {
            win.ui.keyboard = keyboard;
            win.go(page);
            if settings {
                win.open_panel(Panel::Setting(settings::Row::Language));
                win.slide.set(1.0);
            }
        }
        win.greet();
        win
    }

    // --- The setup ---

    /// Shows the setup, if it is wanted now: at the first start, or while it still works.
    fn greet(&mut self) {
        if self.setup.is_none() {
            if let Some(setup) = welcome::at_opening(&self.shared) {
                self.open_setup(setup);
            }
        }
    }

    fn open_setup(&mut self, setup: Welcome) {
        self.about = false;
        self.close_panel(false);
        self.leave_screen();
        self.drag = None;
        (self.setup, self.setup_out) = (Some(setup), None);
        self.setup_in.set(0.3); // to be seen in the first frame
        self.setup_in.go(1.0, motion::FEEDBACK);
        self.ui.hot = None;
        self.dirty = true;
    }

    /// Takes the setup away once it is over.
    fn close_setup(&mut self) {
        if self.setup.as_ref().is_some_and(Welcome::over) {
            self.setup_out = self.setup.take();
            self.setup_in.go(0.0, motion::FEEDBACK);
            (self.over, self.drag) = (None, None);
            (self.ui.focus, self.ui.hot) = (None, None);
            self.restore = true;
            self.dirty = true;
        }
    }

    // --- Settings ---

    /// Asks the database for `keys`. The answers come with `WM_QUERY_DONE`.
    fn ask(&mut self, keys: Vec<&'static str>) {
        for key in keys {
            match self.shared.ask(OWN, Query::Setting(key.into())) {
                Some(id) => self.asked.push((id, key)),
                None => self.failed.push(key), // until `WM_SETTINGS`
            }
        }
    }

    /// Hands every answer that has arrived to the screen that asked. Those whose screen is gone
    /// are dropped. True when the saved position is among those for the window itself.
    fn take_replies(&mut self) -> bool {
        let ours = |r: &mut (u64, Reply)| (r.0 >> 56) as u8 != CONTROLLER;
        let all: Vec<_> = lock(&self.shared.replies).extract_if(.., ours).collect();
        let mut mine = Vec::new();
        for (id, reply) in all {
            let from = (id >> 56) as u8;
            if from == OWN {
                mine.push((id, reply));
                continue;
            }
            if from == welcome::OWNER {
                self.dirty |= self.setup.as_mut().is_some_and(|s| s.on_reply(id, reply));
                self.close_setup();
                continue;
            }
            let redraw = self.to(from).is_some_and(|s| s.on_reply(id, reply));
            // The page says itself how much of it that is.
            if from == self.page.owner() {
                self.moved |= redraw;
            } else if self.panel.as_ref().is_some_and(|p| p.what.owner() == from) {
                self.dirty |= redraw;
            }
        }
        if mine.is_empty() {
            return false;
        }
        let mut placed = false;
        for (id, reply) in mine {
            let Some(at) = self.asked.iter().position(|a| a.0 == id) else {
                continue;
            };
            let (_, key) = self.asked.swap_remove(at);
            let Reply::Setting(value) = reply else {
                self.failed.push(key);
                continue;
            };
            let Some(value) = value else { continue };
            update_saved(|s| match key {
                PLACE_KEY => {
                    s.place = Place::parse(&value);
                    placed = s.place.is_some();
                }
                THEME_KEY => s.mode = MODES.iter().find(|m| m.0 == value).map(|m| m.2),
                _ => {
                    let accent = ACCENTS.iter().find(|a| a.0 == value).map(|a| a.2);
                    s.accents[usize::from(key == ACCENT_KEYS[1])] = accent;
                }
            });
        }
        self.retheme();
        // The database is still being opened. Without one there is nothing to wait for.
        if !self.failed.is_empty() && self.shared.recording.load(Relaxed) && self.tries < 60 {
            let wait = 50 << self.tries.min(5);
            self.tries += 1;
            // SAFETY: plain call. The timer ends with the window at the latest.
            unsafe { SetTimer(Some(self.hwnd), RETRY_TIMER, wait, None) };
        }
        placed
    }

    /// Stores a setting the user has just chosen. An answer still on its way is older.
    fn store(&mut self, key: &'static str, value: &str) {
        self.asked.retain(|a| a.1 != key);
        self.failed.retain(|k| *k != key);
        if let Some(writer) = self.shared.writer.get() {
            let _ = writer.send(WriterMsg::Setting(key.into(), value.into()));
        }
    }

    /// Works out the colors again, from the settings and from Windows.
    fn retheme(&mut self) {
        let saved = SAVED.get();
        self.mode = saved.mode.unwrap_or(Mode::System);
        self.accents = saved.accents.map(|a| a.unwrap_or(Accent::Teal));
        let dark = match self.mode {
            Mode::Light => false,
            Mode::Dark => true,
            Mode::System => theme::system_is_dark(),
        };
        let mode = if dark { Mode::Dark } else { Mode::Light };
        let mut theme = theme::resolve(mode, self.accents[usize::from(dark)]);
        if high_contrast() {
            // SAFETY: plain call.
            contrast_theme(&mut theme, |i| Color::from_ref(unsafe { GetSysColor(i) }));
        } else if self.glass {
            theme = theme.on_glass();
        }
        if theme != self.theme {
            self.theme = theme;
            self.dirty = true;
            self.dark_frame();
        }
    }

    /// Lets Windows draw the window border and the system menu to match.
    fn dark_frame(&self) {
        attribute(
            self.hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            i32::from(self.theme.dark),
        );
        if let Some(ground) = &self.ground {
            let _ = ground.set_dark(self.theme.dark);
        }
    }

    /// Makes the window glass or solid, as Windows wants it now. Looks once a second at most.
    fn check_glass(&mut self) {
        let second = Duration::from_secs(1);
        if self.looked.is_some_and(|at| at.elapsed() < second) {
            return;
        }
        self.looked = Some(Instant::now());
        self.apart = refresh(self.hwnd);
        // SAFETY: plain call.
        let remote = unsafe { GetSystemMetrics(SM_REMOTESESSION) } != 0;
        let calm = !self.shared.steady.overloaded();
        self.set_glass(calm && !remote && !high_contrast() && theme::may_frost());
    }

    fn set_glass(&mut self, glass: bool) {
        if glass != self.glass {
            self.glass = glass;
            self.ground_failed = false;
            self.retheme();
        }
        if glass == self.ground.is_some() || (glass && self.ground_failed) {
            return;
        }
        self.gfx = None; // it draws into another window from now on
        self.ground = None;
        if glass {
            self.ground = Ground::new(self.hwnd, self.theme.dark).ok();
            self.ground_failed = self.ground.is_none();
        }
        self.clear = self.ground.is_some();
    }

    /// Checks a signature, so not for every frame.
    fn read_update(&mut self) {
        let new = update::shown(&self.shared);
        self.dirty |= new != self.update;
        self.update = new;
    }

    // --- Actions ---

    /// A menu, dialog or card is in front, and the rest cannot be used.
    fn popup_open(&self) -> bool {
        self.about || self.ui.menu.is_some() || !self.dialogs.is_empty()
    }

    /// Closes the menu, dialog or card in front.
    fn dismiss(&mut self) {
        if self.ui.close_menu() {
            self.dirty = true;
        } else if !self.dialogs.is_empty() {
            self.answer(0);
        } else if take(&mut self.about) {
            self.ui.focus = Some(COG);
            self.ui.hot = None;
            self.dirty = true;
        }
    }

    /// Runs the action of a widget in use.
    fn activate(&mut self, id: u32) {
        let Some(action) = self.ui.get(id).filter(|w| w.enabled).map(|w| w.action) else {
            return;
        };
        self.ui.close_menu();
        self.run(action);
    }

    fn run(&mut self, action: u32) {
        self.dirty = true;
        match action {
            0 => {}
            a if (NAV..NAV + Page::ALL.len() as u32).contains(&a) => {
                self.go(Page::ALL[(a - NAV) as usize]);
            }
            PANEL_CLOSE => self.close_panel(true),
            dialog::CHECK => self.checked = !self.checked,
            a if (dialog::BUTTON..dialog::BUTTON + 0x10).contains(&a) => {
                self.answer((a - dialog::BUTTON) as u8);
            }
            COG | RUN if self.owner_of_panel() == Some(below(action).owner()) => {
                self.close_panel(true);
            }
            RUN => _ = self.open_panel(Panel::Run),
            COG if self.open_panel(Panel::Settings) => {}
            COG => {
                let anchor = self.ui.get(COG).map(|w| w.rect).unwrap_or_default();
                let menu = Menu {
                    owner: COG,
                    anchor: Rect {
                        h: anchor.h - 4.0,
                        ..anchor
                    },
                    items: self.cog_items(),
                };
                self.ui.open_menu(menu);
            }
            MIN => self.command(SC_MINIMIZE),
            MAX if self.zoomed() => self.command(SC_RESTORE),
            MAX => self.command(SC_MAXIMIZE),
            CLOSE => self.command(SC_CLOSE),
            DISMISS => self.dismiss(),
            STRIP_SHOW => {
                let key = self.strip.as_ref().and_then(|s| s.key);
                self.command_of_screen(key.map_or(Cmd::Go(Page::Notifications), Cmd::Alert));
            }
            STRIP_ACT => {
                let strip = self.strip.as_ref();
                let act = strip.and_then(|s| Some((s.key?, s.act?)));
                if let Some((key, (_, app, verb))) = act {
                    self.flow.act_for(key, app, verb, false);
                }
            }
            STRIP_CLOSE => {
                self.strip = None;
                self.restore = true;
            }
            ABOUT => {
                self.about = true;
                self.ui.focus = self.ui.keyboard.then_some(DISMISS);
            }
            SETUP => {
                let setup = welcome::again(&self.shared);
                self.open_setup(setup);
            }
            CHECK => {
                update::check(&self.shared);
                self.read_update();
            }
            UPDATE => {
                self.about = false;
                self.ui.focus = Some(COG); // where it comes back to
                self.close_panel(false);
                self.open_panel(Panel::Setting(settings::Row::Updates));
            }
            EXIT => self.shared.post(WM_CLOSE),
            a if (THEME..THEME + MODES.len() as u32).contains(&a) => {
                let (key, _, mode) = MODES[(a - THEME) as usize];
                update_saved(|s| s.mode = Some(mode));
                self.store(THEME_KEY, key);
                self.retheme();
            }
            a if (ACCENT..ACCENT + ACCENTS.len() as u32).contains(&a) => {
                let (key, _, accent) = ACCENTS[(a - ACCENT) as usize];
                let slot = usize::from(self.theme.dark);
                update_saved(|s| s.accents[slot] = Some(accent));
                self.store(ACCENT_KEYS[slot], key);
                self.retheme();
            }
            a if owner(a) == Some(welcome::OWNER) => {
                self.send(Spot::Setup, &Event::Action(a));
            }
            a => {
                if let Some(screen) = self.holder(a) {
                    screen.on_event(&Event::Action(a));
                }
            }
        }
    }

    // --- Screens ---

    /// The screen with this owner number, if there is one now.
    fn to(&mut self, owner: u8) -> Option<&mut dyn Screen> {
        if owner == self.page.owner() {
            return Some(&mut *self.screen);
        }
        if owner == crate::ui::actions::OWNER {
            return Some(&mut self.flow);
        }
        let hidden = self.hidden.iter_mut();
        if let Some(h) = hidden.into_iter().find(|h| h.0.owner() == owner) {
            return Some(&mut *h.1);
        }
        let side = self.panel.as_mut().filter(|p| p.what.owner() == owner)?;
        Some(&mut *side.screen)
    }

    /// The screen that a widget ID or an action belongs to.
    fn holder(&mut self, id: u32) -> Option<&mut dyn Screen> {
        self.to(owner(id).unwrap_or(self.page.owner()))
    }

    /// The page or panel at a place. True when all has to be drawn again.
    fn send(&mut self, to: Spot, ev: &Event) -> bool {
        if to == Spot::Setup {
            let used = self.setup.as_mut().is_some_and(|s| s.on_event(ev));
            self.close_setup();
            return used;
        }
        match (to, &mut self.panel) {
            (Spot::Page, _) => self.screen.on_event(ev),
            (Spot::Panel, Some(side)) => {
                let bar = matches!(
                    ev,
                    Event::MouseDown { .. }
                        | Event::MouseMove { .. }
                        | Event::MouseUp { .. }
                        | Event::MouseLeave
                );
                let wheel = matches!(ev, Event::Wheel { .. });
                (bar && side.scroll.on_event(ev))
                    || side.screen.on_event(ev)
                    || (wheel && side.scroll.on_event(ev))
            }
            _ => false,
        }
    }

    /// To every screen there is. Only what is seen has to be drawn again.
    fn send_all(&mut self, ev: &Event) {
        self.dirty |= self.screen.on_event(ev);
        for (_, screen) in &mut self.hidden {
            screen.on_event(ev);
        }
        if let Some(side) = &mut self.panel {
            self.dirty |= side.screen.on_event(ev);
        }
        self.dirty |= self.send(Spot::Setup, ev);
    }

    /// Does what the screens have asked for.
    fn obey(&mut self) {
        // One command can cause another, but not without end.
        for _ in 0..8 {
            let mut all = self.flow.commands();
            all.extend(self.screen.commands());
            for (_, screen) in &mut self.hidden {
                all.extend(screen.commands());
            }
            if let Some(side) = &mut self.panel {
                all.extend(side.screen.commands());
            }
            if all.is_empty() {
                return;
            }
            self.dirty = true;
            for cmd in all {
                self.command_of_screen(cmd);
            }
        }
    }

    fn command_of_screen(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Go(page) => self.go(page),
            Cmd::Filter(page, app) => {
                self.go(page);
                if self.page == page {
                    self.screen.on_event(&Event::Filter(app));
                }
            }
            Cmd::Moment { t, measure } => {
                self.go(Page::Monitor);
                self.screen.on_event(&Event::Moment { t, measure });
            }
            Cmd::Open(what) => _ = self.open_panel(what),
            Cmd::Close => self.close_panel(true),
            Cmd::Menu(menu) => self.ui.open_menu(menu),
            Cmd::Ask(dialog) => self.ask_user(dialog),
            Cmd::AppMenu { app, owner, anchor } => {
                if let Some(menu) = self.flow.menu(app, owner, anchor) {
                    self.ui.open_menu(menu);
                }
            }
            Cmd::RowMenu { app, owner, anchor } => {
                if let Some(menu) = self.flow.row_menu(app, owner, anchor) {
                    self.ui.open_menu(menu);
                }
            }
            Cmd::ProcMenu {
                app,
                key,
                owner,
                anchor,
            } => {
                if let Some(menu) = self.flow.process_menu(app, key, owner, anchor) {
                    self.ui.open_menu(menu);
                }
            }
            Cmd::Act(app, verb) => self.flow.act(app, verb),
            Cmd::ActFor {
                key,
                app,
                verb,
                changed,
            } => self.flow.act_for(key, app, verb, changed),
            Cmd::Alert(key) => {
                self.go(Page::Notifications);
                if self.page == Page::Notifications {
                    self.screen.show_alert(key);
                }
            }
            Cmd::Find(about, name) => {
                self.go(Page::System);
                if self.page == Page::System {
                    self.screen.look_for(&about, &name);
                }
            }
        }
    }

    /// Shows another page. The panel closes and nothing has the focus.
    fn go(&mut self, page: Page) {
        if page == self.page {
            return;
        }
        let next = match self.hidden.iter().position(|h| h.0 == page) {
            Some(at) => self.hidden.swap_remove(at).1,
            None => match (self.make.page)(page, &self.shared) {
                Some(screen) => screen,
                None => return,
            },
        };
        self.mouse_cancel();
        self.leave_screen();
        self.close_panel(false);
        self.ui.close_menu();
        self.ui.focus = None;
        self.ui.hot = None;
        self.tell_focus(); // to the old page
        let old = replace(&mut self.screen, next);
        self.hidden.push((replace(&mut self.page, page), old));
        if page == Page::Notifications {
            self.strip = None;
        }
        self.dirty = true;
    }

    /// Tells of something new in Alerts. The keyboard stays where it is.
    fn tell(&mut self, notice: &Notice) {
        if matches!(notice, Notice::AiAsks(_)) {
            // A client is no flag, but the page looks again only when this changes.
            self.shared.flags_gen.fetch_add(1, Relaxed);
        }
        if self.page != Page::Notifications {
            self.strip = notifications::strip(notice);
        }
        self.dirty = true;
    }

    /// Makes Notifications before it is opened, as only it knows whether a client waits.
    fn count_notifications(&mut self) {
        let page = Page::Notifications;
        let made = self.page == page || self.hidden.iter().any(|h| h.0 == page);
        if made || !self.make.ready.contains(&page) || !ai_panel::is_on(&self.shared) {
            return;
        }
        let screen = (self.make.page)(page, &self.shared);
        self.hidden.extend(screen.map(|s| (page, s)));
    }

    /// Opens a panel, or shows something else in the one that is open. False when it is not built.
    fn open_panel(&mut self, what: Panel) -> bool {
        if self.panel.as_ref().is_none_or(|p| p.what != what) {
            let Some(screen) = (self.make.panel)(&what, &self.shared) else {
                return false;
            };
            self.leave_panel();
            let old = self.panel.take();
            if old.is_some() && self.in_panel() {
                self.ui.focus = None; // that widget is gone
            }
            // From outside, or from where the last one has got to on its way out.
            if old.is_none() {
                if self.leaving.take().is_none() {
                    // Only its shadow is outside, so the first frame shows it.
                    self.slide.set(SHADE / (panel_area(self.size).w + SHADE));
                }
                self.slide.go(1.0, motion::PANEL);
            }
            self.panel = Some(Side {
                what,
                screen,
                scroll: Scroll::default(),
                back: old.map_or(self.ui.focus, |p| p.back),
            });
            self.ui.hot = None;
        }
        if self.ui.keyboard {
            self.ui.focus = Some(PANEL_CLOSE);
        }
        self.dirty = true;
        true
    }

    /// `back` gives the focus to what opened the panel, unless something else has got it.
    fn close_panel(&mut self, back: bool) {
        self.leave_panel();
        let inside = self.in_panel();
        let Some(side) = self.panel.take() else {
            return;
        };
        if back && inside {
            self.ui.focus = side.back;
            self.restore = true;
        }
        self.leaving = Some(side);
        self.slide.go(0.0, motion::RETREAT);
        self.ui.hot = None;
        self.dirty = true;
    }

    fn owner_of_panel(&self) -> Option<u8> {
        self.panel.as_ref().map(|p| p.what.owner())
    }

    /// The panel gets no more of the mouse.
    fn leave_panel(&mut self) {
        self.drag = self.drag.filter(|d| *d != Spot::Panel);
        if self.over == Some(Spot::Panel) {
            self.leave_screen();
        }
    }

    /// Nothing has the focus, or something in the panel or its frame.
    fn in_panel(&self) -> bool {
        self.ui.focus.is_none_or(of_panel)
    }

    /// Shows a dialog, after those that are open.
    fn ask_user(&mut self, dialog: Dialog) {
        if self.dialogs.is_empty() {
            self.ui.close_menu();
            // The card would lie over the dialog. It was opened from Settings.
            let card = take(&mut self.about);
            self.before = if card { Some(COG) } else { self.ui.focus };
            self.checked = false;
            self.ui.focus = Some(dialog::BUTTON);
            self.ui.hot = None;
        }
        self.dialogs.push_back(dialog);
        self.dirty = true;
    }

    /// Closes the dialog with button `button` and tells who has asked.
    fn answer(&mut self, button: u8) {
        let Some(dialog) = self.dialogs.pop_front() else {
            return;
        };
        let checked = take(&mut self.checked);
        if self.dialogs.is_empty() {
            self.ui.focus = self.before.take();
            self.restore = true;
        } else {
            self.ui.focus = Some(dialog::BUTTON);
        }
        self.ui.hot = None;
        self.dirty = true;
        if let Some(screen) = self.to(dialog.owner) {
            screen.on_event(&Event::Answer {
                tag: dialog.tag,
                button,
                checked,
            });
        }
    }

    /// The number on the item of a page.
    fn badge(&self, page: Page) -> u32 {
        if page == self.page {
            return self.screen.badge();
        }
        match self.hidden.iter().find(|h| h.0 == page) {
            Some((_, screen)) => screen.badge(),
            // Counted without the page, so that it need not be made for that.
            None if page == Page::Events => events::unread(&self.shared),
            None if page == Page::Notifications => {
                let s = &self.shared;
                s.flags_waiting.load(Relaxed) + s.alerts_waiting.load(Relaxed)
            }
            None => 0,
        }
    }

    /// Posted, because Windows sends messages back while it carries these out.
    fn command(&self, command: u32) {
        // SAFETY: plain call.
        let _ = unsafe {
            PostMessageW(
                Some(self.hwnd),
                WM_SYSCOMMAND,
                WPARAM(command as usize),
                LPARAM(0),
            )
        };
    }

    fn zoomed(&self) -> bool {
        // SAFETY: plain call.
        unsafe { IsZoomed(self.hwnd) }.as_bool()
    }

    fn cog_items(&self) -> Vec<MenuItem> {
        let mut items = vec![MenuItem::note(t!("Theme"))];
        for (i, (_, name, mode)) in MODES.iter().enumerate() {
            items
                .push(MenuItem::new(lang::get(name), THEME + i as u32).checked(*mode == self.mode));
        }
        items.extend([MenuItem::separator(), MenuItem::note(t!("Accent"))]);
        let dark = self.theme.dark;
        let mode = if dark { Mode::Dark } else { Mode::Light };
        for (i, (_, name, accent)) in ACCENTS.iter().enumerate() {
            items.push(
                MenuItem::new(lang::get(name), ACCENT + i as u32)
                    .checked(*accent == self.accents[usize::from(dark)])
                    .swatch(theme::resolve(mode, *accent).accent),
            );
        }
        items.extend([
            MenuItem::separator(),
            MenuItem::note(self.history_size()),
            MenuItem::new(t!("About"), ABOUT),
            MenuItem::new(t!("Exit"), EXIT),
        ]);
        items
    }

    fn history_size(&self) -> String {
        let Some(dir) = &self.shared.data_dir else {
            return t!("History: off").into();
        };
        let size = |name: &str| std::fs::metadata(dir.join(name)).map_or(0, |m| m.len());
        let bytes = size("history.db") + size("history.db-wal");
        tf!("History: {size} MB", size = bytes.div_ceil(1 << 20))
    }

    // --- Input. Points are in DIPs. ---

    /// Tells the page and the panel about a changed focus.
    fn tell_focus(&mut self) {
        if self.told != self.ui.focus {
            self.told = self.ui.focus;
            let ev = Event::Focus(self.told);
            self.screen.on_event(&ev);
            if let Some(side) = &mut self.panel {
                side.screen.on_event(&ev);
            }
            self.send(Spot::Setup, &ev);
            self.reveal = self.ui.keyboard;
            self.dirty = true;
        }
    }

    /// Outline of the open panel in a window of `size` DIPs.
    fn panel_rect(&self, size: (f32, f32)) -> Option<Rect> {
        self.panel.as_ref().map(|_| panel_area(size))
    }

    /// What is at a point: the panel, the page, or neither.
    fn place(&self, x: f32, y: f32) -> Option<Spot> {
        let size = self.size;
        if self.setup.is_some() {
            return (y >= TITLE_H).then_some(Spot::Setup);
        }
        if self.panel_rect(size).is_some_and(|r| inside(r, x, y)) {
            Some(Spot::Panel)
        } else {
            inside(content(size), x, y).then_some(Spot::Page)
        }
    }

    /// Who gets the keys: the owner of the widget with the focus, or else the panel. A widget that
    /// the panel covers is not there any more, though it has the focus back when the panel goes.
    fn keys_to(&self) -> Spot {
        let on_page =
            |w: &Widget| owner(w.id).is_none_or(|o| Page::ALL.iter().any(|p| p.owner() == o));
        match self.panel {
            _ if self.setup.is_some() => Spot::Setup,
            Some(_) if !self.ui.focused().is_some_and(on_page) => Spot::Panel,
            _ => Spot::Page,
        }
    }

    fn mouse_move(&mut self, x: f32, y: f32) {
        // Windows also sends moves that are none; they must not undo what the keyboard did.
        if self.pointer == Some((x, y)) {
            return;
        }
        self.pointer = Some((x, y));
        let hot = self.ui.hit(x, y);
        if hot != self.ui.hot {
            self.ui.hot = hot;
            self.dirty = true;
        }
        if self.popup_open() {
            let row = hot.and_then(|id| self.ui.get(id));
            if self.ui.menu.is_some() && row.is_some_and(Widget::focusable) {
                self.ui.focus = hot;
                self.ui.keyboard = false;
            }
            return;
        }
        let place = self.drag.or_else(|| self.place(x, y));
        if place != self.over {
            self.leave_screen();
        }
        self.over = place;
        match place {
            Some(Spot::Page) => self.moved |= self.screen.on_event(&Event::MouseMove { x, y }),
            Some(place) => self.dirty |= self.send(place, &Event::MouseMove { x, y }),
            None => {}
        }
    }

    fn leave_screen(&mut self) {
        if let Some(place) = self.over.take() {
            self.dirty |= self.send(place, &Event::MouseLeave);
        }
    }

    fn mouse_leave(&mut self) {
        self.pointer = None;
        self.dirty |= self.ui.hot.take().is_some();
        if self.drag.is_none() {
            self.leave_screen();
        }
    }

    fn mouse_down(&mut self, x: f32, y: f32) {
        let hit = self.ui.hit(x, y);
        self.dirty |= take(&mut self.ui.keyboard) || hit.is_some();
        self.press = hit;
        if self.popup_open() {
            if !self.ui.in_front(x, y) {
                self.press = None;
                // A dialog wants an answer.
                if self.dialogs.is_empty() {
                    self.dismiss();
                }
            }
            return;
        }
        self.ui.focus = hit.filter(|id| self.ui.get(*id).is_some_and(Widget::focusable));
        self.tell_focus();
        if let Some(place) = self.place(x, y) {
            if self.over != Some(place) {
                self.leave_screen();
            }
            (self.drag, self.over) = (Some(place), Some(place));
            self.dirty |= self.send(place, &Event::MouseDown { x, y });
        }
    }

    fn mouse_up(&mut self, x: f32, y: f32) {
        if let Some(place) = self.drag.take() {
            self.dirty |= self.send(place, &Event::MouseUp { x, y });
        }
        if let Some(id) = self.press.take() {
            self.dirty = true;
            if self.ui.hit(x, y) == Some(id) {
                self.activate(id);
            }
        }
    }

    /// The mouse was taken away while a button was down.
    fn mouse_cancel(&mut self) {
        self.press = None;
        if let Some(place) = self.drag.take() {
            self.over = Some(place);
            self.leave_screen();
        }
    }

    /// Opens the menu of what is at the point, or with `None` of the widget with the focus. False
    /// when that is not for a screen.
    fn context(&mut self, at: Option<(f32, f32)>) -> bool {
        if self.popup_open() {
            let beside = at.is_some_and(|(x, y)| !self.ui.in_front(x, y));
            if beside && self.dialogs.is_empty() {
                self.dismiss();
            }
            return true;
        }
        let (id, place, x, y) = match at {
            Some((x, y)) => {
                let Some(place) = self.place(x, y) else {
                    return false;
                };
                let hit = self.ui.hit(x, y);
                self.dirty |= take(&mut self.ui.keyboard);
                self.ui.focus = hit.filter(|id| self.ui.get(*id).is_some_and(Widget::focusable));
                self.tell_focus();
                (hit.unwrap_or(0), place, x, y)
            }
            None => {
                let Some(w) = self.ui.focused() else {
                    return true;
                };
                (w.id, self.keys_to(), w.rect.x, w.rect.y + w.rect.h)
            }
        };
        self.dirty |= self.send(place, &Event::Context { id, x, y });
        true
    }

    fn key(&mut self, vk: u16, ctrl: bool, shift: bool, repeat: bool) {
        self.eat = true;
        let focused = self.ui.focused();
        match VIRTUAL_KEY(vk) {
            VK_TAB if !ctrl => {
                if shift {
                    self.ui.focus_prev();
                } else {
                    self.ui.focus_next();
                }
                self.dirty = true;
            }
            VK_ESCAPE if self.popup_open() => self.dismiss(),
            VK_RETURN | VK_SPACE if focused.is_some_and(|w| w.action != 0 && !is_edit(w)) => {
                if let (Some(id), false) = (self.ui.focus, repeat) {
                    self.ui.keyboard = true;
                    self.activate(id);
                }
            }
            VK_F if ctrl && self.ui.get(SEARCH_ID).is_some() => {
                self.ui.focus = Some(SEARCH_ID);
                self.ui.keyboard = true;
                self.dirty = true;
            }
            _ if self.popup_open() => self.dirty |= self.ui.arrow(vk),
            _ => {
                self.eat = false;
                let to = self.keys_to();
                let used = self.send(to, &Event::Key { vk, ctrl, shift });
                self.dirty |= used;
                if used {
                } else if VIRTUAL_KEY(vk) == VK_ESCAPE {
                    self.close_panel(true);
                } else if !ctrl && !shift && !self.ui.arrow(vk) {
                    let side = self.panel.as_mut().filter(|_| to == Spot::Panel);
                    self.dirty |= side.is_some_and(|p| p.scroll.key(vk));
                } else {
                    self.dirty = true;
                }
            }
        }
        self.tell_focus();
    }

    /// To both, as the focus can have moved since the key went down.
    fn key_up(&mut self, vk: u16) {
        for place in [Spot::Page, Spot::Panel] {
            self.dirty |= self.send(place, &Event::KeyUp { vk });
        }
    }

    /// One UTF-16 unit of typed text.
    fn char(&mut self, unit: u16) {
        let high = take(&mut self.high);
        let Some(c) = char::decode_utf16([high, unit]).last().and_then(|c| c.ok()) else {
            self.high = unit; // a first half; a second half alone decodes to nothing next time
            return;
        };
        let typing = self.ui.focused().filter(|w| is_edit(w)).map(|w| w.id);
        if let Some(id) = typing.filter(|_| !self.eat && !c.is_control()) {
            let ev = Event::Char(c);
            let used = match self.setup {
                Some(_) => self.send(Spot::Setup, &ev),
                None => self.holder(id).is_some_and(|s| s.on_event(&ev)),
            };
            self.dirty |= used;
        }
    }

    // --- Drawing ---

    fn dpi(&self) -> u32 {
        // SAFETY: plain call, 0 for a window that is gone.
        let dpi = || unsafe { GetDpiForWindow(self.hwnd) };
        match self.dpi_override.unwrap_or_else(dpi) {
            0 => 96,
            dpi => dpi,
        }
    }

    fn scale(&self) -> f32 {
        self.dpi() as f32 / 96.0
    }

    /// For a change by a move of the mouse alone: true when it is too early for another frame.
    /// Then one comes with the next move that is late enough, or, after the last one, by timer.
    fn hold(&mut self) -> bool {
        let early = self.drawn.is_some_and(|t| t.elapsed() < self.apart);
        if early && !self.held {
            // SAFETY: plain call. It fires once: see WM_TIMER.
            self.held = unsafe { SetTimer(Some(self.hwnd), FRAME_TIMER, 10, None) } != 0;
        }
        early && self.held
    }

    fn paint(&mut self) {
        self.drawn = Some(Instant::now());
        crate::measure::FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut client = RECT::default();
        // SAFETY: `client` outlives the call.
        let _ = unsafe { GetClientRect(self.hwnd, &mut client) };
        if client.right <= 0 || client.bottom <= 0 {
            (self.dirty, self.moved) = (false, false);
            return;
        }
        self.check_glass();
        let scale = self.scale();
        // Size and scale are taken here, so no message about them can be missed.
        let mut gfx = match self.gfx.take() {
            Some(mut g) => {
                g.resize(client.right as u32, client.bottom as u32);
                if g.scale() != scale {
                    g.set_dpi(96.0 * scale);
                }
                g
            }
            None => match match &self.ground {
                Some(ground) => Gfx::layered(self.hwnd, ground.layer, 96.0 * scale),
                None => Gfx::new(self.hwnd, 96.0 * scale),
            } {
                Ok(g) => g,
                Err(_) => {
                    // The next try gets the reserve.
                    steady::memory::free_reserve();
                    // The theme's color stays. After three tries it waits for new input, as below.
                    self.lost += 1;
                    (self.dirty, self.moved) = (self.lost < 3, false);
                    return;
                }
            },
        };
        let size = (client.right as f32 / scale, client.bottom as f32 / scale);
        let zoomed = self.zoomed();
        motion::set_on(!self.shared.steady.overloaded() && animations_allowed());
        let start = Instant::now();
        self.draw(&mut gfx, size, zoomed);
        if gfx.end() {
            // Built again on the next paint. A target that is lost at once waits for new input.
            self.lost += 1;
            self.dirty |= self.lost < 3;
            if self.lost == 3 && self.ground.take().is_some() {
                // The glass may be at fault: once more, without it.
                (self.clear, self.ground_failed) = (false, true);
                (self.lost, self.dirty) = (0, true);
            }
        } else {
            self.lost = 0;
            self.gfx = Some(gfx);
            self.ui.icons.load(&self.shared);
            // The next frame of a movement; none, and no timer, when all is at rest.
            if motion::moving() {
                super::pace::in_step(start.elapsed(), in_step);
                self.dirty = true;
            }
        }
        self.tell_focus();
    }

    /// Draws as much as needed. True when that was only the top layer of the screen.
    fn draw(&mut self, g: &mut Gfx, size: (f32, f32), zoomed: bool) -> bool {
        let all = take(&mut self.dirty);
        self.moved = false;
        motion::frame();
        let over = !all && self.frame_over(g, size);
        if !over {
            self.frame(g, size, zoomed);
        }
        over
    }

    /// Draws everything and rebuilds the widget list. `size` is in DIPs.
    fn frame(&mut self, g: &mut Gfx, size: (f32, f32), zoomed: bool) {
        self.size = size;
        let t = self.theme.clone();
        self.update_glass(g, size, zoomed, &t);
        g.begin(self.under(&t, self.clear));
        self.ui.down = self.press;
        let page = self.draw_page(g, size, zoomed, self.clear, &t);
        let r = content(size);
        let panel = self.panel_rect(size);
        if let Some(p) = panel {
            self.ui.cover(page, p);
        }
        let first = self.ui.widgets.len();
        let slide = self.slide.value();
        // How far right of its place the panel is drawn. Its widgets are where it will be.
        let aside = (1.0 - slide) * (panel_area(size).w + SHADE);
        if let Some(p) = panel {
            g.moved((aside, 0.0), 1.0);
            self.draw_panel(g, p, r, &t);
            g.moved((0.0, 0.0), 1.0);
        }
        self.draw_strip(g, beside(r, panel), &t);
        // The panel is part of the picture under the top layer, which stays beside it.
        g.keep(self.top_layer(beside(r, panel)).is_some());
        self.on_top = first..first;
        self.draw_top(g, beside(r, panel), &t);
        self.draw_leaving(g, size, slide, aside, &t);
        self.draw_setup(g, size, &t);
        let popup = self.draw_front(g, size, &t);
        if !popup {
            if take(&mut self.restore) && self.ui.focused().is_none() {
                let rows = self.ui.widgets.iter().filter(|w| w.role == Role::ListItem);
                let row = rows.filter(|w| w.focusable() && w.tab);
                let row = row.reduce(|a, b| if b.selected && !a.selected { b } else { a });
                self.ui.focus = row.map(|w| w.id);
            }
            let inside = self.ui.focus.is_some_and(of_panel);
            g.moved((if inside { aside } else { 0.0 }, 0.0), 1.0);
        }
        // With a menu or dialog it moves and appears as that does.
        self.draw_focus(g, size, &t);
        g.moved((0.0, 0.0), 1.0);
    }

    /// Over the lower edge of the page `r`, behind every menu and question.
    fn draw_strip(&mut self, g: &mut Gfx, r: Rect, t: &Theme) {
        let Some(strip) = &self.strip else { return };
        let (text, act) = (&strip.text, strip.act.map(|a| a.0));
        self.ui.strip.clone_from(text);
        let show_w = kit::button_width(g, t!("Show"));
        let act_w = act.map_or(0.0, |label| kit::button_width(g, label) + 8.0);
        let text_w = g.text_width(text, font(14, 500)).ceil() + 1.0;
        // Beside a panel in a small window there is no room for the words.
        let most = r.w - 32.0;
        let fixed = 16.0 + 28.0 + 12.0 + act_w + show_w + 8.0 + 28.0 + 10.0;
        let words = text_w.min(most - fixed);
        let (icon, words) = if words < 80.0 {
            (0.0, 0.0)
        } else {
            (28.0, words)
        };
        let w = (fixed - 28.0 + icon + words).min(most);
        let x = (r.x + (r.w - w) / 2.0).round();
        let at = rect(x, r.y + r.h - 16.0 - 48.0, w, 48.0);
        popup(g, at, 12.0, t);
        if words > 0.0 {
            g.icon("bell", rect(x + 16.0, at.y + 14.0, 20.0, 20.0), t.text);
        }
        let line = rect(x + 16.0 + icon, at.y, words, at.h);
        g.text(text, line, font(14, 500), t.text, Align::Left);
        // All of it, so that what lies under it cannot be hit.
        self.ui
            .add(Widget::new(STRIP, Role::Text, at, text.clone()));
        let close = rect(x + w - 38.0, at.y + 10.0, 28.0, 28.0);
        let show = rect(close.x - 8.0 - show_w, at.y + 10.0, show_w, 28.0);
        if let Some(label) = act {
            let at = rect(show.x - act_w, show.y, act_w - 8.0, 28.0);
            kit::button(g, &mut self.ui, STRIP_ACT, at, label, Look::Main, true, t);
        }
        kit::button(
            g,
            &mut self.ui,
            STRIP_SHOW,
            show,
            t!("Show"),
            Look::Plain,
            true,
            t,
        );
        if let Some(w) = self.ui.widgets.last_mut() {
            w.name = t!("Show in Alerts").into();
        }
        let icon = ("close", 14.0);
        kit::icon_button(g, &mut self.ui, STRIP_CLOSE, close, icon, t!("Close"), t);
    }

    /// The menu, card or dialog in front, or the last one on its way out. It grows out of what
    /// opened it while it appears. True when there is one that can be used: then `g` is left as
    /// that was drawn.
    fn draw_front(&mut self, g: &mut Gfx, size: (f32, f32), t: &Theme) -> bool {
        let now = if let Some(menu) = &self.ui.menu {
            Some(Front::Menu(menu.clone()))
        } else if self.about {
            Some(Front::About)
        } else {
            let dialog = self.dialogs.front().cloned();
            dialog.map(|d| Front::Dialog(d, self.checked))
        };
        let open = now.is_some();
        if let Some(now) = now {
            self.leave_screen();
            if !self.front.as_ref().is_some_and(|last| last.is(&now)) {
                self.pop.set(0.3); // to be seen in the first frame
            }
            if self.pop.target() != 1.0 {
                self.pop.go(1.0, motion::FEEDBACK);
            }
            self.front = Some(now);
        } else if self.front.is_some() && self.pop.target() != 0.0 {
            self.pop.go(0.0, motion::FEEDBACK);
        }
        let Some(front) = self.front.take() else {
            return false;
        };
        let part = self.pop.value();
        if !open && part <= 0.01 {
            self.pop.set(0.0);
            return false;
        }
        g.grown(front.source(size), 0.94 + 0.06 * part, part);
        // Over the panel, that is part of what shows through.
        g.frost(Some(usize::from(g.has_glass(1))));
        let mut draw = |ui: &mut Ui| match &front {
            Front::Menu(menu) => menu.draw(g, ui, size, t),
            Front::About => draw_about(g, ui, size, (&self.shared, self.update.as_ref()), t),
            Front::Dialog(dialog, checked) => dialog.draw(g, ui, size, *checked, t),
        };
        if open {
            draw(&mut self.ui);
        } else {
            self.ui.only_drawn(draw);
            g.moved((0.0, 0.0), 1.0);
        }
        g.frost(None);
        self.front = Some(front);
        open
    }

    /// The setup over everything but the title bar, whose buttons stay in use.
    fn draw_setup(&mut self, g: &mut Gfx, size: (f32, f32), t: &Theme) {
        let part = self.setup_in.value();
        let open = self.setup.is_some();
        if !open && part <= 0.01 {
            self.setup_out = None;
        }
        let Some(setup) = self.setup.as_mut().or(self.setup_out.as_mut()) else {
            return;
        };
        let below = rect(0.0, TITLE_H, size.0, (size.1 - TITLE_H).max(0.0));
        g.moved((0.0, 0.0), part);
        g.push_clip(below);
        g.dim();
        g.pop_clip();
        g.grown((size.0 / 2.0, size.1 / 2.0), 0.96 + 0.04 * part, part);
        g.frost(Some(0));
        if open {
            let title = |w: &Widget| [MIN, MAX, CLOSE].contains(&w.id);
            self.ui.widgets.retain(title);
            self.dirty |= setup.draw(g, &mut self.ui, below, t);
        } else {
            self.ui.only_drawn(|ui| _ = setup.draw(g, ui, below, t));
        }
        g.frost(None);
        g.moved((0.0, 0.0), 1.0);
    }

    /// The color a frame starts with.
    fn under(&self, t: &Theme, clear: bool) -> Color {
        match clear {
            true => Color(0),
            false => t.panel,
        }
    }

    /// The background and what lies under everything in front. Returns how many of the widgets
    /// are those of the title bar and the rail. With `clear` the desktop shows through.
    fn draw_page(
        &mut self,
        g: &mut Gfx,
        size: (f32, f32),
        zoomed: bool,
        clear: bool,
        t: &Theme,
    ) -> usize {
        let (w, h) = size;
        let r = content(size);
        // Title bar and rail are the ground. The page lies on it as a sheet with one round corner.
        let sheet = rect(r.x, r.y, r.w + 20.0, r.h + 20.0);
        let line = faded(t.text, if t.dark { 0.08 } else { 0.07 });
        if clear {
            let (top, bottom) = t.ground_tint();
            g.gradient_fill(&[(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)], top, bottom);
        }
        g.push_clip(r);
        if high_contrast_theme(t) {
            g.rrect(r, 0.0, Some(t.bg_bottom), None);
        } else if clear {
            let fill = t.sheet_tint();
            g.shaded(sheet, 10.0, (fill, fill), (line, line));
        } else {
            g.shaded(sheet, 10.0, (t.bg_top, t.bg_bottom), (line, line));
        }
        g.pop_clip();
        self.ui.begin();
        // In the order of the Tab key: title bar, rail, page.
        self.draw_title(g, w, zoomed, t);
        self.draw_rail(g, h, t);
        let page = self.ui.widgets.len();
        g.push_clip(r);
        self.screen.draw(g, &mut self.ui, r, t);
        g.pop_clip();
        page
    }

    /// Makes the blurred page when something comes in front of it, again after a second, and
    /// frees it when nothing is left in front.
    fn update_glass(&mut self, g: &mut Gfx, size: (f32, f32), zoomed: bool, t: &Theme) {
        let popup = self.popup_open() || self.front.is_some();
        let setup = self.setup.is_some() || self.setup_out.is_some();
        let top = self.screen.floats();
        let wanted = popup || top || setup || self.panel.is_some() || self.leaving.is_some();
        if !wanted || !t.glass {
            g.drop_glass(0);
            self.frosted = None;
            return;
        }
        let over_panel = popup && self.panel.is_some();
        if !over_panel {
            g.drop_glass(1);
        }
        let old = Duration::from_secs(1);
        let fresh = g.has_glass(0) && self.frosted.is_some_and(|at| at.elapsed() < old);
        if fresh && over_panel == g.has_glass(1) {
            return;
        }
        // What these frames do to numbers on their way must not be seen.
        let (eased, reveal) = (take(&mut self.ui.eased), take(&mut self.reveal));
        if !fresh {
            self.frosted = Some(Instant::now());
            g.snapshot(0, t.dark, |g| {
                g.begin(self.under(t, false));
                self.draw_page(g, size, zoomed, false, t);
            });
        }
        if let Some(p) = self.panel_rect(size).filter(|_| over_panel) {
            g.snapshot(1, t.dark, |g| {
                g.begin(self.under(t, false));
                self.draw_page(g, size, zoomed, false, t);
                self.draw_panel(g, p, content(size), t);
            });
        }
        (self.ui.eased, self.reveal) = (eased, reveal);
    }

    /// The closed panel on its way out. It takes no input: its widgets are thrown away.
    fn draw_leaving(&mut self, g: &mut Gfx, size: (f32, f32), slide: f32, aside: f32, t: &Theme) {
        if self.panel.is_some() || slide <= 0.0 {
            self.leaving = None;
            return;
        }
        self.panel = self.leaving.take();
        let (from, reveal) = (self.ui.widgets.len(), take(&mut self.reveal));
        g.moved((aside, 0.0), 1.0);
        self.draw_panel(g, panel_area(size), content(size), t);
        g.moved((0.0, 0.0), 1.0);
        self.ui.widgets.truncate(from);
        self.reveal = reveal;
        self.leaving = self.panel.take();
    }

    /// Draws the open panel into `p`, a part of the screen `r`.
    fn draw_panel(&mut self, g: &mut Gfx, p: Rect, r: Rect, t: &Theme) {
        let Some(side) = &mut self.panel else { return };
        g.push_clip(r);
        g.frost(Some(0));
        // Its right and lower edge are outside.
        popup(g, rect(p.x, p.y, p.w + SHADE, p.h + SHADE), 12.0, t);
        g.frost(None);
        g.pop_clip();
        let title = side.screen.title();
        let mid = p.y + HEAD_H / 2.0;
        let mut x = p.x + 16.0;
        let icon = rect(x, mid - 8.0, 16.0, 16.0);
        match &title.icon {
            TitleIcon::None => {}
            TitleIcon::Icon(name) => g.icon(name, rect(x - 1.0, mid - 10.0, 20.0, 20.0), t.text),
            TitleIcon::Back(id) => {
                let (at, icon) = (
                    rect(x - 5.0, mid - 14.0, 28.0, 28.0),
                    ("alt_arrow_left", 20.0),
                );
                kit::icon_button(g, &mut self.ui, *id, at, icon, t!("Back to Settings"), t);
            }
            TitleIcon::App { app, path } => self.ui.icons.draw(g, *app, path, icon, t),
        }
        if title.icon != TitleIcon::None {
            x += 30.0;
        }
        let close = rect(p.x + p.w - 48.0, mid - 16.0, 32.0, 32.0);
        let at = rect(x, p.y, (close.x - 8.0 - x).max(0.0), HEAD_H);
        g.text(&title.text, at, font(16, 700), t.text, Align::Left);
        let words = Widget::new(PANEL_TITLE, Role::Text, at, title.text);
        self.ui.add(words);
        kit::icon_button(
            g,
            &mut self.ui,
            PANEL_CLOSE,
            close,
            ("close", 18.0),
            t!("Close panel"),
            t,
        );
        let line = p.y + HEAD_H - 0.5;
        g.line((p.x, line), (p.x + p.w, line), rule(t), 1.0, false);

        let view = rect(
            p.x + 16.0,
            p.y + HEAD_H,
            (p.w - 32.0).max(0.0),
            (p.h - HEAD_H).max(0.0),
        );
        if let Some(y) = side.screen.scroll(side.scroll.y) {
            side.scroll.y = y;
        }
        let y = side.scroll.y;
        let from = self.ui.widgets.len();
        g.push_clip(rect(p.x + 1.0, view.y, p.w - 1.0, view.h));
        let all = rect(view.x, view.y - y, view.w, view.h);
        side.screen.draw(g, &mut self.ui, all, t);
        g.pop_clip();
        if let Some(y) = side.screen.scroll(y) {
            side.scroll.y = y;
        }
        side.scroll.set(view, side.screen.height());
        if take(&mut self.reveal) {
            let body = self.ui.widgets[from..].iter();
            let focus = self.ui.focus;
            if let Some(w) = body.into_iter().find(|w| Some(w.id) == focus) {
                let top = w.rect.y - all.y;
                side.scroll.reveal(top - 8.0, top + w.rect.h + 8.0);
                side.scroll.set(view, side.screen.height());
            }
        }
        self.ui.cut(from, view);
        side.scroll.draw(g, &mut self.ui, PANEL_BAR, t);
        // It was drawn at another place than it has now.
        self.dirty |= side.scroll.y != y;
    }

    /// Draws the top layer of the page into `r`, and its widgets in place of the last ones.
    fn draw_top(&mut self, g: &mut Gfx, r: Rect, t: &Theme) {
        // The widgets change places with the drawing: the others stay as they are.
        let after = self.ui.widgets.split_off(self.on_top.end);
        self.ui.widgets.truncate(self.on_top.start);
        g.push_clip(r);
        g.frost(Some(0));
        self.screen.draw_over(g, &mut self.ui, r, t);
        g.frost(None);
        g.pop_clip();
        let panel = rect(r.x + r.w, r.y, f32::MAX, r.h);
        self.ui.cover(self.on_top.start, panel);
        self.on_top.end = self.ui.widgets.len();
        self.ui.widgets.extend(after);
    }

    /// Draws only what the screen has on top, over the picture kept by the last `frame`. False,
    /// with nothing drawn, when that is not enough.
    ///
    /// The picture is kept only while the screen has something there that moves. It is not used
    /// when `dirty` is set, a menu or card is open, the screen does not say `over`, or `Gfx` has
    /// let it go, which it does for a new size or scale.
    fn frame_over(&mut self, g: &mut Gfx, size: (f32, f32)) -> bool {
        let r = beside(content(size), self.panel_rect(size));
        if self.top_layer(r).is_none() || !g.begin_over() {
            return false;
        }
        let t = self.theme.clone();
        self.draw_top(g, r, &t);
        self.draw_focus(g, size, &t);
        true
    }

    /// `Screen::over` for the screen in `r`, unless a menu or card lies over it.
    fn top_layer(&self, r: Rect) -> Option<Rect> {
        self.screen
            .over(r)
            .filter(|_| !self.popup_open() && self.setup.is_none() && self.setup_out.is_none())
    }

    fn draw_focus(&self, g: &mut Gfx, size: (f32, f32), t: &Theme) {
        if self.ui.keyboard && self.active {
            if let Some(w) = self.ui.focused().filter(|w| w.rect.h > 0.0) {
                focus_ring(g, w, size, t);
            }
        }
    }

    fn draw_title(&mut self, g: &mut Gfx, w: f32, zoomed: bool, t: &Theme) {
        // Above the middle of the rail.
        let logo = rect(25.0, 13.0, 18.0, 18.0);
        g.rrect(logo, 5.0, Some(t.accent), None);
        g.icon("pulse", rect(27.0, 15.0, 14.0, 14.0), t.on_accent);
        let name = rect(RAIL_W, 10.0, 160.0, 24.0);
        g.text("Task Control", name, font(14, 700), t.text, Align::Left);

        let scale = g.scale();
        let names = [
            t!("Minimize"),
            if zoomed {
                t!("Restore")
            } else {
                t!("Maximize")
            },
            t!("Close"),
        ];
        for (i, r) in title_buttons(w).into_iter().enumerate() {
            let id = MIN + i as u32;
            let mut color = t.text;
            let heat = self.ui.heat(id);
            if heat > 0.0 && id == CLOSE && !high_contrast_theme(t) {
                let red = kit::mix(Color(0xFFC4_2B1C), Color(0xFFA0_2015), heat - 1.0);
                g.rrect(r, 0.0, Some(faded(red, heat)), None);
                color = kit::mix(t.text, Color(0xFFFF_FFFF), heat.min(1.0));
            } else if let Some(fill) = kit::lit(&self.ui, id, t) {
                g.rrect(r, 0.0, Some(fill), edge(t));
            }
            let mid = (r.x + r.w / 2.0, r.y + r.h / 2.0);
            title_glyph(g, id, mid, zoomed, scale, color);
            self.ui.add(Widget {
                action: id,
                ..Widget::new(id, Role::Button, r, names[i])
            });
        }
    }

    /// Where the item of a page is in the rail: from the top, or above Run and Settings.
    fn rail_y(&self, page: Page, h: f32) -> f32 {
        if page == Page::Notifications {
            return h - 8.0 - RAIL_ITEM.0 - 2.0 * RAIL_ITEM.1;
        }
        let i = self.make.ready.iter().position(|p| *p == page);
        TITLE_H + 8.0 + i.unwrap_or(0) as f32 * RAIL_ITEM.1
    }

    /// The main pages from the top; Alerts, Run and Settings at the bottom. `h` is the height of
    /// the window.
    fn draw_rail(&mut self, g: &mut Gfx, h: f32, t: &Theme) {
        if high_contrast_theme(t) {
            g.line((RAIL_W, TITLE_H), (RAIL_W, h), t.text, 1.0, false);
        }
        self.badges = Page::ALL.map(|p| self.badge(p));
        let panel = self.owner_of_panel();
        let menu = self.ui.menu.as_ref().is_some_and(|m| m.owner == COG);
        // The mark of the chosen page glides to it.
        if self.make.ready.contains(&self.page) {
            let y = self.rail_y(self.page, h);
            let from = self.mark_of.replace(self.page);
            if self.mark.target() != y {
                match from {
                    Some(from) if from != self.page => self.mark.go(y, motion::FOLLOW),
                    _ => self.mark.set(y), // it is new, or the window has another height
                }
            }
            let at = rect(
                RAIL_EDGE,
                self.mark.value(),
                RAIL_W - 2.0 * RAIL_EDGE,
                RAIL_ITEM.0,
            );
            g.rrect(at, 10.0, Some(t.nav_pill), edge(t));
        }
        let pages = self.make.ready.iter();
        let mut items: Vec<_> = pages
            .map(|p| {
                let y = self.rail_y(*p, h);
                (Some(*p), NAV + *p as u32, p.icon(), p.name(), y)
            })
            .collect();
        let y = h - 8.0 - RAIL_ITEM.0;
        items.push((None, RUN, "play", t!("Run"), y - RAIL_ITEM.1));
        items.push((None, COG, "settings", t!("Settings"), y));
        for (page, id, icon, name, y) in items {
            let open = panel == Some(below(id).owner()) || menu && id == COG;
            let on = page.map_or(open, |p| p == self.page);
            let r = rect(RAIL_EDGE, y, RAIL_W - 2.0 * RAIL_EDGE, RAIL_ITEM.0);
            if on && page.is_none() {
                g.rrect(r, 10.0, Some(t.nav_pill), edge(t));
            }
            if let Some(fill) = kit::lit(&self.ui, id, t).filter(|_| !on) {
                g.rrect(r, 10.0, Some(fill), edge(t));
            }
            let at = rect(RAIL_W / 2.0 - 10.0, y + 8.0, 20.0, 20.0);
            g.icon(icon, at, t.text);
            let label = rect(0.0, y + 30.0, RAIL_W, 16.0);
            let (weight, ink) = if on {
                (500, t.text)
            } else {
                let ink = self.ui.heat(id).min(1.0);
                (400, kit::mix(t.text_secondary, t.text, ink))
            };
            let fits = g.text_width(name, font(11, weight)).ceil() <= RAIL_W - 2.0;
            let look = font(if fits { 11 } else { 10 }, weight);
            g.text(name, label, look, ink, Align::Center);
            // The number of a page; Settings has only a dot.
            let new = id == COG && self.update.as_ref().is_some_and(Shown::is_new);
            if new {
                let dot = rect(at.x + 13.0, at.y - 3.0, 10.0, 10.0);
                g.rrect(dot, 5.0, Some(t.event_badge), Some((t.panel, 1.5)));
            }
            let name = match new {
                true => t!("Settings, a new version is ready"),
                false => name,
            };
            let badge = page.map_or(0, |p| self.badges[p as usize]);
            if badge > 0 {
                let text = match badge {
                    100.. => "99+".into(),
                    n => n.to_string(),
                };
                let wide = (g.text_width(&text, font(10, 700)).ceil() + 8.0).max(15.0);
                let at = rect(at.x + 11.0, at.y - 5.0, wide, 15.0);
                g.rrect(at, 7.5, Some(t.event_badge), Some((t.panel, 1.5)));
                g.text(&text, at, font(10, 700), t.on_badge, Align::Center);
            }
            self.ui.add(Widget {
                action: id,
                selected: page.is_some() && on,
                expanded: page.is_none().then_some(false),
                value: match badge {
                    0 => String::new(),
                    n => tf!("{n} new", n = n),
                },
                ..Widget::new(id, page.map_or(Role::Button, |_| Role::Tab), r, name)
            });
        }
    }

    // --- Messages ---

    /// `None` leaves the message to Windows.
    fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        const DONE: Option<LRESULT> = Some(LRESULT(0));
        let scale = self.scale();
        let point = |p: POINT| (p.x as f32 / scale, p.y as f32 / scale);
        let max_button = wp.0 == HTMAXBUTTON as usize;
        match msg {
            WM_MOUSEMOVE => {
                self.track(TME_LEAVE);
                let (x, y) = point(point_of(lp));
                self.mouse_move(x, y);
                DONE
            }
            // The maximize button is not part of the client area, for the snap layouts. Its
            // messages go the same way as the others; Windows still gets the moves.
            WM_NCMOUSEMOVE if max_button => {
                self.track(TME_LEAVE | TME_NONCLIENT);
                let (x, y) = point(self.to_client(lp));
                self.mouse_move(x, y);
                None
            }
            WM_NCMOUSEMOVE | WM_MOUSELEAVE | WM_NCMOUSELEAVE => {
                self.mouse_leave();
                None
            }
            WM_LBUTTONDOWN => {
                // Moves go to this window until the button is released.
                // SAFETY: plain call.
                unsafe { SetCapture(self.hwnd) };
                let (x, y) = point(point_of(lp));
                self.mouse_down(x, y);
                DONE
            }
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if max_button => {
                // SAFETY: plain call.
                unsafe { SetCapture(self.hwnd) };
                let (x, y) = point(self.to_client(lp));
                self.mouse_down(x, y);
                DONE
            }
            WM_NCLBUTTONDOWN | WM_NCRBUTTONDOWN => {
                if self.dialogs.is_empty() {
                    self.dismiss();
                }
                None
            }
            // Also sent for the menu key and for Shift+F10, by Windows and with no point.
            WM_CONTEXTMENU => {
                let at = (lp.0 != -1).then(|| point(self.to_client(lp)));
                self.context(at).then_some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                // Its WM_CAPTURECHANGED comes at once and is not for us: see `wndproc`.
                // SAFETY: plain call.
                let _ = unsafe { ReleaseCapture() };
                let (x, y) = point(point_of(lp));
                self.mouse_up(x, y);
                DONE
            }
            WM_CAPTURECHANGED => {
                self.mouse_cancel();
                None
            }
            WM_MOUSEWHEEL => {
                let (x, y) = point(self.to_client(lp));
                if let Some(place) = self.place(x, y).filter(|_| !self.popup_open()) {
                    let delta = f32::from((wp.0 >> 16) as i16) / WHEEL_DELTA as f32;
                    self.dirty |= self.send(place, &Event::Wheel { x, y, delta });
                }
                DONE
            }
            WM_SETCURSOR if lp.0 as u16 == HTCLIENT as u16 => {
                let hot = self.ui.hot.and_then(|id| self.ui.get(id));
                if !hot.is_some_and(is_edit) {
                    return None;
                }
                // SAFETY: a cursor of the system, which is not to be freed.
                unsafe { SetCursor(LoadCursorW(None, IDC_IBEAM).ok()) };
                Some(LRESULT(1))
            }
            WM_KEYDOWN => {
                // SAFETY: plain calls.
                let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(i32::from(k.0)) } < 0;
                // Ctrl with Alt is AltGr, which types characters.
                let ctrl = down(VK_CONTROL) && !down(VK_MENU);
                self.key(wp.0 as u16, ctrl, down(VK_SHIFT), lp.0 >> 30 & 1 != 0);
                DONE
            }
            WM_KEYUP => {
                self.key_up(wp.0 as u16);
                // Windows makes a WM_CONTEXTMENU of this one.
                (wp.0 != usize::from(VK_APPS.0)).then_some(LRESULT(0))
            }
            WM_CHAR => {
                self.char(wp.0 as u16);
                DONE
            }
            // Alt alone would wait for a key of a menu bar there is none of. Alt+Space goes on.
            WM_SYSCOMMAND if wp.0 as u32 & 0xFFF0 == SC_KEYMENU && lp.0 == 0 => DONE,
            WM_SETFOCUS => {
                self.active = true;
                self.dirty = true;
                None
            }
            WM_KILLFOCUS => {
                self.active = false;
                self.dirty = true;
                if self.ui.menu.is_some() {
                    self.dismiss();
                }
                // Its release goes to another window.
                self.key_up(VK_CONTROL.0);
                None
            }
            WM_SIZE => {
                if wp.0 == SIZE_MINIMIZED as usize {
                    if let Some(gfx) = &mut self.gfx {
                        gfx.rest();
                    }
                } else {
                    self.dirty = true;
                    if let Some(gfx) = &mut self.gfx {
                        gfx.forget();
                    }
                    if self.ui.menu.is_some() {
                        self.dismiss();
                    }
                }
                DONE
            }
            WM_DISPLAYCHANGE => {
                self.gfx = None;
                self.dirty = true;
                None
            }
            // The compositor has started again, after a crash or a reset of the graphics driver.
            // What it had of ours is gone.
            WM_DWMCOMPOSITIONCHANGED => {
                (self.gfx, self.ground) = (None, None);
                (self.clear, self.ground_failed) = (false, false);
                self.looked = None;
                self.dirty = true;
                None
            }
            WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED => {
                self.retheme();
                self.looked = None;
                self.dirty = true;
                None
            }
            WM_TIMER if wp.0 == RETRY_TIMER => {
                // SAFETY: plain call.
                let _ = unsafe { KillTimer(Some(self.hwnd), RETRY_TIMER) };
                let keys = take(&mut self.failed);
                self.ask(keys);
                DONE
            }
            WM_TIMER if wp.0 == FRAME_TIMER => {
                // SAFETY: plain call.
                let _ = unsafe { KillTimer(Some(self.hwnd), FRAME_TIMER) };
                self.held = false;
                DONE
            }
            WM_TICK => {
                self.count_notifications();
                self.send_all(&Event::Tick);
                // It answers again, or was decided elsewhere: the strip would ask in vain.
                let alert = |s: &notifications::Strip| matches!(s.key, Some(Key::Alert(_)));
                if self.strip.as_ref().is_some_and(alert)
                    && self.shared.alerts_waiting.load(Relaxed) == 0
                {
                    self.strip = None;
                    self.dirty = true;
                }
                self.dirty |= self.badges != Page::ALL.map(|p| self.badge(p));
                if let Some(gfx) = &mut self.gfx {
                    gfx.tick();
                }
                DONE
            }
            WM_SETTINGS => {
                // The history file is open, or the PC is overloaded or no longer.
                let keys = take(&mut self.failed);
                self.ask(keys);
                self.greet();
                self.read_update();
                self.looked = None;
                self.send(Spot::Panel, &Event::QueryDone); // Settings shows more than it stores
                self.dirty = true;
                DONE
            }
            WM_WIDGET => {
                let id = wp.0 as u32;
                if lp.0 == 0 {
                    self.activate(id);
                } else if self.ui.get(id).is_some_and(Widget::focusable) {
                    self.ui.focus = Some(id);
                    self.ui.keyboard = true;
                    self.dirty = true;
                }
                DONE
            }
            _ => None,
        }
    }

    /// Asks Windows to say when the pointer leaves.
    fn track(&self, flags: TRACKMOUSEEVENT_FLAGS) {
        if self.pointer.is_some() {
            return;
        }
        let mut event = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: flags,
            hwndTrack: self.hwnd,
            dwHoverTime: 0,
        };
        // SAFETY: `event` outlives the call.
        let _ = unsafe { TrackMouseEvent(&mut event) };
    }

    fn to_client(&self, lp: LPARAM) -> POINT {
        let mut p = point_of(lp);
        // SAFETY: `p` outlives the call.
        let _ = unsafe { ScreenToClient(self.hwnd, &mut p) };
        p
    }
}

/// The About card.
fn draw_about(
    g: &mut Gfx,
    ui: &mut Ui,
    (w, h): (f32, f32),
    (shared, update): (&Shared, Option<&Shown>),
    t: &Theme,
) {
    // Credits and licences stay as their owners word them.
    const LINES: [(&str, bool); 11] = [
        (n!("Icons"), true),
        ("Solar by 480 Design, CC BY 4.0, recolored", false), // lang: no
        ("https://creativecommons.org/licenses/by/4.0/", false),
        (n!("Font"), true),
        ("Roboto, SIL Open Font License 1.1", false), // lang: no
        ("Copyright 2011 The Roboto Project Authors", false), // lang: no
        (n!("Database"), true),
        ("SQLite, public domain", false), // lang: no
        (n!("Motion and glass"), true),
        ("Parts of Smooth, MIT License", false), // lang: no
        ("Copyright (c) 2026 Smooth contributors", false), // lang: no
    ];
    g.dim();
    let cw = 400.0f32.min(w - 16.0);
    let small = font(12, 400);
    let news = update.map(|shown| (shown, settings::in_short(shared, shown)));
    let said_h = news.as_ref().map_or(0.0, |(_, (said, _))| {
        let high = g.paragraph(said, (0.0, 0.0), cw - 48.0, small, None);
        high.max(32.0) + 8.0 // two lines, so that the card seldom changes under the pointer
    });
    let ch = (458.0 + said_h).min(h - 16.0);
    let card = rect(((w - cw) / 2.0).round(), ((h - ch) / 2.0).round(), cw, ch);
    ui.begin_modal(card);
    popup(g, card, 12.0, t);
    let (x, wide) = (card.x + 24.0, cw - 48.0);
    g.rrect(
        rect(x, card.y + 22.0, 28.0, 28.0),
        8.0,
        Some(t.accent),
        None,
    );
    g.icon(
        "pulse",
        rect(x + 4.0, card.y + 26.0, 20.0, 20.0),
        t.on_accent,
    );
    let title = rect(x + 40.0, card.y + 24.0, wide - 80.0, 24.0);
    g.text("Task Control", title, font(14, 700), t.text, Align::Left);
    ui.add(Widget::new(CARD, Role::Text, title, "Task Control"));
    let mut y = card.y + 62.0;
    let version = tf!("Version {version}", version = env!("CARGO_PKG_VERSION"));
    let lines = LINES.map(|(line, head)| (if head { lang::get(line) } else { line }, head));
    let lines = std::iter::once((version.as_str(), false)).chain(lines);
    for (i, (line, head)) in lines.enumerate() {
        y += if head { 12.0 } else { 0.0 };
        let r = rect(x, y, wide, 22.0);
        let (f, color) = if head {
            (font(13, 700), t.text)
        } else {
            (font(13, 400), t.text_secondary)
        };
        g.text(line, r, f, color, Align::Left);
        let id = CARD + 1 + i as u32;
        ui.add(Widget::new(id, Role::Text, r, line));
        y += 22.0;
        if let Some((shown, (said, more))) = news.as_ref().filter(|_| i == 0) {
            let at = rect(x, y + 6.0, wide, said_h - 8.0);
            g.paragraph(said, (at.x, at.y), at.w, small, Some(t.text_secondary));
            ui.add(Widget::new(UPDATE_TEXT, Role::Text, at, said.as_str()));
            if **shown != Shown::NotInstalled {
                let label = if *more { t!("Show") } else { t!("Check now") };
                let bw = kit::button_width(g, label);
                let at = rect(x + wide - bw, r.y - 3.0, bw, 28.0);
                let can = **shown != Shown::Looking;
                kit::button(g, ui, CHECK, at, label, Look::Plain, can, t);
                if let Some(w) = ui.widgets.last_mut().filter(|_| *more) {
                    w.action = UPDATE;
                }
            }
            y += said_h;
        }
    }
    let text = t!("Run the setup again");
    let at = rect(x, y + 16.0, kit::button_width(g, text), 32.0);
    kit::button(g, ui, SETUP, at, text, Look::Plain, true, t);
    let close = rect(card.x + cw - 48.0, card.y + 20.0, 32.0, 32.0);
    kit::icon_button(g, ui, DISMISS, close, ("close", 16.0), t!("Close"), t);
}

/// Owner number of the window's own requests.
const OWN: u8 = 0x80;
/// Owner number of those of the controller, which takes the answers itself.
const CONTROLLER: u8 = 0xFF;

/// The panel of an item at the bottom of the rail.
fn below(id: u32) -> Panel {
    match id {
        RUN => Panel::Run,
        _ => Panel::Settings,
    }
}

/// True for a widget of a panel or of its frame.
fn of_panel(id: u32) -> bool {
    matches!(owner(id), Some(4..=7 | 9..=11 | 13))
}

/// The part of the screen `r` that the panel leaves free.
fn beside(r: Rect, panel: Option<Rect>) -> Rect {
    Rect {
        w: panel.map_or(r.w, |p| p.x - r.x),
        ..r
    }
}

impl Color {
    /// From Windows' 0x00BBGGRR.
    fn from_ref(c: u32) -> Color {
        let [r, g, b, _] = c.to_le_bytes();
        Color(u32::from_be_bytes([0xFF, r, g, b]))
    }

    /// The same without alpha as Windows' 0x00BBGGRR.
    fn to_ref(self) -> COLORREF {
        let [_, r, g, b] = self.0.to_be_bytes();
        COLORREF(u32::from_le_bytes([r, g, b, 0]))
    }
}

fn is_edit(w: &Widget) -> bool {
    w.role == Role::Edit
}

/// Client coordinates, or screen coordinates, packed in a mouse message.
fn point_of(lp: LPARAM) -> POINT {
    POINT {
        x: i32::from(lp.0 as i16),
        y: i32::from((lp.0 >> 16) as i16),
    }
}

/// Area of the screen in a window of `size` DIPs.
fn content((w, h): (f32, f32)) -> Rect {
    rect(
        RAIL_W,
        TITLE_H,
        (w - RAIL_W).max(0.0),
        (h - TITLE_H).max(0.0),
    )
}

/// Where an open panel is, in a window of `size` DIPs.
fn panel_area(size: (f32, f32)) -> Rect {
    let r = content(size);
    let w = (r.w - 140.0).clamp(0.0, 500.0);
    rect(r.x + r.w - w, r.y, w, r.h)
}

/// Windows' animations are on, and this is not a remote session.
fn animations_allowed() -> bool {
    let mut on = BOOL(0);
    let none = SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0);
    let out = Some(std::ptr::from_mut(&mut on).cast());
    // SAFETY: plain calls; `on` is the BOOL this action fills.
    unsafe {
        SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, out, none).is_ok()
            && on.as_bool()
            && GetSystemMetrics(SM_REMOTESESSION) == 0
    }
}

/// Nine tenths of the time between two refreshes of the screen: a mouse is not in step with it, and
/// with all of the time every other refresh would get no frame.
fn refresh(hwnd: HWND) -> Duration {
    // SAFETY: plain GDI calls; the DC is given back.
    let rate = unsafe {
        let hdc = GetDC(Some(hwnd).filter(|h| !h.is_invalid()));
        let rate = GetDeviceCaps(Some(hdc), VREFRESH);
        ReleaseDC(Some(hwnd).filter(|h| !h.is_invalid()), hdc);
        rate
    };
    // 0 and 1 stand for "as the hardware does it". From 108 on it makes 120 frames a second.
    let rate = if rate > 1 { rate.clamp(30, 108) } else { 60 };
    Duration::from_secs(1) * 9 / 10 / rate as u32
}

/// Waits for the screen's next refresh, or for the second one when drawing took more than half
/// the time between two.
fn in_step(drawing: Duration) {
    let mut info = DWM_TIMING_INFO {
        cbSize: size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` outlives the call.
    let known = unsafe { DwmGetCompositionTimingInfo(HWND::default(), &mut info) }.is_ok();
    let rate = info.rateRefresh;
    let (num, den) = (rate.uiNumerator, rate.uiDenominator);
    let period = match known && num > 0 && den > 0 {
        true => Duration::from_secs_f64(f64::from(den) / f64::from(num)),
        false => Duration::from_secs(1) / 60,
    };
    for _ in 0..1 + u8::from(drawing > period / 2) {
        // SAFETY: plain call.
        if unsafe { DwmFlush() }.is_err() {
            std::thread::sleep(period);
        }
    }
}

/// Minimize, maximize and close, in a window `w` DIPs wide.
fn title_buttons(w: f32) -> [Rect; 3] {
    [3.0, 2.0, 1.0].map(|n| rect(w - n * BUTTON_W, 0.0, BUTTON_W, TITLE_H))
}

/// Minimize, maximize, restore and close signs in thin lines that fall on whole pixels.
fn title_glyph(g: &mut Gfx, id: u32, mid: (f32, f32), zoomed: bool, scale: f32, color: Color) {
    let width = scale.round().max(1.0);
    // Lines an odd number of pixels wide are centered in a pixel, others between two.
    let half = (width % 2.0) / 2.0;
    let snap = |v: f32| ((v * scale).floor() + half) / scale;
    let at = |dx: f32, dy: f32| (snap(mid.0 + dx), snap(mid.1 + dy));
    let width = width / scale;
    let square = |g: &mut Gfx, a: (f32, f32), b: (f32, f32)| {
        let r = rect(a.0, a.1, b.0 - a.0, b.1 - a.1);
        g.rrect(r, 0.5, None, Some((color, width)));
    };
    match id {
        MIN => g.line(at(-6.0, 0.0), at(6.0, 0.0), color, width, false),
        MAX if zoomed => {
            square(g, at(-6.0, -3.0), at(3.0, 6.0));
            let back = [at(-3.0, -3.0), at(-3.0, -6.0), at(6.0, -6.0), at(6.0, 3.0)];
            g.polyline(&back, color, width);
            g.line(at(6.0, 3.0), at(3.0, 3.0), color, width, false);
        }
        MAX => square(g, at(-6.0, -6.0), at(6.0, 6.0)),
        _ => {
            let width = width * 1.2;
            g.line(at(-5.0, -5.0), at(5.0, 5.0), color, width, false);
            g.line(at(-5.0, 5.0), at(5.0, -5.0), color, width, false);
        }
    }
}

/// 2 px outline around the focused widget, kept inside the window. In a row of a menu or a list
/// it goes inside, or it would lie on the rows beside it.
pub(super) fn focus_ring(g: &mut Gfx, w: &Widget, win: (f32, f32), t: &Theme) {
    let row = w.role == Role::MenuItem;
    let out = match w.role {
        Role::MenuItem => -3.0,
        Role::ListItem => -1.0,
        // Its corners are not round, so the outline keeps away from them.
        Role::Switch => 4.0,
        _ => 2.0,
    };
    let (x0, y0) = ((w.rect.x - out).max(2.0), (w.rect.y - out).max(2.0));
    let x1 = (w.rect.x + w.rect.w + out).min(win.0 - 2.0);
    let y1 = (w.rect.y + w.rect.h + out).min(win.1 - 2.0);
    let r = rect(x0, y0, x1 - x0, y1 - y0);
    let radius = if row {
        4.0
    } else if w.role == Role::ListItem {
        6.0
    } else if w.role == Role::Tab {
        10.0
    } else if r.h <= 40.0 && w.role != Role::Switch {
        r.h / 2.0
    } else {
        8.0
    };
    // On the filled row of high contrast mode only the text color of that fill is visible.
    let color = if row && high_contrast_theme(t) {
        t.on_accent
    } else {
        t.focus
    };
    g.rrect(r, radius, None, Some((color, 2.0)));
}

fn high_contrast() -> bool {
    let mut hc = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: `hc` is the struct this action fills, and says its own size.
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            hc.cbSize,
            Some((&raw mut hc).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    read.is_ok() && hc.dwFlags.contains(HCF_HIGHCONTRASTON)
}

/// Puts the user's high contrast colors in place of ours: one background and one text color
/// everywhere, and the selection colors for the accent and the focus mark.
pub(super) fn contrast_theme(t: &mut Theme, sys: impl Fn(SYS_COLOR_INDEX) -> Color) {
    let (back, text) = (sys(COLOR_WINDOW), sys(COLOR_WINDOWTEXT));
    let (mark, on_mark) = (sys(COLOR_HIGHLIGHT), sys(COLOR_HIGHLIGHTTEXT));
    for c in [
        &mut t.bg_top,
        &mut t.bg_bottom,
        &mut t.nav,
        &mut t.nav_pill,
        &mut t.tab_idle,
        &mut t.period_button,
        &mut t.menu_button,
        &mut t.value_pill,
        &mut t.search,
        &mut t.panel,
        &mut t.card,
        &mut t.tile,
        &mut t.action_button,
        &mut t.action_button_disabled,
        &mut t.tooltip,
        &mut t.unread_row,
        &mut t.unsigned,
    ] {
        *c = back;
    }
    for c in [
        &mut t.text,
        &mut t.text_secondary,
        &mut t.on_tooltip,
        &mut t.on_unsigned,
        &mut t.switch_off,
        &mut t.focus,
    ] {
        *c = text;
    }
    for c in [
        &mut t.accent,
        &mut t.event_badge,
        &mut t.new_badge,
        &mut t.return_live,
        &mut t.clear_all,
        &mut t.switch_on,
    ] {
        *c = mark;
    }
    for c in [
        &mut t.on_accent,
        &mut t.on_badge,
        &mut t.on_return_live,
        &mut t.on_clear_all,
    ] {
        *c = on_mark;
    }
}

/// Width of the border that a window is resized by, in pixels. At the left, right and bottom it
/// lies outside of what is visible; at the top it is the edge of the title bar.
fn frame_px(dpi: u32) -> i32 {
    // SAFETY: plain calls.
    unsafe {
        GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
    }
}

/// `WM_NCHITTEST` result (an `HT*` value) for a point in window pixels.
///
/// `w` and `h` are the size of the whole window, with the invisible border around it.
pub fn hit_test_frame(x: i32, y: i32, w: i32, h: i32, dpi: u32, maximized: bool) -> u32 {
    let f = frame_px(dpi);
    if !maximized {
        // Corners reach twice as far along the edges, so that they are easy to grab.
        let (near_l, near_r) = (x < 2 * f, x >= w - 2 * f);
        let (near_t, near_b) = (y < 2 * f, y >= h - 2 * f);
        let (l, r, t, b) = (x < f, x >= w - f, y < f, y >= h - f);
        if (t && near_l) || (l && near_t) {
            return HTTOPLEFT;
        } else if (t && near_r) || (r && near_t) {
            return HTTOPRIGHT;
        } else if (b && near_l) || (l && near_b) {
            return HTBOTTOMLEFT;
        } else if (b && near_r) || (r && near_b) {
            return HTBOTTOMRIGHT;
        } else if l {
            return HTLEFT;
        } else if r {
            return HTRIGHT;
        } else if t {
            return HTTOP;
        } else if b {
            return HTBOTTOM;
        }
    }
    // The part of the frame that sticks out of the screen when maximized is cut off at the top.
    let top = if maximized { f } else { 0 };
    let scale = dpi.max(1) as f32 / 96.0;
    let (cx, cy) = ((x - f) as f32 / scale, (y - top).max(0) as f32 / scale);
    if cy >= TITLE_H {
        return HTCLIENT;
    }
    let buttons = title_buttons((w - 2 * f) as f32 / scale);
    match buttons.iter().position(|b| inside(*b, cx, cy)) {
        Some(1) => HTMAXBUTTON,
        Some(_) => HTCLIENT,
        None => HTCAPTION,
    }
}

/// Window size in pixels for a client area of `size` DIPs.
fn window_size(size: (f32, f32), dpi: u32) -> (i32, i32) {
    let px = |v: f32| (v * dpi as f32 / 96.0).round() as i32;
    let f = frame_px(dpi);
    (px(size.0) + 2 * f, px(size.1) + f)
}

/// Moves and shrinks the window `r` so that all that is visible of it lies inside `work`.
fn fit(r: RECT, work: RECT, frame: i32) -> RECT {
    let (left, right) = (work.left - frame, work.right + frame);
    let (top, bottom) = (work.top, work.bottom + frame);
    let w = (r.right - r.left).min(right - left);
    let h = (r.bottom - r.top).min(bottom - top);
    let x = r.left.min(right - w).max(left);
    let y = r.top.min(bottom - h).max(top);
    RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

fn monitor_info(m: HMONITOR) -> MONITORINFO {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` outlives the call and says its own size.
    let _ = unsafe { GetMonitorInfoW(m, &mut info) };
    info
}

/// Where to put the window: as saved, on the nearest monitor there is, or else in the middle of
/// the monitor the pointer is on.
fn target(saved: Option<Place>, dpi_override: Option<u32>) -> RECT {
    // SAFETY: plain calls with pointers to locals.
    unsafe {
        let monitor = match saved {
            Some(p) => MonitorFromRect(&bounds(p.x, p.y, p.w, p.h), MONITOR_DEFAULTTONEAREST),
            None => {
                let mut pointer = POINT::default();
                let _ = GetCursorPos(&mut pointer);
                MonitorFromPoint(pointer, MONITOR_DEFAULTTOPRIMARY)
            }
        };
        let (mut dpi, mut same) = (96, 96);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut same);
        let work = monitor_info(monitor).rcWork;
        let want = match saved {
            Some(p) => {
                let scaled = |v: i32| (i64::from(v) * i64::from(dpi) / i64::from(p.dpi)) as i32;
                bounds(p.x, p.y, scaled(p.w), scaled(p.h))
            }
            None => {
                let (w, h) = window_size(DEFAULT, dpi_override.unwrap_or(dpi));
                let x = (work.left + work.right - w) / 2;
                let y = (work.top + work.bottom - h) / 2;
                bounds(x, y, w, h)
            }
        };
        fit(want, work, frame_px(dpi))
    }
}

fn bounds(x: i32, y: i32, w: i32, h: i32) -> RECT {
    RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

/// Where the window is now, or would be if it were not maximized or minimized.
fn place_of(hwnd: HWND) -> Option<Place> {
    let mut wp = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    // SAFETY: `wp` outlives the call and says its own size.
    unsafe {
        GetWindowPlacement(hwnd, &mut wp).ok()?;
        let r = wp.rcNormalPosition;
        // This rectangle counts from the corner of the work area, not of the monitor.
        let info = monitor_info(MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST));
        let max = wp.showCmd == SW_SHOWMAXIMIZED.0 as u32
            || (wp.showCmd == SW_SHOWMINIMIZED.0 as u32
                && wp.flags.contains(WPF_RESTORETOMAXIMIZED));
        Some(Place {
            x: r.left + info.rcWork.left - info.rcMonitor.left,
            y: r.top + info.rcWork.top - info.rcMonitor.top,
            w: r.right - r.left,
            h: r.bottom - r.top,
            dpi: GetDpiForWindow(hwnd).max(48),
            max,
        })
    }
}

fn attribute(hwnd: HWND, which: DWMWINDOWATTRIBUTE, value: i32) {
    // SAFETY: each attribute used here takes 4 bytes.
    let _ = unsafe { DwmSetWindowAttribute(hwnd, which, (&raw const value).cast(), 4) };
}

/// Moves the window to its saved position. Not to be called with the state borrowed.
fn restore_place(hwnd: HWND, dpi_override: Option<u32>) {
    let r = target(SAVED.get().place, dpi_override);
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    // Twice: a move to a monitor of another scale makes Windows change the size once more.
    for _ in 0..2 {
        // SAFETY: plain call.
        let _ = unsafe {
            SetWindowPos(
                hwnd,
                None,
                r.left,
                r.top,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
    }
}

/// `activate` is false in tests, which must not take the focus from the user.
pub(super) fn open_with(
    shared: Arc<Shared>,
    make: Make,
    dpi_override: Option<u32>,
    activate: bool,
) -> Result<HWND> {
    if let Some(hwnd) = OPEN.with(|open| open.borrow().as_ref().map(|o| o.0)) {
        return Ok(hwnd);
    }
    let saved = SAVED.get();
    let mut win = Window::new(shared, make, dpi_override);
    let mut keys = Vec::new();
    if saved.place.is_none() {
        keys.push(PLACE_KEY);
    }
    if saved.mode.is_none() {
        keys.push(THEME_KEY);
    }
    for (key, accent) in ACCENT_KEYS.into_iter().zip(saved.accents) {
        if accent.is_none() {
            keys.push(key);
        }
    }
    win.ask(keys);
    let dpi_override = win.dpi_override;
    let win = Rc::new(RefCell::new(win));
    let r = target(saved.place, dpi_override);
    // SAFETY: plain window calls with static strings. The state is not borrowed during any call
    // that sends messages.
    unsafe {
        let module = GetModuleHandleW(None)?;
        let class = w!("TaskControl.Main");
        // Registered once and kept: later calls fail and change nothing.
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: module.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: class,
            ..Default::default()
        });
        OPEN.with(|open| open.replace(Some((HWND::default(), win.clone()))));
        let made = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("Task Control"),
            WS_OVERLAPPEDWINDOW,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            None,
            None,
            Some(module.into()),
            None,
        );
        let hwnd = match made {
            Ok(hwnd) => hwnd,
            Err(e) => {
                OPEN.with(|open| open.take());
                return Err(e);
            }
        };
        attribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND.0);
        let mut icons = Vec::new();
        for (which, side) in [(ICON_SMALL, SM_CXSMICON), (ICON_BIG, SM_CXICON)] {
            let px = GetSystemMetricsForDpi(side, GetDpiForWindow(hwnd).max(96));
            if let Ok(icon) = make_icon(px.clamp(16, 256)) {
                let (which, handle) = (WPARAM(which as usize), LPARAM(icon.0 as isize));
                SendMessageW(hwnd, WM_SETICON, Some(which), Some(handle));
                icons.push(icon);
            }
        }
        win.borrow_mut().icons = icons;
        // The writer usually has answered by now, and the window opens right the first time.
        if win.borrow_mut().take_replies() {
            restore_place(hwnd, dpi_override);
        }
        win.borrow().dark_frame();
        // Hidden until the first frame is there, so that no empty window is ever seen.
        attribute(hwnd, DWMWA_CLOAK, 1);
        let maximized = SAVED.get().place.is_some_and(|p| p.max);
        let _ = ShowWindow(
            hwnd,
            match (activate, maximized) {
                (false, _) => SW_SHOWNOACTIVATE,
                (true, true) => SW_SHOWMAXIMIZED,
                (true, false) => SW_SHOW,
            },
        );
        let _ = RedrawWindow(Some(hwnd), None, None, RDW_INVALIDATE | RDW_UPDATENOW);
        attribute(hwnd, DWMWA_CLOAK, 0);
        let mut state = win.borrow_mut();
        state.placed = place_of(hwnd);
        state.opened = Instant::now();
        Ok(hwnd)
    }
}

/// The state behind `hwnd`, if it is the main window of this thread.
fn state(hwnd: HWND) -> Option<Rc<RefCell<Window>>> {
    OPEN.with(|open| {
        let open = open.try_borrow().ok()?;
        open.as_ref().filter(|o| o.0 == hwnd).map(|o| o.1.clone())
    })
}

/// Reads the widget list of the last frame. `None` when `hwnd` is not the main window of this
/// thread, or is busy.
pub fn with_ui<R>(hwnd: HWND, f: impl FnOnce(&Ui) -> R) -> Option<R> {
    let state = state(hwnd)?;
    let win = state.try_borrow().ok()?;
    Some(f(&win.ui))
}

/// Shows `notice` as a strip in the main window. False when `hwnd` is not that.
pub fn tell(hwnd: HWND, notice: &Notice) -> bool {
    change(hwnd, |win| win.tell(notice))
}

/// Goes to `page` in the main window.
pub fn show_page(hwnd: HWND, page: Page) -> bool {
    change(hwnd, |win| win.go(page))
}

fn change(hwnd: HWND, f: impl FnOnce(&mut Window)) -> bool {
    let Some(state) = state(hwnd) else {
        return false;
    };
    let Ok(mut win) = state.try_borrow_mut() else {
        return false;
    };
    f(&mut win);
    drop(win);
    // SAFETY: plain call.
    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
    true
}

/// Pixels per DIP of the main window. `None` as for `with_ui`.
pub fn scale_of(hwnd: HWND) -> Option<f32> {
    Some(state(hwnd)?.try_borrow().ok()?.scale())
}

/// Removes the standard title bar and keeps the invisible borders that Windows resizes by.
unsafe fn calc_size(hwnd: HWND, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: for this message `lp` points to a RECT, or to a struct that starts with one.
    let r = &mut *(lp.0 as *mut RECT);
    let top = r.top;
    let result = DefWindowProcW(hwnd, WM_NCCALCSIZE, wp, lp);
    r.top = top;
    if !IsZoomed(hwnd).as_bool() {
        return result;
    }
    // A maximized window sticks out of the screen by its border.
    r.top += frame_px(GetDpiForWindow(hwnd));
    // Over a taskbar that hides itself the window must leave a line free, or it never shows up.
    let monitor = monitor_info(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)).rcMonitor;
    let sides = [&mut r.left, &mut r.top, &mut r.right, &mut r.bottom];
    for ((side, hides), by) in sides
        .into_iter()
        .zip(hidden_bars(monitor))
        .zip([2, 2, -2, -2])
    {
        if hides {
            *side += by;
        }
    }
    result
}

/// Left, top, right, bottom: whether a taskbar hides itself at that edge of `monitor`.
///
/// Explorer is asked on a thread of its own and has a moment to answer. If it hangs, what it said
/// last counts, and it is not asked again before it has answered.
fn hidden_bars(monitor: RECT) -> [bool; 4] {
    type Bars = [bool; 4];
    thread_local! {
        static LAST: RefCell<(Bars, Option<Receiver<Bars>>)> = RefCell::default();
    }
    LAST.with_borrow_mut(|(last, asked)| {
        if asked.is_none() {
            let (tx, rx) = channel();
            let ask = move || {
                let _ = tx.send([0, 1, 2, 3].map(|edge| {
                    let mut bar = APPBARDATA {
                        cbSize: size_of::<APPBARDATA>() as u32,
                        uEdge: edge, // ABE_LEFT, ABE_TOP, ABE_RIGHT, ABE_BOTTOM
                        rc: monitor,
                        ..Default::default()
                    };
                    // SAFETY: the struct knows its size.
                    unsafe { SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &mut bar) != 0 }
                }));
            };
            let thread = std::thread::Builder::new().name("taskbar".into());
            *asked = thread.spawn(ask).ok().map(|_| rx);
        }
        let answer = asked.as_ref().map(|rx| rx.recv_timeout(BARS_WAIT));
        match answer {
            Some(Err(RecvTimeoutError::Timeout)) => {}
            Some(Ok(bars)) => (*last, *asked) = (bars, None),
            _ => *asked = None,
        }
        *last
    })
}

/// Colors what a growing window uncovers, until the next frame is drawn over it.
unsafe fn erase(hwnd: HWND, hdc: HDC) {
    let Some(state) = state(hwnd) else { return };
    let Ok(mut win) = state.try_borrow_mut() else {
        return;
    };
    win.dirty = true;
    let mut all = RECT::default();
    let _ = GetClientRect(hwnd, &mut all);
    let brush = CreateSolidBrush(win.theme.bg_bottom.to_ref());
    FillRect(hdc, &all, brush);
    let _ = DeleteObject(brush.into());
}

unsafe fn min_size(hwnd: HWND, lp: LPARAM) {
    let dpi = GetDpiForWindow(hwnd).max(48);
    let forced = state(hwnd).and_then(|s| s.try_borrow().ok()?.dpi_override);
    let (w, h) = window_size(MINIMUM, forced.unwrap_or(dpi));
    let work = monitor_info(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)).rcWork;
    // Never more than the screen has room for.
    // SAFETY: for this message `lp` points to a MINMAXINFO.
    (*(lp.0 as *mut MINMAXINFO)).ptMinTrackSize = POINT {
        x: w.min(work.right - work.left),
        y: h.min(work.bottom - work.top),
    };
}

/// Every message is handled with the state borrowed only inside `Window::handle` and `paint`.
/// A message that Windows sends in the middle of that finds the state in use and gets default
/// handling. Nothing is lost by it: size and scale are read again by each paint.
unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let default = || DefWindowProcW(hwnd, msg, wp, lp);
    match msg {
        WM_NCCREATE => {
            OPEN.with(|open| {
                if let Some(open) = &mut *open.borrow_mut() {
                    open.0 = hwnd;
                    open.1.borrow_mut().hwnd = hwnd;
                }
            });
            return default();
        }
        WM_NCCALCSIZE => return calc_size(hwnd, wp, lp),
        WM_GETMINMAXINFO => {
            min_size(hwnd, lp);
            return LRESULT(0);
        }
        WM_ERASEBKGND => {
            erase(hwnd, HDC(wp.0 as _));
            return LRESULT(1);
        }
        WM_DPICHANGED => {
            // SAFETY: for this message `lp` points to the rectangle Windows suggests.
            let r = *(lp.0 as *const RECT);
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            let flags = SWP_NOZORDER | SWP_NOACTIVATE;
            let _ = SetWindowPos(hwnd, None, r.left, r.top, w, h, flags);
            let _ = InvalidateRect(Some(hwnd), None, false);
            return LRESULT(0);
        }
        // The user acts on what is about to be drawn: a menu just opened gets its rows first.
        WM_KEYDOWN | WM_LBUTTONDOWN | WM_NCLBUTTONDOWN | WM_WIDGET => {
            let _ = UpdateWindow(hwnd);
        }
        _ => {}
    }
    let Some(state) = state(hwnd) else {
        return default();
    };
    match msg {
        WM_NCHITTEST => {
            let mut r = RECT::default();
            let _ = GetWindowRect(hwnd, &mut r);
            let p = point_of(lp);
            let dpi = GetDpiForWindow(hwnd);
            let Ok(win) = state.try_borrow() else {
                return default();
            };
            let hit = hit_test_frame(
                p.x - r.left,
                p.y - r.top,
                r.right - r.left,
                r.bottom - r.top,
                win.dpi_override.unwrap_or(dpi),
                IsZoomed(hwnd).as_bool(),
            );
            // A menu or card may lie over the title bar.
            let at = win.to_client(lp);
            let scale = win.scale();
            let covered = win.popup_open()
                && win.ui.in_front(at.x as f32 / scale, at.y as f32 / scale)
                && matches!(hit, HTCAPTION | HTMAXBUTTON);
            return LRESULT(if covered { HTCLIENT } else { hit } as isize);
        }
        WM_PAINT => {
            // Not `BeginPaint`, which may erase what is on screen before the new frame is ready.
            let _ = ValidateRect(Some(hwnd), None);
            let mut again = true;
            if let Ok(mut win) = state.try_borrow_mut() {
                if !win.dirty && !win.moved {
                    // Windows asks: what was there may be gone.
                    win.dirty = true;
                    if let Some(gfx) = &mut win.gfx {
                        gfx.forget();
                    }
                }
                win.paint();
                win.obey();
                again = win.dirty || win.moved;
            }
            uia::frame_drawn(hwnd);
            if again {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            return LRESULT(0);
        }
        WM_GETOBJECT => {
            let answer = match state.try_borrow() {
                Ok(win) => uia::handle_getobject(hwnd, wp, lp, &win.ui),
                Err(_) => None,
            };
            return answer.unwrap_or_else(default);
        }
        WM_QUERY_DONE => {
            let Ok(mut win) = state.try_borrow_mut() else {
                // Not to be lost: the answers wait until someone looks.
                let _ = PostMessageW(Some(hwnd), msg, wp, lp);
                return LRESULT(0);
            };
            let fresh = win.take_replies()
                && win.opened.elapsed() < LATE
                && win.placed.is_some()
                && win.placed == place_of(hwnd);
            win.dirty |= win.ui.icons.take();
            // Not through `dirty`: the page says itself how much there is to draw.
            win.moved |= win.screen.on_event(&Event::QueryDone);
            for (_, screen) in &mut win.hidden {
                screen.on_event(&Event::QueryDone);
            }
            win.dirty |= win.send(Spot::Panel, &Event::QueryDone);
            win.obey();
            let redraw = win.dirty || win.moved;
            let dpi_override = win.dpi_override;
            drop(win);
            if fresh {
                restore_place(hwnd, dpi_override);
                if SAVED.get().place.is_some_and(|p| p.max) {
                    let _ = ShowWindow(hwnd, SW_SHOWMAXIMIZED);
                }
                let now = place_of(hwnd);
                if let Ok(mut win) = state.try_borrow_mut() {
                    win.placed = now;
                }
            }
            if redraw {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            return LRESULT(0);
        }
        WM_DESTROY => {
            let now = place_of(hwnd);
            if let Ok(mut win) = state.try_borrow_mut() {
                // What was not changed is not saved, so a failed read costs nothing.
                if let Some(place) = now.filter(|_| now != win.placed) {
                    update_saved(|s| s.place = Some(place));
                    win.store(PLACE_KEY, &place.save());
                }
            }
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            let _ = KillTimer(Some(hwnd), RETRY_TIMER);
            // Frees everything here, or, if the window was destroyed from inside a handler, as
            // soon as that handler returns.
            drop(OPEN.with(|open| open.take()));
            drop(state);
            uia::disconnect(hwnd);
            return default();
        }
        _ => {}
    }
    let (handled, redraw) = match state.try_borrow_mut() {
        Ok(mut win) => {
            // Clicks, keys and the wheel never wait.
            let calm = msg == WM_MOUSEMOVE && !win.dirty;
            let handled = win.handle(msg, wp, lp);
            win.obey();
            let redraw = win.dirty || win.moved;
            (handled, redraw && !(calm && win.hold()))
        }
        Err(_) => return default(),
    };
    if redraw {
        // A new size is drawn before Windows shows it.
        let now = if msg == WM_SIZE {
            RDW_UPDATENOW
        } else {
            REDRAW_WINDOW_FLAGS(0)
        };
        let _ = RedrawWindow(Some(hwnd), None, None, RDW_INVALIDATE | now);
    }
    handled.unwrap_or_else(default)
}

#[cfg(test)]
mod light;

#[cfg(test)]
pub(super) mod layers;
#[cfg(test)]
mod pressure;

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::mpsc::{channel, Receiver};

    use windows::Win32::UI::HiDpi::{
        SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };

    use super::*;
    use crate::model::*;
    use crate::pack;
    use crate::ui::gfx::testutil;
    use crate::ui::gfx::testutil::{gui_objects, mb, median, memory, out_dir, pump};
    use crate::ui::graph::{plot_rect, Pt};
    use crate::ui::monitor::Monitor;
    use crate::ui::widgets::TextBox;

    const TAB: u32 = 10;
    const GRAPH: u32 = 20;
    const PERIOD: u32 = 21;
    const SORT: u32 = 22;
    const ROW: u32 = 100;

    /// Stand-in for the Monitor screen: something of every kind, at the places of the notes.
    #[derive(Default)]
    struct Fake {
        log: Rc<RefCell<Vec<Event>>>,
        tab: u32,
        search: TextBox,
        focus: Option<u32>,
        sort_menu: bool,
    }

    impl Screen for Fake {
        fn draw(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
            let mut x = r.x + 16.0;
            for (i, (name, value)) in [("CPU", "11%"), ("Memory", "35%"), ("Disk", "0%")]
                .into_iter()
                .enumerate()
            {
                let id = TAB + i as u32;
                let on = i as u32 == self.tab;
                let name_w = g.text_width(name, font(14, 700));
                let w = name_w + g.text_width(value, font(13, 400)) + 28.0;
                let pill = rect(x, r.y + 18.0, w, 28.0);
                let (fill, ink) = if on {
                    (t.accent, t.on_accent)
                } else {
                    (t.tab_idle, t.text)
                };
                g.rrect(pill, 14.0, Some(fill), None);
                let text = rect(x + 12.0, pill.y, w, 28.0);
                g.text(name, text, font(14, 700), ink, Align::Left);
                let text = rect(x, pill.y, w - 12.0, 28.0);
                g.text(value, text, font(13, 400), ink, Align::Right);
                ui.add(Widget {
                    action: id,
                    selected: on,
                    value: value.into(),
                    ..Widget::new(id, Role::Tab, pill, name)
                });
                x += w + 8.0;
            }
            let graph = rect(r.x + 20.0, r.y + 61.0, r.w - 70.0, 300.0);
            g.rrect(graph, 8.0, Some(t.card), None);
            ui.add(Widget::new(GRAPH, Role::Image, graph, "CPU 11%"));
            let period = rect(r.x + 12.0, r.y + 403.0, 113.0, 32.0);
            g.rrect(period, 16.0, Some(t.period_button), None);
            g.text("5 minutes", period, font(14, 500), t.text, Align::Center);
            ui.add(Widget {
                action: PERIOD,
                expanded: Some(false),
                ..Widget::new(PERIOD, Role::Button, period, "Period, 5 minutes")
            });
            let search = rect(r.x + 48.0, r.y + 455.0, 300.0, 28.0);
            g.icon(
                "magnifier",
                rect(r.x + 24.0, search.y + 6.0, 16.0, 16.0),
                t.text_secondary,
            );
            let typing = self.focus == Some(SEARCH_ID);
            self.search.draw(g, search, "Search", typing, t);
            ui.add(Widget {
                value: self.search.text.clone(),
                ..Widget::new(SEARCH_ID, Role::Edit, search, "Search")
            });
            let sort = rect(r.x + r.w - 150.0, r.y + 455.0, 130.0, 28.0);
            g.text(
                "Sort by: App Type",
                sort,
                font(14, 400),
                t.text_secondary,
                Align::Right,
            );
            ui.add(Widget {
                action: SORT,
                expanded: Some(false),
                ..Widget::new(SORT, Role::Button, sort, "Sort by, App Type")
            });
            let mut y = search.y + 58.0;
            for i in 0..20u32 {
                let row = rect(r.x + 24.0, y, r.w - 48.0, 40.0);
                if y > r.y + r.h {
                    break;
                }
                let name = format!("Application {i}");
                g.text(
                    &name,
                    rect(r.x + 116.0, y, 300.0, 40.0),
                    font(14, 400),
                    t.text,
                    Align::Left,
                );
                let pill = rect(r.x + r.w - 64.0, y + 6.0, 41.0, 28.0);
                g.rrect(pill, 14.0, Some(t.value_pill), None);
                g.text("0%", pill, font(13, 400), t.text, Align::Center);
                ui.add(Widget::new(ROW + i, Role::ListItem, row, name));
                y += 40.0;
            }
            if take(&mut self.sort_menu) {
                ui.open_menu(Menu {
                    owner: SORT,
                    anchor: sort,
                    items: vec![
                        MenuItem::new("CPU", 60),
                        MenuItem::new("Publisher", 61),
                        MenuItem::new("App Type", 62).checked(true),
                    ],
                });
            }
        }

        fn on_event(&mut self, ev: &Event) -> bool {
            self.log.borrow_mut().push(*ev);
            match *ev {
                Event::Focus(id) => self.focus = id,
                Event::Action(SORT) => self.sort_menu = true,
                Event::Action(a) if (TAB..TAB + 3).contains(&a) => self.tab = a - TAB,
                Event::Key { .. } | Event::Char(_) if self.focus == Some(SEARCH_ID) => {
                    return self.search.on_event(ev)
                }
                _ => return false,
            }
            true
        }
    }

    fn reset() {
        SAVED.set(Saved {
            place: None,
            mode: None,
            accents: [None; 2],
        });
    }

    /// A window's state without a window, with a menu button, a text box and a row.
    fn stateless() -> (Window, Rc<RefCell<Vec<Event>>>) {
        reset();
        let fake = Fake::default();
        let log = fake.log.clone();
        let mut win = Window::new(Shared::new(None), Make::only(Box::new(fake)), Some(96));
        for (id, role, action) in [
            (TAB, Role::Tab, TAB),
            (SEARCH_ID, Role::Edit, 0),
            (ROW, Role::ListItem, 0),
            (COG, Role::Button, COG),
        ] {
            let r = rect(id as f32 % 1000.0 * 10.0, 100.0, 10.0, 10.0);
            win.ui.add(Widget {
                action,
                ..Widget::new(id, role, r, "")
            });
        }
        (win, log)
    }

    fn press(win: &mut Window, vk: VIRTUAL_KEY) {
        win.key(vk.0, false, false, false);
    }

    #[test]
    fn the_keyboard_is_in_the_panel_for_every_panel() {
        // A new panel does not compile here until it has been added.
        let next = |panel| match panel {
            Panel::App(_) => Some(Panel::Event(1)),
            Panel::Event(_) => Some(Panel::Cost),
            Panel::Cost => Some(Panel::Settings),
            Panel::Settings => Some(Panel::Setting(settings::Row::Price)),
            Panel::Setting(_) => Some(Panel::Run),
            Panel::Run => Some(Panel::PageFile),
            Panel::PageFile => Some(Panel::Ai),
            Panel::Ai => None,
        };
        let mut panel = Some(Panel::App(1));
        while let Some(p) = panel {
            assert!(of_panel(u32::from(p.owner()) << 28), "owner {}", p.owner());
            panel = next(p);
        }
    }

    /// `Fake` as Monitor, and the real page for flags.
    fn with_notifications() -> Window {
        reset();
        let make = Make {
            ready: Page::ALL.to_vec(),
            page: Box::new(|page, shared| match page {
                Page::Monitor => Some(Box::new(Fake::default())),
                page => screens::page(page, shared),
            }),
            panel: Box::new(|_, _| None),
        };
        Window::new(Shared::new(None), make, Some(96))
    }

    #[test]
    fn alerts_stand_at_the_foot_above_run_and_settings() {
        let mut win = with_notifications();
        let mut g = Gfx::offscreen(853, 959, 96.0).expect("gfx");
        for size in [DEFAULT, MINIMUM] {
            win.frame(&mut g, size, false);
            assert!(!g.end());
            let rail = win.ui.widgets.iter().filter(|w| w.rect.x == RAIL_EDGE);
            let rail: Vec<_> = rail.map(|w| (w.name.as_str(), w.rect.y)).collect();
            let names: Vec<_> = rail.iter().map(|r| r.0).collect();
            let all = [
                "Monitor", "Apps", "System", "Events", "Alerts", "Run", "Settings",
            ];
            assert_eq!(names, all); // the keyboard goes this way too
            let gaps: Vec<_> = rail.windows(2).map(|r| r[1].1 - r[0].1).collect();
            assert!(gaps[3] > RAIL_ITEM.1 + 24.0, "{gaps:?}");
            assert_eq!(gaps[4..], [RAIL_ITEM.1; 2]);
            assert_eq!(rail[6].1, size.1 - 8.0 - RAIL_ITEM.0);
        }
        // The mark follows the foot of the window at once, and glides from page to page.
        motion::set_on(true);
        win.go(Page::Notifications);
        win.frame(&mut g, DEFAULT, false);
        assert!(!g.end());
        assert_ne!(win.mark.value(), win.mark.target());
        win.frame(&mut g, MINIMUM, false);
        assert!(!g.end());
        assert_eq!(win.mark.value(), win.rail_y(Page::Notifications, MINIMUM.1));
    }

    #[test]
    fn something_new_from_the_ai_is_told_over_the_page() {
        let mut win = with_notifications();
        let mut g = Gfx::offscreen(853, 959, 96.0).expect("gfx");
        let mut texts = |win: &mut Window, size: (f32, f32)| {
            win.frame(&mut g, size, false);
            assert!(!g.end());
            let on = |w: &&Widget| (STRIP..=STRIP_ACT).contains(&w.id);
            let all: Vec<Widget> = win.ui.widgets.iter().filter(on).cloned().collect();
            for w in &all {
                let r = w.rect;
                assert!(r.x >= RAIL_W && r.x + r.w <= size.0 && r.y + r.h <= size.1);
            }
            all.into_iter().map(|w| w.name).collect::<Vec<_>>()
        };
        assert!(texts(&mut win, DEFAULT).is_empty());
        win.tell(&Notice::Flags(2));
        win.ui.focus = Some(TAB);
        for size in [DEFAULT, MINIMUM] {
            let all = ["2 flags of your AI wait for you", "Show in Alerts", "Close"];
            assert_eq!(texts(&mut win, size), all);
        }
        assert_eq!(win.ui.focus, Some(TAB), "it takes the keyboard");
        win.activate(STRIP_CLOSE);
        assert!(texts(&mut win, DEFAULT).is_empty());

        let gen = win.shared.flags_gen.load(Relaxed);
        win.tell(&Notice::AiAsks("Claude".into()));
        assert_ne!(win.shared.flags_gen.load(Relaxed), gen);
        assert_eq!(
            texts(&mut win, DEFAULT)[0],
            "Claude wants to look at this PC"
        );
        win.activate(STRIP_SHOW);
        assert_eq!(win.page, Page::Notifications);
        assert!(texts(&mut win, DEFAULT).is_empty());
        // There it needs no strip.
        win.tell(&Notice::Flags(1));
        assert!(texts(&mut win, DEFAULT).is_empty());

        // An alert of our own has what is recommended right there.
        win.go(Page::Monitor);
        let mut new = crate::recorder::NewAlert {
            id: 4,
            cause: crate::alerts::Cause::Cpu,
            title: "Cloud Drive uses far more processor than usual".into(),
            text: String::new(),
            app: Some(1),
            act: Some(crate::alerts::Act::End),
            more: 0,
        };
        win.shared.alerts_waiting.store(1, Relaxed);
        for size in [DEFAULT, MINIMUM] {
            win.tell(&Notice::Alert(Box::new(new.clone())));
            let all = texts(&mut win, size);
            assert_eq!(all[1..], ["End", "Show in Alerts", "Close"], "{all:?}");
        }
        assert_eq!(win.badge(Page::Notifications), 1);
        win.activate(STRIP_ACT);
        // This app is not known here, so it is refused instead of asked about.
        let said = win.flow.commands();
        assert!(matches!(&said[..], [Cmd::Ask(_)]), "{said:?}");
        // What cannot be done from here is only shown.
        new.act = Some(crate::alerts::Act::Later);
        win.tell(&Notice::Alert(Box::new(new)));
        assert_eq!(texts(&mut win, DEFAULT)[1..], ["Show in Alerts", "Close"]);
    }

    #[test]
    fn waiting_clients_count_before_the_page_is_opened() {
        let mut win = with_notifications();
        win.shared.flags_waiting.store(3, Relaxed);
        assert_eq!(win.badge(Page::Notifications), 3);
        // Nobody who has no AI pays for the page.
        win.count_notifications();
        assert!(win.hidden.is_empty());
        lock(&win.shared.settings).insert("ai_on".into(), "1".into());
        win.count_notifications();
        win.count_notifications();
        assert_eq!(win.hidden.len(), 1);
        assert_eq!(win.badge(Page::Notifications), 3);
    }

    #[test]
    fn frame_hit_test() {
        // The whole window, 853 DIPs of client area wide, with 8 px borders around it.
        let f = frame_px(96);
        let (w, h) = window_size(DEFAULT, 96);
        assert_eq!((w, h), (853 + 2 * f, 959 + f));
        let at = |x, y| hit_test_frame(x, y, w, h, 96, false);
        assert_eq!(at(2, 2), HTTOPLEFT);
        assert_eq!(at(400, f + 2), HTCAPTION);
        assert_eq!(at(400, 1), HTTOP);
        assert_eq!(at(w - 1, 1), HTTOPRIGHT);
        assert_eq!(at(1, 400), HTLEFT);
        assert_eq!(at(w - 1, 400), HTRIGHT);
        assert_eq!(at(400, h - 1), HTBOTTOM);
        assert_eq!(at(1, h - 1), HTBOTTOMLEFT);
        assert_eq!(at(w - 1, h - 1), HTBOTTOMRIGHT);
        assert_eq!(at(400, 400), HTCLIENT);
        // From the right: close, maximize, minimize, each 48 wide.
        let button = |n: i32| w - f - 48 * n - 24;
        assert_eq!(at(button(0), 20), HTCLIENT);
        assert_eq!(at(button(1), 20), HTMAXBUTTON);
        assert_eq!(at(button(2), 20), HTCLIENT);
        assert_eq!(at(button(3), 20), HTCAPTION);
        assert_eq!(at(button(1), 43), HTMAXBUTTON);
        assert_eq!(at(button(1), 44), HTCLIENT);
    }

    #[test]
    fn frame_hit_test_maximized_and_scaled() {
        for dpi in [96, 120, 144, 192] {
            let f = frame_px(dpi);
            let (w, h) = (2560 + 2 * f, 1400 + 2 * f);
            let at = |x, y| hit_test_frame(x, y, w, h, dpi, true);
            // The corners of the screen: no resizing, and close reaches into the corner.
            assert_eq!(at(f, f), HTCAPTION);
            assert_eq!(at(w - f - 1, f), HTCLIENT);
            assert_eq!(at(f, h - f - 1), HTCLIENT);
            let px = |v: i32| v * dpi as i32 / 96;
            assert_eq!(at(w - f - px(72), f), HTMAXBUTTON);
            assert_eq!(at(w - f - px(72), f + px(44) - 1), HTMAXBUTTON);
            assert_eq!(at(w - f - px(72), f + px(44)), HTCLIENT);
        }
        // Nonsense from Windows is no reason to stop.
        hit_test_frame(i32::MAX, i32::MAX, 0, 0, 0, false);
        hit_test_frame(-5, -5, -1, -1, 1, true);
    }

    #[test]
    fn windows_come_back_onto_a_screen() {
        let work = bounds(0, 0, 1920, 1040);
        let ok = bounds(500, 40, 869, 967);
        assert_eq!(fit(ok, work, 8), ok);
        // Its left border may stick out, as in a window at the left half of the screen.
        let left = bounds(-8, 0, 976, 1048);
        assert_eq!(fit(left, work, 8), left);
        // On a monitor that is gone.
        assert_eq!(
            fit(bounds(4000, -900, 869, 967), work, 8),
            bounds(1059, 0, 869, 967)
        );
        // Larger than the screen.
        assert_eq!(
            fit(bounds(100, 100, 5000, 5000), work, 8),
            bounds(-8, 0, 1936, 1048)
        );
        // A screen at the left of the main one, with a taskbar at the top.
        let second = bounds(-1280, 40, 1280, 984);
        let r = fit(bounds(-2000, 0, 700, 700), second, 8);
        assert_eq!(r, bounds(-1288, 40, 700, 700));
    }

    #[test]
    fn saved_position_round_trips() {
        let p = Place {
            x: -1200,
            y: 40,
            w: 869,
            h: 967,
            dpi: 144,
            max: true,
        };
        assert_eq!(Place::parse(&p.save()), Some(p));
        for junk in [
            "",
            "1 2 3",
            "1 2 3 4 96 0 7",
            "a b c d e f",
            "0 0 0 10 96 0",
            "0 0 10 10 0 0",
            "0 0 99999999999 10 96 0",
            "2000000000 0 10 10 96 0",
        ] {
            assert_eq!(Place::parse(junk), None, "{junk:?}");
        }
    }

    #[test]
    fn high_contrast_uses_the_users_colors() {
        let mut t = theme::resolve(Mode::Light, Accent::Pink);
        contrast_theme(&mut t, |i| match i {
            COLOR_WINDOW => Color(0xFF00_0000),
            COLOR_WINDOWTEXT => Color(0xFFFF_FFFF),
            COLOR_HIGHLIGHT => Color(0xFF1A_EBFF),
            _ => Color(0xFF00_0000),
        });
        assert!(high_contrast_theme(&t));
        for back in [t.bg_top, t.bg_bottom, t.nav, t.nav_pill, t.panel, t.tile] {
            assert_eq!(back, Color(0xFF00_0000));
            assert_ne!(back, t.text);
            assert_ne!(back, t.text_secondary);
            assert_ne!(back, t.focus);
        }
        assert_ne!(t.accent, t.on_accent);
        for mode in [Mode::Light, Mode::Dark] {
            assert!(!high_contrast_theme(&theme::resolve(mode, Accent::Teal)));
        }
        assert_eq!(Color::from_ref(0x0011_2233), Color(0xFF33_2211));
        assert_eq!(Color(0xFF33_2211).to_ref().0, 0x0011_2233);
    }

    #[test]
    fn keys_go_to_the_focused_widget() {
        let (mut win, log) = stateless();
        assert!(!win.ui.keyboard);
        press(&mut win, VK_TAB);
        assert_eq!(win.ui.focus, Some(TAB));
        assert!(win.ui.keyboard && win.dirty);
        press(&mut win, VK_RETURN);
        assert_eq!(log.borrow().last(), Some(&Event::Action(TAB)));
        // A key held down runs it once.
        let n = log.borrow().len();
        win.key(VK_SPACE.0, false, false, true);
        assert_eq!(log.borrow().len(), n);
        // Letters are for the text box only.
        win.char(u16::from(b'a'));
        assert_eq!(log.borrow().len(), n);
        win.key(VK_F.0, true, false, false);
        assert_eq!(win.ui.focus, Some(SEARCH_ID));
        assert_eq!(log.borrow().last(), Some(&Event::Focus(Some(SEARCH_ID))));
        win.char(6); // what Ctrl+F types
        press(&mut win, VK_A);
        win.char(u16::from(b'a'));
        assert_eq!(log.borrow().last(), Some(&Event::Char('a')));
        press(&mut win, VK_PACKET);
        for unit in "\u{1F600}".encode_utf16() {
            win.char(unit);
        }
        assert_eq!(log.borrow().last(), Some(&Event::Char('\u{1F600}')));
        // Half a character is dropped and does not harm the next one.
        win.char(0xD83D);
        win.char(u16::from(b'b'));
        win.char(0xDE00);
        win.char(u16::from(b'c'));
        let last: Vec<Event> = log.borrow().iter().rev().take(2).rev().copied().collect();
        assert_eq!(last, [Event::Char('b'), Event::Char('c')]);
        // A row that has no action gets its Enter as a key.
        press(&mut win, VK_TAB);
        assert_eq!(win.ui.focus, Some(ROW));
        press(&mut win, VK_RETURN);
        assert!(matches!(
            log.borrow().last(),
            Some(Event::Key { vk: 13, .. })
        ));
    }

    #[test]
    fn mouse_runs_a_widget_only_when_released_on_it() {
        let (mut win, log) = stateless();
        win.ui.keyboard = true;
        win.mouse_down(105.0, 105.0);
        assert_eq!(win.ui.focus, Some(TAB));
        assert!(!win.ui.keyboard, "no focus mark after a click");
        win.mouse_up(300.0, 300.0);
        assert!(!log.borrow().contains(&Event::Action(TAB)));
        win.mouse_down(105.0, 105.0);
        win.mouse_cancel();
        win.mouse_up(105.0, 105.0);
        assert!(!log.borrow().contains(&Event::Action(TAB)));
        win.mouse_down(105.0, 105.0);
        win.mouse_up(105.0, 105.0);
        assert!(log.borrow().contains(&Event::Action(TAB)));
        win.ui.widgets[0].enabled = false;
        log.borrow_mut().clear();
        win.mouse_down(105.0, 105.0);
        win.mouse_up(105.0, 105.0);
        assert!(!log.borrow().contains(&Event::Action(TAB)));
    }

    /// Answers every query with `reply` and returns what was stored.
    fn serve(
        win: &Window,
        rx: &Receiver<WriterMsg>,
        reply: impl Fn(&str) -> Reply,
    ) -> Vec<(String, String)> {
        let mut stored = Vec::new();
        for msg in rx.try_iter() {
            match msg {
                WriterMsg::Query(Query::Setting(key), id) => {
                    lock(&win.shared.replies).push((id, reply(&key)));
                }
                WriterMsg::Setting(key, value) => stored.push((key, value)),
                _ => panic!("unexpected message"),
            }
        }
        stored
    }

    #[test]
    fn settings_are_read_late_and_never_overwritten() {
        let (mut win, _log) = stateless();
        let (tx, rx) = channel();
        win.shared.writer.set(tx).ok().unwrap();
        win.shared.recording.store(true, Relaxed);
        lock(&win.shared.replies).push((7, Reply::Setting(Some("of a screen".into()))));
        lock(&win.shared.replies).push((u64::MAX, Reply::Failed)); // of the controller
        win.ask(vec![PLACE_KEY, THEME_KEY, ACCENT_KEYS[0], ACCENT_KEYS[1]]);
        // The database is not open yet.
        assert_eq!(serve(&win, &rx, |_| Reply::Failed), []);
        assert!(!win.take_replies());
        assert_eq!((win.failed.len(), win.asked.len()), (4, 0));
        assert_eq!(
            lock(&win.shared.replies).len(),
            1,
            "the controller keeps its own"
        );
        // The user chooses an accent before the second try: the old one must not come back.
        win.ask(vec![PLACE_KEY, THEME_KEY, ACCENT_KEYS[0], ACCENT_KEYS[1]]);
        win.failed.clear();
        win.theme.dark = false;
        win.run(ACCENT + 4);
        let answer = |key: &str| {
            Reply::Setting(match key {
                PLACE_KEY => Some("10 20 900 1000 96 0".into()),
                THEME_KEY => Some("dark".into()),
                "accent_light" => Some("pink".into()),
                _ => Some("no such color".into()),
            })
        };
        assert_eq!(
            serve(&win, &rx, answer),
            [("accent_light".into(), "orange".into())]
        );
        assert!(win.take_replies(), "the position has come");
        assert!(win.theme.dark && win.mode == Mode::Dark);
        assert_eq!(win.accents, [Accent::Orange, Accent::Teal]);
        assert_eq!(SAVED.get().place.unwrap().w, 900);
        // An answer to an earlier window is thrown away.
        lock(&win.shared.replies).push((
            u64::from(OWN) << 56 | 1 << 39,
            Reply::Setting(Some("light".into())),
        ));
        win.take_replies();
        assert!(win.theme.dark);
        assert_eq!(lock(&win.shared.replies).len(), 1);
        reset();
    }

    /// The Monitor screen in a window's state without a window, and two pictures of it: one drawn
    /// as in use, the other always from scratch.
    struct Twins {
        win: Window,
        rx: Receiver<WriterMsg>,
        size: (f32, f32),
        used: Gfx,
        full: Gfx,
        t: i64,
        /// Steps, and those for which the top layer was enough.
        count: (u32, u32),
    }

    impl Twins {
        fn new(scale: f32, glass: bool) -> Twins {
            const NOW: i64 = 1_800_000_000;
            reset();
            let shared = Shared::new(None);
            shared.recording.store(true, Relaxed);
            let (tx, rx) = channel();
            shared.writer.set(tx).ok().unwrap();
            let names = (1..=9).map(|i| (i, String::new(), Some(format!("Application {i}")), None));
            lock(&shared.apps).load(names.collect());
            let rows = (NOW - 330..NOW).map(|t| Twins::row(t).0);
            lock(&shared.live).ring.extend(rows);
            let screen = Box::new(Monitor::new(shared.clone()));
            let make = Make {
                panel: Box::new(super::layers::panel),
                ..Make::only(screen)
            };
            let mut win = Window::new(shared, make, Some((96.0 * scale) as u32));
            win.active = true;
            if glass {
                win.theme = win.theme.on_glass();
                (win.glass, win.clear) = (true, true);
            }
            let gfx = || {
                let (w, h) = ((DEFAULT.0 * scale) as u32, (DEFAULT.1 * scale) as u32);
                let make = match glass {
                    true => Gfx::offscreen_clear,
                    false => Gfx::offscreen,
                };
                make(w, h, 96.0 * scale).expect("gfx")
            };
            let mut twins = Twins {
                win,
                rx,
                size: DEFAULT,
                used: gfx(),
                full: gfx(),
                t: NOW,
                count: (0, 0),
            };
            twins.check("the first frame", false);
            // A thread looks for windows of apps. What it finds comes once.
            let start = Instant::now();
            while !twins.win.screen.on_event(&Event::QueryDone) {
                assert!(start.elapsed() < Duration::from_secs(20));
                std::thread::sleep(Duration::from_millis(2));
            }
            twins.check("windows found", false);
            twins
        }

        /// 9 apps in use, with a full list of them.
        fn row(t: i64) -> (Row, Vec<Entry>) {
            let used = |id: u32| (t as u64 / 7 * u64::from(id)) % 1000;
            let apps: Vec<Entry> = (1..=9)
                .map(|id| {
                    let mut e = Entry {
                        id,
                        mask: 1 << A_CPU,
                        ..Entry::default()
                    };
                    e.v[A_CPU] = used(id);
                    e
                })
                .collect();
            let mut sys = SysVals {
                n: 1,
                ..SysVals::default()
            };
            sys.v[S_CPU] = Some((1..=9).map(used).sum());
            let row = Row {
                t,
                sys,
                dev: Vec::new(),
                apps: pack::encode(&apps, true),
                by_dev: Vec::new(),
            };
            (row, apps)
        }

        /// Draws both and compares them. `over`: the top layer must have been enough, or not.
        fn check(&mut self, what: &str, over: bool) {
            let state = (
                self.win.dirty,
                self.win.ui.hot,
                self.win.screen.over(content(self.size)),
            );
            self.win.frosted = None; // so that both blur the same page
            assert_eq!(
                self.win.draw(&mut self.used, self.size, false),
                over,
                "{what}: {state:?}"
            );
            assert!(!self.used.end());
            if self.win.clear && !over {
                // Of a page that has just changed, the blurred picture may be one frame behind.
                (self.win.frosted, self.win.dirty) = (None, true);
                self.win.draw(&mut self.used, self.size, false);
                assert!(!self.used.end());
            }
            if self.win.popup_open() {
                return; // the frame that opens a menu is not yet as the next one
            }
            let widgets = self.win.ui.widgets.clone();
            self.win.frosted = None;
            self.full.forget();
            self.win.frame(&mut self.full, self.size, false);
            assert!(!self.full.end());
            assert!(widgets == self.win.ui.widgets, "{what}: other widgets");
            let (a, b) = (self.used.drawn(), self.full.drawn());
            if a != b {
                let bad = a.iter().zip(b).filter(|(a, b)| a != b);
                let most = bad.clone().map(|(a, b)| a.abs_diff(*b)).max();
                let first = a.iter().zip(b).position(|(a, b)| a != b).unwrap() / 4;
                let wide = (DEFAULT.0 * self.used.scale()) as usize;
                let at = (first % wide, first / wide);
                panic!(
                    "{what}: {} bytes differ by up to {most:?}, first at {at:?}",
                    bad.count()
                );
            }
            self.count.0 += 1;
            self.count.1 += u32::from(over);
        }

        fn event(&mut self, ev: Event) {
            self.win.dirty |= self.win.screen.on_event(&ev);
        }

        /// Moves the mouse to a part of the width of the graph.
        fn over(&mut self, part: f32) {
            let graph = self.win.ui.widgets.iter().find(|w| w.id == 0x100);
            let mut graph = graph.expect("the graph").rect;
            graph.w = self.size.0 + RAIL_W - 2.0 * graph.x; // also what is under a panel
            let plot = plot_rect(graph);
            self.win.mouse_move(plot.x + plot.w * part, plot.y + 20.0);
        }

        /// Answers all questions as the writer does. False when there was none.
        fn answer(&mut self) -> bool {
            let mut any = false;
            while let Ok(msg) = self.rx.try_recv() {
                let WriterMsg::Query(query, id) = msg else {
                    continue;
                };
                any = true;
                let reply = match query {
                    Query::Bounds | Query::BoundsOf { .. } => {
                        Reply::Bounds([Some((self.t - 86_400 * 400, self.t - 1)); 3])
                    }
                    Query::Graph { from, to, .. } => {
                        let step = (to - from) / 200;
                        let pt = |i: i64| {
                            let (t, n) = (from + i * step, step as u32);
                            let v = (i * i % 97 * 90) as f64;
                            let peak = v * 1.1;
                            Pt { t, avg: v, peak, n }
                        };
                        // With a gap.
                        Reply::Graph((0..200).filter(|i| !(40..60).contains(i)).map(pt).collect())
                    }
                    Query::Moment { t, .. } => Reply::Moment(Some(Twins::row(t))),
                    _ => Reply::Rows(Vec::new()),
                };
                lock(&self.win.shared.replies).push((id, reply));
                self.win.moved |= self.win.screen.on_event(&Event::QueryDone);
            }
            any
        }

        fn press(&mut self, name: &str) {
            let id = self.win.ui.active().iter().find(|w| w.name == name);
            let id = id.unwrap_or_else(|| panic!("no {name}")).id;
            self.win.activate(id);
            while self.answer() {}
            self.check(name, false);
        }
    }

    #[test]
    fn a_frame_of_the_top_layer_is_the_whole_picture() {
        let all = [
            "5 minutes",
            "3 hours",
            "1 day",
            "3 days",
            "30 days",
            "1 year",
            "All time",
        ];
        let glass = [
            (1.0, true, &all[..1]),
            (1.25, true, &all[..1]),
            (1.5, true, &all[1..2]),
        ];
        let solid = [
            (1.0, false, &all[..]),
            (1.25, false, &all[..2]),
            (1.5, false, &all[3..4]),
        ];
        for (scale, glass, ranges) in glass.into_iter().chain(solid) {
            let mut w = Twins::new(scale, glass);
            for range in ranges {
                if ["3 hours", "3 days", "1 year"].contains(range) {
                    w.press("Time period");
                }
                w.press(range);
                for pinned in [false, true] {
                    let what = format!("{range} at {scale}, glass: {glass}, pinned: {pinned}");
                    if pinned {
                        let at = w.win.pointer.unwrap();
                        w.event(Event::MouseDown { x: at.0, y: at.1 });
                        w.event(Event::MouseUp { x: at.0, y: at.1 });
                        while w.answer() {}
                        w.check(&what, false);
                    }
                    // The first move finds no picture kept; the edges; both sides of the pointer;
                    // a gap; and places that fall between pixels.
                    w.win.mouse_leave();
                    w.win.dirty = true;
                    w.check(&what, false);
                    w.over(0.5);
                    w.check(&what, false);
                    let parts = [0.0, 0.003, 0.997, 0.9999, 0.3, 0.31, 0.25, 0.6, 0.1];
                    let between = (0..12).map(|i| (i as f32 * 0.6180339).fract());
                    for part in parts.into_iter().chain(between) {
                        let (hot, hover) = (w.win.ui.hot, w.win.screen.over(content(w.size)));
                        w.over(part);
                        // Onto or off the mark of the pinned moment all is drawn.
                        let same = hot == w.win.ui.hot && hover.is_some();
                        w.check(&format!("{what}, over {part}"), same);
                        if w.answer() {
                            // An icon of the list may have come with it.
                            let over = w.win.screen.over(content(w.size)).is_some();
                            w.check(&format!("{what}, answer for {part}"), over);
                        }
                    }
                }
                w.press("Return to live");
            }
            let (all, over) = w.count;
            println!("{scale}: {all} frames, {over} of them of the top layer");
            assert!(over > all / 2);
        }
        reset();
    }

    /// The tooltip stays glass when new values come, and in the moves of the mouse after that.
    #[test]
    fn a_tooltip_stays_glass_over_a_tick() {
        let mut w = Twins::new(1.0, true);
        w.over(0.4);
        w.win.draw(&mut w.used, w.size, false);
        assert!(!w.used.end() && w.used.has_glass(0));
        for i in 0..3 {
            w.t += 1;
            let row = Twins::row(w.t - 1).0;
            lock(&w.win.shared.live).ring.push_back(row);
            w.win.handle(WM_TICK, WPARAM(0), LPARAM(0));
            assert!(!w.win.draw(&mut w.used, w.size, false), "all of it");
            assert!(!w.used.end() && w.used.has_glass(0), "tick {i}");
            w.over(0.5 + i as f32 / 10.0);
            w.win.draw(&mut w.used, w.size, false);
            assert!(!w.used.end() && w.used.has_glass(0), "move {i}");
        }
        // Without a tooltip its memory is given back.
        w.win.mouse_leave();
        w.win.dirty = true;
        w.win.draw(&mut w.used, w.size, false);
        assert!(!w.used.end() && !w.used.has_glass(0));
        reset();
    }

    #[test]
    fn what_changes_more_draws_everything() {
        let mut w = Twins::new(1.0, false);
        let move_twice = |w: &mut Twins, what: &str| {
            w.over(0.4);
            w.check(what, false);
            w.over(0.7);
            w.check(what, true);
        };
        w.over(0.2);
        move_twice(&mut w, "coming in");
        // A tick, and one that changes nothing.
        w.t += 1;
        lock(&w.win.shared.live)
            .ring
            .push_back(Twins::row(w.t - 1).0);
        w.win.handle(WM_TICK, WPARAM(0), LPARAM(0));
        move_twice(&mut w, "tick");
        w.win.handle(WM_TICK, WPARAM(0), LPARAM(0));
        move_twice(&mut w, "tick without a row");
        w.win.run(THEME + 1);
        move_twice(&mut w, "theme");
        w.win.run(ACCENT + 1);
        move_twice(&mut w, "accent");
        for size in [(700.0, 959.0), (700.0, 640.0), DEFAULT] {
            w.size = size;
            for g in [&mut w.used, &mut w.full] {
                g.resize(size.0 as u32, size.1 as u32);
            }
            move_twice(&mut w, "size");
        }
        w.win.handle(WM_KILLFOCUS, WPARAM(0), LPARAM(0));
        move_twice(&mut w, "keyboard gone");
        // The focus mark lies over the graph and stays there.
        w.win.active = true;
        w.win.handle(WM_WIDGET, WPARAM(0x100), LPARAM(1));
        move_twice(&mut w, "focus mark");
        w.win.key(VK_LEFT.0, false, false, false);
        move_twice(&mut w, "pinned by key");
        w.win.ui.keyboard = false;
        // A menu over it.
        w.win.activate(COG);
        w.check("menu", false);
        w.over(0.5);
        w.check("under a menu", false);
        w.win.dismiss();
        w.check("menu closed", false);
        move_twice(&mut w, "after the menu");
        // Selecting a part to zoom to is on top as well.
        let at = w.win.pointer.unwrap();
        w.event(Event::MouseDown { x: at.0, y: at.1 });
        w.check("button down", false);
        for part in [0.7, 0.5, 0.2, 0.9] {
            w.over(part);
            w.check("select", true);
        }
        w.event(Event::MouseUp {
            x: at.0 + 90.0,
            y: at.1,
        });
        w.check("zoomed", false);
        // Dragging the slider is not.
        let slider = w.win.ui.widgets.iter().find(|w| w.name == "Range slider");
        let r = slider.unwrap().rect;
        let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        w.event(Event::MouseDown { x, y });
        w.check("slider", false);
        w.win.moved |= w.win.screen.on_event(&Event::MouseMove { x: x + 9.0, y });
        w.check("slider moves", false);
        w.event(Event::MouseUp { x: x + 9.0, y });
        // Away from it nothing is kept.
        w.over(0.5);
        w.check("back", false);
        w.over(0.6);
        w.check("back", true);
        w.win.mouse_leave();
        w.win.over = Some(Spot::Page);
        w.win.leave_screen();
        w.check("left", false);
        assert_eq!(w.win.screen.over(content(w.size)), None);
        reset();
    }

    #[test]
    fn a_panel_a_dialog_and_a_badge_leave_no_old_picture() {
        for (scale, glass) in [(1.0, false), (1.5, false), (1.0, true)] {
            let mut w = Twins::new(scale, glass);
            let twice = |w: &mut Twins, what: &str| {
                w.over(0.05);
                w.check(what, false);
                for part in [0.1, 0.2, 0.15] {
                    w.over(part);
                    w.check(what, true);
                }
            };
            twice(&mut w, "no panel");
            // With the tooltip and its line where the panel is going to be.
            w.over(0.9);
            w.check("right", true);
            w.win.open_panel(Panel::App(1));
            w.check("panel opened", false);
            twice(&mut w, "beside the panel");
            // The tooltip next to the panel, and the pointer over it.
            for part in [0.33, 0.34, 0.35, 0.36] {
                w.over(part);
                w.check("at the edge of the panel", true);
            }
            w.over(0.8);
            w.check("over the panel", false);
            twice(&mut w, "back on the page");
            w.win.open_panel(Panel::Cost);
            w.check("another panel", false);
            twice(&mut w, "beside the other panel");
            w.win.ask_user(Dialog {
                owner: 0,
                tag: 1,
                title: "Title".into(),
                text: "Text".into(),
                check: None,
                buttons: vec![("Cancel".into(), dialog::Look::Plain)],
            });
            w.check("dialog", false);
            w.over(0.3);
            w.check("under a dialog", false);
            w.win.answer(0);
            w.check("dialog closed", false);
            twice(&mut w, "after the dialog");
            w.win.close_panel(true);
            w.check("panel closed", false);
            twice(&mut w, "after the panel");
        }
        reset();
    }

    // --- Tests with real windows or pictures. Run them by hand. ---

    fn aware() {
        // SAFETY: plain call for this thread.
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    }

    fn picture(
        name: &str,
        size: (f32, f32),
        scale: u32,
        mode: Mode,
        set: impl FnOnce(&mut Window),
    ) {
        reset();
        update_saved(|s| s.mode = Some(mode));
        let mut win = Window::new(
            Shared::new(None),
            Make::only(Box::new(Fake::default())),
            Some(96),
        );
        win.active = true;
        let s = scale as f32 / 100.0;
        let (w, h) = ((size.0 * s) as u32, (size.1 * s) as u32);
        let mut g = Gfx::offscreen(w, h, 96.0 * s).expect("gfx");
        let zoomed = size.0 > 1000.0;
        win.frame(&mut g, size, zoomed);
        assert!(!g.end());
        set(&mut win);
        // Twice: a menu may be opened by the first.
        for _ in 0..2 {
            win.frame(&mut g, size, zoomed);
            assert!(!g.end());
        }
        let path = out_dir().join(format!("window-{name}.bmp"));
        g.save_bmp(&path);
        println!("{}", path.display());
    }

    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn window_visual() {
        let big = (1920.0, 1032.0);
        for (mode, m) in [(Mode::Light, "light"), (Mode::Dark, "dark")] {
            for scale in [100, 150] {
                picture(&format!("{m}-{scale}"), DEFAULT, scale, mode, |_| {});
            }
            picture(&format!("{m}-max"), big, 100, mode, |_| {});
            picture(&format!("{m}-cog"), DEFAULT, 100, mode, |w| {
                w.ui.focus = Some(COG);
                w.ui.keyboard = true;
                w.activate(COG);
            });
            picture(&format!("{m}-about"), DEFAULT, 100, mode, |w| {
                w.about = true;
            });
            picture(&format!("{m}-nav-focus"), DEFAULT, 100, mode, |w| {
                w.ui.focus = Some(NAV);
                w.ui.keyboard = true;
            });
            picture(&format!("{m}-hover-close"), MINIMUM, 100, mode, |w| {
                w.ui.hot = Some(CLOSE);
                w.ui.focus = Some(SEARCH_ID);
                for c in "Micro\u{65E5}\u{672C}".chars() {
                    w.tell_focus();
                    w.screen.on_event(&Event::Char(c));
                }
            });
        }
        for (mode, m) in [(Mode::Light, "light"), (Mode::Dark, "dark")] {
            picture(&format!("{m}-150-min"), MINIMUM, 150, mode, |_| {});
            picture(&format!("{m}-150-cog"), MINIMUM, 150, mode, |w| {
                w.activate(COG)
            });
        }
        for (mode, m) in [(Mode::Light, "light"), (Mode::Dark, "dark")] {
            for (name, size) in [("strip", DEFAULT), ("strip-min", MINIMUM)] {
                picture(&format!("{m}-{name}"), size, 100, mode, |w| {
                    w.make.ready = Page::ALL.to_vec();
                    w.shared.flags_waiting.store(2, Relaxed);
                    w.tell(&Notice::Flags(2));
                });
                picture(&format!("{m}-{name}-alert"), size, 100, mode, |w| {
                    w.make.ready = Page::ALL.to_vec();
                    w.shared.alerts_waiting.store(1, Relaxed);
                    w.tell(&Notice::Alert(Box::new(crate::recorder::NewAlert {
                        id: 1,
                        cause: crate::alerts::Cause::Crash,
                        title: "Video Editor crashed 3 times today".into(),
                        text: String::new(),
                        app: Some(1),
                        act: Some(crate::alerts::Act::Open),
                        more: 0,
                    })));
                });
            }
        }
        picture("light-sort", DEFAULT, 100, Mode::Light, |w| {
            w.activate(SORT);
        });
        picture("contrast-cog", MINIMUM, 100, Mode::Light, |w| {
            contrast_theme(&mut w.theme, |i| {
                Color(match i {
                    COLOR_WINDOWTEXT => 0xFFFF_FFFF,
                    COLOR_HIGHLIGHT => 0xFF1A_EBFF,
                    _ => 0xFF00_0000,
                })
            });
            w.ui.focus = Some(COG);
            w.ui.keyboard = true;
            w.activate(COG);
        });
        assert!(Path::new(&out_dir()).is_dir());
    }

    fn open_test(shared: &Arc<Shared>, fake: Fake) -> HWND {
        let hwnd =
            open_with(shared.clone(), Make::only(Box::new(fake)), None, false).expect("window");
        pump();
        hwnd
    }

    fn send(hwnd: HWND, msg: u32, wp: usize, lp: isize) -> isize {
        // SAFETY: plain call to a window of this thread.
        unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wp)), Some(LPARAM(lp))) }.0
    }

    /// A window with the real Monitor and ten minutes of history, for what needs a desktop.
    fn open_monitor() -> HWND {
        aware();
        reset();
        let shared = Shared::new(None);
        lock(&shared.live)
            .ring
            .extend((0..300).map(|t| Twins::row(1_800_000_000 + t).0));
        let make = Make {
            panel: Box::new(super::layers::panel),
            ..Make::only(Box::new(Monitor::new(shared.clone())))
        };
        open_with(shared, make, None, false).expect("window")
    }

    /// Glass over a made-up desktop with a white and a dark window behind the edges of ours.
    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn glass_visual() {
        let modes = [(Mode::Dark, "dark"), (Mode::Light, "light")];
        for ((mode, m), scale) in modes.into_iter().flat_map(|m| [(m, 1.0), (m, 1.5)]) {
            let size = (853.0, 760.0);
            let shared = Shared::new(None);
            lock(&shared.live)
                .ring
                .extend((0..300).map(|t| Twins::row(1_800_000_000 + t).0));
            let make = Make {
                ready: Page::ALL.to_vec(),
                panel: Box::new(super::layers::panel),
                ..Make::only(Box::new(Monitor::new(shared.clone())))
            };
            let mut win = Window::new(shared, make, Some((96.0 * scale) as u32));
            win.mode = mode;
            (win.active, win.glass, win.clear) = (true, true, true);
            win.theme = theme::resolve(mode, Accent::Teal).on_glass();
            let (w, h) = ((size.0 * scale) as u32, (size.1 * scale) as u32);
            let mut g = Gfx::offscreen_clear(w, h, 96.0 * scale).expect("gfx");
            let desktop = testutil::desktop(w as usize, h as usize, win.theme.dark);
            let mut save = |win: &mut Window, what: &str| {
                for _ in 0..3 {
                    win.dirty = true;
                    win.draw(&mut g, size, false);
                    assert!(!g.end());
                }
                g.lay_over(&desktop);
                g.save_bmp(&out_dir().join(format!("glass-{m}-{:.0}-{what}.bmp", scale * 100.0)));
            };
            save(&mut win, "rest");
            win.mouse_move(450.0, 260.0);
            save(&mut win, "tooltip");
            win.mouse_move(30.0, 130.0);
            win.open_panel(Panel::App(1));
            save(&mut win, "panel");
            let items = [
                MenuItem::new("End", 1).icon("close"),
                MenuItem::new("Efficiency mode", 2),
                MenuItem::separator(),
                MenuItem::new("Below normal", 3).checked(true),
                MenuItem::new("Open file location", 4),
                MenuItem::new("Properties", 5).disabled("why"),
            ];
            win.ui.open_menu(Menu {
                owner: 9,
                anchor: rect(420.0, 200.0, 100.0, 28.0),
                items: items.into(),
            });
            win.ui.focus = Some(crate::ui::widgets::MENU_IDS + 1);
            save(&mut win, "menu");
            win.ui.close_menu();
            win.ask_user(Dialog {
                owner: 0,
                tag: 1,
                title: "End \u{201C}Google Chrome\u{201D}?".into(),
                text: "All 24 of its processes end. What is not saved is lost.".into(),
                check: Some("Do not ask again"),
                buttons: vec![
                    ("Cancel".into(), dialog::Look::Plain),
                    ("End".into(), dialog::Look::Danger),
                ],
            });
            (win.ui.keyboard, win.checked) = (true, true);
            save(&mut win, "dialog");
        }
    }

    /// What Windows shows of a window: its size, and its pixels, blue first.
    fn shown(hwnd: HWND) -> (usize, usize, Vec<u8>) {
        #[link(name = "user32")]
        extern "system" {
            fn PrintWindow(hwnd: HWND, hdc: HDC, flags: u32) -> BOOL;
        }
        const CLIENT_AND_FULL_CONTENT: u32 = 1 | 2;
        let mut r = RECT::default();
        // SAFETY: plain calls; the DC belongs to `g` and outlives its use.
        unsafe {
            GetClientRect(hwnd, &mut r).unwrap();
            let g = Gfx::offscreen(r.right as u32, r.bottom as u32, 96.0).unwrap();
            assert!(PrintWindow(hwnd, g.hdc(), CLIENT_AND_FULL_CONTENT).as_bool());
            (r.right as usize, r.bottom as usize, g.drawn().to_vec())
        }
    }

    /// The real window, as the compositor puts it together over a color we know. Only that the
    /// desktop is blurred cannot be seen here: that is `pc_glass`.
    #[test]
    #[ignore = "opens a window, and needs transparency on and Windows 11"]
    fn windows_puts_the_ground_under_the_glass() {
        let hwnd = open_monitor();
        for dark in [true, false] {
            let mode = if dark { Mode::Dark } else { Mode::Light };
            update_saved(|s| s.mode = Some(mode));
            send(hwnd, WM_SETTINGCHANGE, 0, 0);
            pump();
            for behind in [[200, 120, 60], [255, 255, 255], [0, 0, 0]] {
                let win = state(hwnd).unwrap();
                let ground = win.borrow();
                ground
                    .ground
                    .as_ref()
                    .expect("glass")
                    .set_behind(behind, dark);
                drop(ground);
                for _ in 0..30 {
                    pump();
                    std::thread::sleep(Duration::from_millis(10));
                }
                let (w, h, px) = shown(hwnd);
                let scale = win.borrow().scale();
                // Low in the rail, between Events and Settings, where nothing is drawn.
                let (x, y) = ((10.0 * scale) as usize, h / 2);
                let got = &px[(y * w + x) * 4..][..3];
                let theme = theme::resolve(mode, Accent::Teal).on_glass();
                let (top, bottom) = theme.ground_tint();
                let through = theme::through_glass(behind, true, dark);
                let part = |c: Color, at: u32| f64::from(c.0 >> at & 0xFF);
                for (i, at) in [(2, 16), (1, 8), (0, 0)] {
                    let cover = (part(top, 24) + part(bottom, 24)) / 2.0 / 255.0;
                    let tint = (part(top, at) + part(bottom, at)) / 2.0;
                    let want = tint * cover + f64::from(through[2 - i]) * (1.0 - cover);
                    let off = (f64::from(got[i]) - want).abs();
                    assert!(
                        off < 6.0,
                        "{behind:?}, dark {dark}: {got:?}, {i} should be {want}"
                    );
                }
                println!("{behind:?}, dark {dark}: {got:?}");
            }
        }
        // Without glass nothing of it is left, and nothing shows through; then back again.
        let force = |glass: bool| {
            let win = state(hwnd).unwrap();
            let mut win = win.borrow_mut();
            win.looked = Some(Instant::now() + Duration::from_secs(60));
            win.set_glass(glass);
            win.dirty = true;
        };
        // SAFETY: plain call.
        let child = || unsafe { GetWindow(hwnd, GW_CHILD) }.is_ok();
        for (glass, rail) in [(false, [0xFE, 0xFB, 0xFD]), (true, [202, 201, 206])] {
            force(glass);
            send(hwnd, WM_TICK, 0, 0);
            if let Some(ground) = &state(hwnd).unwrap().borrow().ground {
                ground.set_behind([0, 0, 0], false);
            }
            for _ in 0..30 {
                pump();
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(child(), glass);
            let (w, h, px) = shown(hwnd);
            let got = &px[(h / 2 * w + 10) * 4..][..3];
            println!("glass {glass}: {got:?}");
            let off = got.iter().zip(rail).map(|(a, b)| a.abs_diff(b)).max();
            assert!(off < Some(12), "glass {glass}: {got:?}");
        }
        Window::close(hwnd);
    }

    /// For the user to look at: the window as it is, for 20 seconds, with the panel sliding.
    #[test]
    #[ignore = "opens a window on the desktop for 20 s: run it by hand"]
    fn pc_glass() {
        let hwnd = open_monitor();
        for second in 0..20 {
            let start = Instant::now();
            {
                let state = state(hwnd).unwrap();
                let mut win = state.borrow_mut();
                match second % 5 {
                    3 => _ = win.open_panel(Panel::App(1)),
                    0 => win.close_panel(true),
                    _ => {}
                }
            }
            send(hwnd, WM_TICK, 0, 0);
            while start.elapsed() < Duration::from_secs(1) {
                pump();
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        Window::close(hwnd);
    }

    /// A long name once stuck out of its item.
    #[test]
    fn names_fit_into_the_rail() {
        let room = RAIL_W - 2.0 * RAIL_EDGE - 8.0;
        for zoom in [100.0, 125.0, 150.0, 200.0] {
            let mut g = Gfx::offscreen(100, 100, 96.0 * zoom / 100.0).unwrap();
            let names = Page::ALL.map(|p| p.name());
            for name in names.into_iter().chain(["Run", "Settings"]) {
                let w = g.text_width(name, font(11, 500));
                assert!(w <= room, "{name} is {w} wide at {zoom}%, there is {room}");
            }
        }
    }

    /// Plan test 5.
    #[test]
    #[ignore = "opens windows and measures memory"]
    fn window_memory() {
        aware();
        reset();
        let shared = Shared::new(None);
        let report = |what: &str| {
            let (m, (gdi, user)) = (memory(), gui_objects());
            println!(
                "{what}: {:.2} MB private bytes, {:.2} MB private working set, {gdi} GDI, {user} USER",
                mb(m.private),
                mb(m.private_ws)
            );
            (mb(m.private), mb(m.private_ws), gdi, user)
        };
        report("before the first window");
        let mut closed = Vec::new();
        for round in 1..=20 {
            let hwnd = open_test(&shared, Fake::default());
            for _ in 0..5 {
                send(hwnd, WM_TICK, 0, 0);
                send(hwnd, WM_WIDGET, COG as usize, 0);
                pump();
                send(hwnd, WM_WIDGET, ABOUT as usize, 0);
                pump();
            }
            if round == 1 || round == 20 {
                report(&format!("open {round:2}"));
            }
            Window::close(hwnd);
            pump();
            assert!(OPEN.with(|open| open.borrow().is_none()));
            closed.push(report(&format!("closed {round:2}")));
        }
        assert_eq!(
            Arc::strong_count(&shared),
            1,
            "nothing holds the shared state"
        );
        let (first, last) = (closed[0], closed[19]);
        assert!(last.2.abs_diff(first.2) <= 2 && last.3.abs_diff(first.3) <= 2);
        // The first few closes fill caches inside Windows' own libraries, as in `gfx_memory`.
        // After that it is flat, also over 300 rounds.
        let level = |rounds: &[(f64, f64, u32, u32)]| {
            (
                median(rounds.iter().map(|r| r.0).collect()),
                median(rounds.iter().map(|r| r.1).collect()),
            )
        };
        let (early, late) = (level(&closed[5..12]), level(&closed[13..]));
        println!("median after closing 6 to 12 and 14 to 20: {early:.2?}, {late:.2?}");
        assert!(late.0 - early.0 < 0.5, "private bytes climb");
        assert!(late.1 - early.1 < 0.5, "private working set climbs");
    }

    /// The Monitor screen with a made-up panel of 30 rows, opened and closed 200 times.
    #[test]
    #[ignore = "opens a window"]
    fn panel_memory() {
        aware();
        reset();
        motion::hold_still();
        let shared = Shared::new(None);
        lock(&shared.live)
            .ring
            .extend((0..300).map(|t| Twins::row(1_800_000_000 + t).0));
        let make = Make {
            panel: Box::new(super::layers::panel),
            ..Make::only(Box::new(Monitor::new(shared.clone())))
        };
        let hwnd = open_with(shared, make, None, false).expect("window");
        pump();
        let now = |what: &str| {
            let (m, (gdi, user)) = (memory(), gui_objects());
            let (all, set) = (mb(m.private), mb(m.private_ws));
            println!("{what}: {all:.2} MB private bytes, {set:.2} MB private working set, {gdi} GDI, {user} USER");
            (all, gdi, user)
        };
        let act = |f: &dyn Fn(&mut Window)| {
            f(&mut state(hwnd).unwrap().borrow_mut());
            // SAFETY: plain call to a window of this thread.
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            pump();
        };
        now("window open");
        let round = || {
            act(&|w| _ = w.open_panel(Panel::App(1)));
            assert!(with_ui(hwnd, |ui| ui.get(PANEL_CLOSE).is_some()).unwrap());
            act(&|w| w.close_panel(true));
        };
        act(&|w| _ = w.open_panel(Panel::App(1)));
        now("panel open");
        act(&|w| w.close_panel(true));
        // Any 2000 frames fill caches of Windows' own libraries by some MB. Then it is flat, also
        // over 1200 rounds.
        (0..2000).for_each(|_| act(&|w| w.dirty = true));
        (0..200).for_each(|_| round());
        let before = now("closed 200 times");
        (0..200).for_each(|_| round());
        let after = now("closed 400 times");
        assert_eq!((after.1, after.2), (before.1, before.2));
        assert!(after.0 - before.0 < 1.5, "private bytes climb");
        Window::close(hwnd);
    }

    #[test]
    #[ignore = "opens windows"]
    fn language_reopens_in_place() {
        aware();
        reset();
        let shared = Shared::new(None);
        let open = || open_with(shared.clone(), Make::all(), None, false).expect("window");
        let hwnd = open();
        pump();
        let place = place_of(hwnd);
        change(hwnd, |win| {
            win.go(Page::Events);
            win.open_panel(Panel::Settings);
            win.ui.keyboard = true;
        });
        pump();
        assert!(Window::remember(hwnd));
        Window::close(hwnd);
        let hwnd = open();
        pump();
        assert_eq!(place_of(hwnd), place);
        let state = state(hwnd).unwrap();
        let win = state.borrow();
        assert_eq!(win.page, Page::Events);
        assert_eq!(win.owner_of_panel(), Some(Panel::Settings.owner()));
        let focused = win.ui.focus.and_then(|id| win.ui.get(id));
        let focused = focused.map(|w| (w.name.clone(), w.selected));
        assert_eq!(focused, Some(("Language: Like Windows".into(), true)));
        drop(win);
        // What the next window is, is its own affair again.
        Window::close(hwnd);
        let hwnd = open();
        pump();
        assert_eq!(state_of_panel(hwnd), None);
        Window::close(hwnd);
    }

    fn state_of_panel(hwnd: HWND) -> Option<u8> {
        state(hwnd).unwrap().borrow().owner_of_panel()
    }

    #[test]
    #[ignore = "opens windows"]
    fn window_behaves() {
        aware();
        reset();
        // SAFETY: plain calls on windows of this thread, with pointers to locals.
        unsafe {
            let front = GetForegroundWindow();
            let shared = Shared::new(None);
            let fake = Fake::default();
            let log = fake.log.clone();
            let hwnd = open_test(&shared, fake);
            let dpi = GetDpiForWindow(hwnd);
            let f = frame_px(dpi);
            let info = monitor_info(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST));
            let rects = || {
                let (mut outer, mut client) = (RECT::default(), RECT::default());
                GetWindowRect(hwnd, &mut outer).unwrap();
                GetClientRect(hwnd, &mut client).unwrap();
                (outer, client)
            };
            let (outer, client) = rects();
            println!("dpi {dpi}, frame {f}, window {outer:?}, client {client:?}");
            assert_eq!(client.bottom, outer.bottom - outer.top - f);
            assert_eq!(client.right, outer.right - outer.left - 2 * f);
            let mut seen = RECT::default();
            let size = size_of::<RECT>() as u32;
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&raw mut seen).cast(),
                size,
            )
            .unwrap();
            println!("visible {seen:?}");
            assert_eq!(seen.top, outer.top);

            // Smaller than allowed.
            let flags = SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE;
            SetWindowPos(hwnd, None, 0, 0, 50, 50, flags).unwrap();
            let (outer, _) = rects();
            let (w, h) = window_size(MINIMUM, dpi);
            assert_eq!((outer.right - outer.left, outer.bottom - outer.top), (w, h));

            // Maximized: exactly the work area is client area.
            send(hwnd, WM_SYSCOMMAND, SC_MAXIMIZE as usize, 0);
            pump();
            assert!(IsZoomed(hwnd).as_bool());
            let (outer, client) = rects();
            let mut corner = POINT::default();
            let _ = ClientToScreen(hwnd, &mut corner);
            println!("maximized: window {outer:?}, client {client:?} at {corner:?}");
            println!("work area {:?}", info.rcWork);
            assert_eq!((corner.x, corner.y), (info.rcWork.left, info.rcWork.top));
            assert_eq!(client.right, info.rcWork.right - info.rcWork.left);
            // A taskbar that hides itself takes nothing from the work area, only this line.
            let line = info.rcWork.bottom - info.rcWork.top - client.bottom;
            assert!(line == 0 || (line == 2 && info.rcWork.bottom == info.rcMonitor.bottom));
            assert!(place_of(hwnd).unwrap().max);
            send(hwnd, WM_SYSCOMMAND, SC_RESTORE as usize, 0);
            pump();
            assert!(!IsZoomed(hwnd).as_bool());

            // The maximize button answers as one, for the snap layouts, and works when clicked.
            let at = |x: i32, y: i32| (y as isize) << 16 | (x as u16) as isize;
            let (outer, _) = rects();
            let px = |v: f32| (v * dpi as f32 / 96.0) as i32;
            let (x, y) = (outer.right - f - px(72.0), outer.top + px(20.0));
            assert_eq!(send(hwnd, WM_NCHITTEST, 0, at(x, y)), HTMAXBUTTON as isize);
            send(hwnd, WM_NCLBUTTONDOWN, HTMAXBUTTON as usize, at(x, y));
            let (cx, cy) = (x - outer.left - f, y - outer.top);
            send(hwnd, WM_LBUTTONUP, 0, at(cx, cy));
            pump();
            assert!(IsZoomed(hwnd).as_bool(), "a click on maximize");
            send(hwnd, WM_NCLBUTTONDBLCLK, HTCAPTION as usize, at(200, 10));
            pump();
            assert!(!IsZoomed(hwnd).as_bool(), "a double click on the title bar");

            // Messages in odd places: a drag cut off, a menu closed by a resize, Alt alone.
            log.borrow_mut().clear();
            let (x, y) = (px(300.0), px(200.0));
            send(hwnd, WM_LBUTTONDOWN, 1, at(x, y));
            send(hwnd, WM_CANCELMODE, 0, 0);
            assert_eq!(log.borrow().last(), Some(&Event::MouseLeave));
            send(hwnd, WM_WIDGET, COG as usize, 0);
            pump();
            assert!(with_ui(hwnd, |ui| ui.menu.is_some()).unwrap());
            SetWindowPos(hwnd, None, 0, 0, w + 90, h + 90, flags).unwrap();
            assert!(!with_ui(hwnd, |ui| ui.menu.is_some()).unwrap());
            assert_eq!(send(hwnd, WM_SYSCOMMAND, SC_KEYMENU as usize, 0), 0);
            assert_ne!(send(hwnd, WM_GETOBJECT, 0, -25), 0, "UI Automation");
            for msg in [
                WM_DISPLAYCHANGE,
                WM_SETTINGCHANGE,
                WM_THEMECHANGED,
                WM_QUERY_DONE,
                WM_TICK,
            ] {
                send(hwnd, msg, 0, 0);
                pump();
            }
            // Another scale: Windows gives the new rectangle.
            let to = bounds(100, 100, 1200, 1000);
            send(hwnd, WM_DPICHANGED, 144 << 16 | 144, &raw const to as isize);
            assert_eq!(rects().0, to);
            // Every key, and every kind of mouse message at the edges.
            for vk in 1..255usize {
                if vk != usize::from(VK_CAPITAL.0) {
                    send(hwnd, WM_KEYDOWN, vk, 0);
                    send(hwnd, WM_KEYUP, vk, 0);
                }
            }
            for c in 0..=0xFFFFusize {
                send(hwnd, WM_CHAR, c, 0);
            }
            pump();
            // Closed from inside, while the menu is open.
            assert!(IsWindow(Some(hwnd)).as_bool());
            send(hwnd, WM_WIDGET, COG as usize, 0);
            send(hwnd, WM_SYSCOMMAND, SC_CLOSE as usize, 0);
            pump();
            assert!(!IsWindow(Some(hwnd)).as_bool());
            assert!(OPEN.with(|open| open.borrow().is_none()));
            assert!(with_ui(hwnd, |_| ()).is_none());
            Window::close(hwnd);
            assert_eq!(GetForegroundWindow(), front, "the focus was taken");
        }
    }

    /// The saved position is used, an unchanged one is not written again.
    #[test]
    #[ignore = "opens windows"]
    fn window_remembers_its_place() {
        aware();
        reset();
        let shared = Shared::new(None);
        let (tx, rx) = channel();
        shared.writer.set(tx).ok().unwrap();
        let answer = shared.clone();
        let writer = std::thread::spawn(move || {
            let mut stored = Vec::new();
            for msg in rx {
                match msg {
                    WriterMsg::Query(Query::Setting(key), id) => {
                        let value = (key == PLACE_KEY).then(|| "90 80 800 700 96 0".to_string());
                        lock(&answer.replies).push((id, Reply::Setting(value)));
                    }
                    WriterMsg::Setting(key, value) => stored.push((key, value)),
                    _ => break,
                }
            }
            stored
        });
        let hwnd = open_test(&shared, Fake::default());
        send(hwnd, WM_QUERY_DONE, 0, 0); // in case the answer came after the window
        let p = place_of(hwnd).unwrap();
        println!("opened at {p:?}");
        assert_eq!((p.x, p.y), (90, 80));
        assert_eq!(p.w, 800 * p.dpi as i32 / 96);
        Window::close(hwnd);
        // Again, now from memory, and moved this time.
        let hwnd = open_test(&shared, Fake::default());
        assert_eq!(place_of(hwnd), Some(p));
        let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
        // SAFETY: plain call.
        unsafe { SetWindowPos(hwnd, None, 120, 90, 0, 0, flags) }.unwrap();
        Window::close(hwnd);
        shared.writer.get().unwrap().send(WriterMsg::Stop).unwrap();
        let moved = Place { x: 120, y: 90, ..p };
        assert_eq!(
            writer.join().unwrap(),
            [(PLACE_KEY.to_string(), moved.save())],
            "written once, for the move"
        );
        reset();
    }
}
