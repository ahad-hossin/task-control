//! Per-frame widget list, hit test, focus, menu, text box. T14.
//!
//! IDs: a screen numbers its widgets below `WINDOW_IDS`, the window uses the rest. The same
//! split holds for actions. A widget keeps its ID for as long as it means the same thing.
//! Which screen has which numbers is in `screens.rs`.

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VIRTUAL_KEY, VK_A, VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_HOME, VK_LEFT, VK_RIGHT, VK_UP, VK_V,
};

use crate::model::Measure;
use crate::ui::appicons::AppIcons;
use crate::ui::gfx::{Align, Font, Gfx, Rect};
use crate::ui::kit::faded;
use crate::ui::motion::{self, Animated};
use crate::ui::theme::{Color, Theme};

/// First ID and first action number of the window itself.
pub const WINDOW_IDS: u32 = 0xFFFF_0000;
/// ID of a screen's search box: Ctrl+F moves the focus to it.
pub const SEARCH_ID: u32 = 1;
/// ID of the first row of the open menu; the others follow.
pub(super) const MENU_IDS: u32 = 0xFFFF_1000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Button,
    Tab,
    /// One of several of which one is chosen. Next to each other they work as one, as tabs do.
    Radio,
    ListItem,
    Edit,
    /// `value` is where it stands. The screen moves it, by mouse and keys.
    Slider,
    MenuItem,
    Text,
    /// A switch or a check box: `selected` is its state.
    Switch,
    /// The graph; its current value is the name.
    Image,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Widget {
    /// Stable across frames; 0 is reserved for the window itself.
    pub id: u32,
    pub rect: Rect,
    pub role: Role,
    pub name: String,
    pub value: String,
    /// Command the window runs when the widget is activated; 0 is none.
    pub action: u32,
    pub enabled: bool,
    /// The active tab, the checked menu row, the current page.
    pub selected: bool,
    /// `Some` for a button that opens a menu. `Ui::add` sets it to true while its menu is open.
    pub expanded: Option<bool>,
    /// Tab and the arrow keys stop here, if it can be used at all. False for what a list row has
    /// besides itself, such as its menu button: only mouse and screen reader get there.
    pub tab: bool,
}

impl Widget {
    /// An enabled widget without a value, action or state.
    pub fn new(id: u32, role: Role, rect: Rect, name: impl Into<String>) -> Widget {
        Widget {
            id,
            rect,
            role,
            name: name.into(),
            value: String::new(),
            action: 0,
            enabled: true,
            selected: false,
            expanded: None,
            tab: true,
        }
    }

    /// True for what the keyboard can reach: anything enabled that does something.
    pub fn focusable(&self) -> bool {
        self.enabled
            && (self.action != 0 || matches!(self.role, Role::Edit | Role::ListItem | Role::Slider))
    }
}

/// Input passed from the window to the screen. Points are DIPs in the window, like `Rect`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Event {
    MouseMove {
        x: f32,
        y: f32,
    },
    MouseDown {
        x: f32,
        y: f32,
    },
    MouseUp {
        x: f32,
        y: f32,
    },
    /// The pointer left the screen's area, or a drag was cut off: no `MouseUp` follows.
    MouseLeave,
    /// `delta` is in notches, positive away from the user.
    Wheel {
        x: f32,
        y: f32,
        delta: f32,
    },
    /// Virtual key code.
    Key {
        vk: u16,
        ctrl: bool,
        shift: bool,
    },
    /// Also sent for Ctrl when the window loses the keyboard, so nothing waits for it forever.
    KeyUp {
        vk: u16,
    },
    /// A typed character, never a control character. Sent only while an `Edit` has the focus.
    Char(char),
    /// The widget with the keyboard focus changed. Sent before any key goes to the new one.
    Focus(Option<u32>),
    /// A widget's `action` was run.
    Action(u32),
    /// The menu of a widget is wanted, by a right click at the point or by keyboard, which gives
    /// the lower left corner of the widget. `id` is 0 where there is no widget. The mouse has
    /// put the focus on the widget before.
    Context {
        id: u32,
        x: f32,
        y: f32,
    },
    /// Show only what belongs to this app. For a page, after `Cmd::Filter`.
    Filter(u32),
    /// Show this measure at this time. For Monitor, after `Cmd::Moment`.
    Moment {
        t: i64,
        measure: Measure,
    },
    /// The dialog with this tag was closed with the button of this number; 0 is Cancel.
    Answer {
        tag: u32,
        button: u8,
        checked: bool,
    },
    /// A new row is in the live ring.
    Tick,
    /// A thread has something new. Replies do not come this way, but to `Screen::on_reply`.
    QueryDone,
}

/// True when the point is inside `r`.
pub fn inside(r: Rect, x: f32, y: f32) -> bool {
    x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h
}

/// The widgets of the current frame. Serves hit testing, focus order and the screen reader tree.
#[derive(Default)]
pub struct Ui {
    pub widgets: Vec<Widget>,
    /// ID of the focused widget.
    pub focus: Option<u32>,
    /// ID of the widget under the pointer, for hover colors.
    pub hot: Option<u32>,
    /// ID of the widget the mouse button is down on.
    pub down: Option<u32>,
    /// Hover of the widget under the pointer now, and of the one it left last.
    glow: (Option<u32>, Animated),
    cool: (Option<u32>, Animated),
    /// What `eased` was asked for, and whether that was in this frame.
    pub(super) eased: Vec<(u32, Animated, bool)>,
    /// The keyboard was used last, so the focus mark is shown.
    pub keyboard: bool,
    /// The open menu. Set it with `open_menu`.
    pub menu: Option<Menu>,
    /// The icons of apps, for all screens.
    pub icons: AppIcons,
    /// Title and text of the dialog in front, for the screen reader; else empty.
    pub dialog: String,
    /// What the strip over the page says, or what a page has to tell by itself, for the screen
    /// reader; else empty. It is read once, when it changes. It stays while it is behind a menu or
    /// dialog.
    pub strip: String,
    /// Widgets before this one are behind a menu or card and take no input.
    modal: usize,
    /// Outline of that menu or card.
    front: Rect,
}

impl Ui {
    /// How far the look of `id` has gone: 0 at rest, 1 under the pointer, 2 pressed.
    pub fn heat(&self, id: u32) -> f32 {
        let part = |(at, a): (Option<u32>, Animated)| {
            let mut a = a;
            (at == Some(id)).then(|| a.value())
        };
        if !motion::on() {
            let under = self.hot == Some(id);
            return f32::from(u8::from(under) + u8::from(under && self.down == self.hot));
        }
        part(self.glow).or_else(|| part(self.cool)).unwrap_or(0.0)
    }

    /// `to`, or on the way there from what it was: for a switch, a mark, or a row that opens. `id`
    /// says whose number it is, and is any that is used for one number only. The first time it is
    /// there at once.
    pub fn eased(&mut self, id: u32, to: f32) -> f32 {
        let at = self.eased.iter().position(|e| e.0 == id);
        let at = at.unwrap_or_else(|| {
            self.eased.push((id, Animated::new(to), true));
            self.eased.len() - 1
        });
        let (_, value, seen) = &mut self.eased[at];
        *seen = true;
        if value.target() != to {
            value.go(to, motion::FOLLOW);
        }
        value.value()
    }

    /// Takes over what is under the pointer now, for `heat`.
    fn warm(&mut self) {
        if self.hot != self.glow.0 {
            let new = match self.cool.0 == self.hot {
                true => self.cool.1,
                false => Animated::new(0.0),
            };
            let mut old = std::mem::replace(&mut self.glow, (self.hot, new));
            old.1.go(0.0, motion::FEEDBACK);
            self.cool = old;
        }
        if self.hot.is_some() {
            let to = if self.down == self.hot { 2.0 } else { 1.0 };
            if self.glow.1.target() != to {
                self.glow.1.go(to, motion::FEEDBACK);
            }
        }
    }

    /// Starts a new frame. Focus and the open menu stay.
    pub fn begin(&mut self) {
        self.warm();
        self.eased.retain_mut(|e| std::mem::take(&mut e.2));
        self.widgets.clear();
        self.icons.begin();
        self.dialog.clear();
        self.strip.clear();
        self.modal = 0;
    }

    /// Runs `draw` for something that is only seen any more: its widgets are thrown away, and what
    /// lies behind it can be used.
    pub(super) fn only_drawn(&mut self, draw: impl FnOnce(&mut Ui)) {
        let (len, modal, front) = (self.widgets.len(), self.modal, self.front);
        draw(self);
        self.widgets.truncate(len);
        self.dialog.clear();
        (self.modal, self.front) = (modal, front);
    }

    /// Everything added from here on is in front, inside `r`, and takes all input until the
    /// next frame.
    pub fn begin_modal(&mut self, r: Rect) {
        self.modal = self.widgets.len();
        self.front = r;
    }

    /// True when the point is inside the menu or card in front.
    pub fn in_front(&self, x: f32, y: f32) -> bool {
        inside(self.front, x, y)
    }

    /// The widgets that can be used now: all of them, or only those of the menu or card in front.
    pub fn active(&self) -> &[Widget] {
        &self.widgets[self.modal.min(self.widgets.len())..]
    }

    /// Something is in front of what was added since `from`, at `r`: what lies under it is gone,
    /// and what lies partly under it ends there. For a panel, which covers the right part.
    pub fn cover(&mut self, from: usize, r: Rect) {
        let mut i = 0;
        self.widgets.retain_mut(|w| {
            i += 1;
            let apart = w.rect.x + w.rect.w <= r.x
                || w.rect.x >= r.x + r.w
                || w.rect.y + w.rect.h <= r.y
                || w.rect.y >= r.y + r.h;
            if i <= from || apart {
                return true;
            }
            w.rect.w = r.x - w.rect.x;
            w.rect.w > 0.0
        });
    }

    /// Cuts what was added since `from` at the upper and lower edge of `view`. What is outside
    /// stays with no height: Tab goes there, and then it is scrolled into view.
    pub fn cut(&mut self, from: usize, view: Rect) {
        for w in &mut self.widgets[from..] {
            let top = w.rect.y.clamp(view.y, view.y + view.h);
            let bottom = (w.rect.y + w.rect.h).clamp(view.y, view.y + view.h);
            (w.rect.y, w.rect.h) = (top, bottom - top);
        }
    }

    pub fn add(&mut self, mut w: Widget) {
        if w.expanded.is_some() {
            w.expanded = Some(self.menu.as_ref().is_some_and(|m| m.owner == w.id));
        }
        self.widgets.push(w);
    }

    pub fn get(&self, id: u32) -> Option<&Widget> {
        self.active().iter().find(|w| w.id == id)
    }

    /// The widget that has the focus, if it is in this frame and can be used.
    pub fn focused(&self) -> Option<&Widget> {
        self.focus.and_then(|id| self.get(id))
    }

    /// ID of the topmost widget at the point.
    pub fn hit(&self, x: f32, y: f32) -> Option<u32> {
        let at = |w: &&Widget| inside(w.rect, x, y);
        self.active().iter().rev().find(at).map(|w| w.id)
    }

    /// Where Tab stops: every usable widget, but only one for a row of tabs or a list,
    /// whose other members are reached with the arrow keys.
    fn stops(&self) -> Vec<u32> {
        let mut stops: Vec<&Widget> = Vec::new();
        for w in self.active().iter().filter(|w| w.focusable() && w.tab) {
            let grouped = matches!(w.role, Role::Tab | Role::Radio | Role::ListItem);
            match stops.last_mut() {
                Some(last) if grouped && together(last, w) => {
                    let better = |w: &Widget| (self.focus == Some(w.id), w.selected);
                    if better(w) > better(last) {
                        *last = w;
                    }
                }
                _ => stops.push(w),
            }
        }
        stops.iter().map(|w| w.id).collect()
    }

    pub fn focus_next(&mut self) {
        let stops = self.stops();
        let at = stops.iter().position(|id| Some(*id) == self.focus);
        let next = at.map_or(0, |i| (i + 1) % stops.len());
        self.focus = stops.get(next).copied();
        self.keyboard = true;
    }

    pub fn focus_prev(&mut self) {
        let stops = self.stops();
        let at = stops.iter().position(|id| Some(*id) == self.focus);
        let last = stops.len().saturating_sub(1);
        let prev = at.map_or(last, |i| if i == 0 { last } else { i - 1 });
        self.focus = stops.get(prev).copied();
        self.keyboard = true;
    }

    /// Arrow keys, Home and End inside a row of tabs, a list or a menu. True when it was one of
    /// those keys for the focused widget and the focus moved.
    pub fn arrow(&mut self, vk: u16) -> bool {
        let Some(role) = self
            .focused()
            .map(|w| w.role)
            .or(self.menu.as_ref().map(|_| Role::MenuItem))
        else {
            return false;
        };
        let (back, forth) = match role {
            Role::Tab | Role::Radio => (VK_LEFT, VK_RIGHT),
            Role::ListItem | Role::MenuItem => (VK_UP, VK_DOWN),
            _ => return false,
        };
        // The run of neighbors with the same role that the focus is in; all rows of a menu.
        let usable = self.active().iter();
        let usable: Vec<&Widget> = usable.filter(|w| w.focusable() && w.tab).collect();
        let ids: Vec<u32> = usable
            .chunk_by(|a, b| together(a, b))
            .find(|run| match self.focused() {
                Some(f) => run.iter().any(|w| w.id == f.id),
                None => run[0].role == role,
            })
            .map(|run| run.iter().map(|w| w.id).collect())
            .unwrap_or_default();
        let Some(last) = ids.len().checked_sub(1) else {
            return false;
        };
        let at = ids.iter().position(|id| Some(*id) == self.focus);
        let wrap = role != Role::ListItem;
        let to = match VIRTUAL_KEY(vk) {
            VK_HOME => 0,
            VK_END => last,
            k if k == back => match at {
                Some(0) if !wrap => return false,
                Some(0) | None => last,
                Some(i) => i - 1,
            },
            k if k == forth => match at {
                Some(i) if i == last && !wrap => return false,
                Some(i) if i < last => i + 1,
                _ => 0,
            },
            _ => return false,
        };
        self.focus = Some(ids[to]);
        self.keyboard = true;
        true
    }

    /// Opens `menu` in place of any other. A screen calls this while it draws, and gets the
    /// chosen row back as `Event::Action`.
    pub fn open_menu(&mut self, menu: Menu) {
        // Opened by mouse, nothing is marked until the pointer or an arrow key gets there.
        self.focus = self.keyboard.then(|| menu.first()).flatten();
        self.hot = None;
        self.menu = Some(menu);
    }

    /// Closes the menu and puts the focus back on what opened it. False when none was open.
    pub fn close_menu(&mut self) -> bool {
        let Some(menu) = self.menu.take() else {
            return false;
        };
        self.focus = Some(menu.owner);
        self.hot = None;
        true
    }
}

/// One line of a `Menu`.
#[derive(Clone, PartialEq, Debug)]
pub struct MenuItem {
    label: String,
    /// 0 for a line that cannot be chosen.
    action: u32,
    checked: bool,
    swatch: Option<Color>,
    icon: Option<&'static str>,
    /// At the right end.
    value: String,
    /// Why it cannot be chosen now.
    why: Option<String>,
}

impl MenuItem {
    pub fn new(label: impl Into<String>, action: u32) -> MenuItem {
        MenuItem {
            label: label.into(),
            action,
            checked: false,
            swatch: None,
            icon: None,
            value: String::new(),
            why: None,
        }
    }

    /// Gray text: a heading or a hint.
    pub fn note(label: impl Into<String>) -> MenuItem {
        MenuItem::new(label, 0)
    }

    pub fn separator() -> MenuItem {
        MenuItem::new("", 0)
    }

    /// Shows a check mark when `on`.
    pub fn checked(mut self, on: bool) -> MenuItem {
        self.checked = on;
        self
    }

    /// Gray text at the right end, such as what a device does now.
    pub fn value(mut self, value: impl Into<String>) -> MenuItem {
        self.value = value.into();
        self
    }

    /// Dot of color at the right end.
    pub fn swatch(mut self, color: Color) -> MenuItem {
        self.swatch = Some(color);
        self
    }

    /// Icon at the left end, where the check mark goes.
    pub fn icon(mut self, name: &'static str) -> MenuItem {
        self.icon = Some(name);
        self
    }

    /// Gray, and it cannot be chosen. A screen reader says `why`; show it as a `note` too.
    pub fn disabled(mut self, why: impl Into<String>) -> MenuItem {
        self.why = Some(why.into());
        self
    }

    fn height(&self) -> f32 {
        match (self.action, self.label.is_empty()) {
            (0, true) => 9.0,
            (0, false) => 28.0,
            _ => 36.0,
        }
    }
}

/// Custom-drawn popup list inside the window.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Menu {
    /// ID of the widget that opened it.
    pub owner: u32,
    /// Rectangle of that widget: the menu goes below it, or above when there is no room.
    pub anchor: Rect,
    pub items: Vec<MenuItem>,
}

const MENU_PAD: f32 = 6.0;
const MENU_MARGIN: f32 = 8.0;
/// Between a label and its value.
const VALUE_GAP: f32 = 24.0;
const MENU_FONT: Font = Font {
    size: 14,
    weight: 400,
};
const NOTE_FONT: Font = Font {
    size: 13,
    weight: 400,
};

impl Menu {
    /// Row to start on: the checked one, else the first that can be chosen.
    fn first(&self) -> Option<u32> {
        let usable = |i: &MenuItem| i.action != 0 && i.why.is_none();
        let checked = self.items.iter().position(|i| usable(i) && i.checked);
        let at = checked.or_else(|| self.items.iter().position(usable))?;
        Some(MENU_IDS + at as u32)
    }

    /// Outline for a menu `w` wide inside a window of `win` size, and the factor its row heights
    /// are pressed together by when the window is too low for them.
    fn place(&self, w: f32, win: (f32, f32)) -> (Rect, f32) {
        let rows: f32 = self.items.iter().map(MenuItem::height).sum();
        let room = win.1 - 2.0 * MENU_MARGIN;
        let h = (rows + 2.0 * MENU_PAD).min(room).max(0.0);
        let squeeze = ((h - 2.0 * MENU_PAD) / rows.max(1.0)).max(0.0);
        let a = self.anchor;
        let below = a.y + a.h + 4.0;
        let above = a.y - 4.0 - h;
        let lowest = win.1 - MENU_MARGIN - h;
        let y = if below <= lowest {
            below
        } else if above >= MENU_MARGIN {
            above.min(lowest)
        } else {
            lowest
        };
        let w = w.min(win.0 - 2.0 * MENU_MARGIN);
        let x = a.x.min(win.0 - MENU_MARGIN - w).max(MENU_MARGIN);
        (Rect { x, y, w, h }, squeeze)
    }

    /// Draws over everything else and adds the rows as the only usable widgets.
    pub fn draw(&self, g: &mut Gfx, ui: &mut Ui, win: (f32, f32), t: &Theme) {
        let mut w = 120.0f32;
        for item in &self.items {
            let font = if item.action == 0 {
                NOTE_FONT
            } else {
                MENU_FONT
            };
            let value = match item.value.as_str() {
                "" => 0.0,
                value => g.text_width(value, MENU_FONT) + VALUE_GAP,
            };
            w = w.max(g.text_width(&item.label, font) + value);
        }
        let (r, squeeze) = self.place(w.ceil() + 88.0, win);
        ui.begin_modal(r);
        popup(g, r, 10.0, t);
        let mut y = r.y + MENU_PAD;
        for (i, item) in self.items.iter().enumerate() {
            let row = Rect {
                x: r.x,
                y,
                w: r.w,
                h: item.height() * squeeze,
            };
            y += row.h;
            let mid = row.y + row.h / 2.0;
            if item.label.is_empty() {
                g.line((r.x, mid), (r.x + r.w, mid), rule(t), 1.0, false);
                continue;
            }
            let id = MENU_IDS + i as u32;
            let row_of_menu = item.action != 0;
            let usable = row_of_menu && item.why.is_none();
            let (indent, font, mut color) = match (row_of_menu, usable) {
                (true, true) => (44.0, MENU_FONT, t.text),
                (true, false) => (44.0, MENU_FONT, t.text_secondary),
                (false, _) => (16.0, NOTE_FONT, t.text_secondary),
            };
            let marked = usable && ui.focus == Some(id);
            // The mark lies inside the round outline.
            let mark = Rect {
                x: row.x + 5.0,
                y: row.y + 1.0,
                w: row.w - 10.0,
                h: (row.h - 2.0).max(1.0),
            };
            if marked && high_contrast_theme(t) {
                g.rrect(mark, 6.0, Some(t.accent), None);
                color = t.on_accent;
            } else if marked {
                let pressed = ui.down == Some(id) && ui.hot == ui.down;
                let part = if pressed { 0.16 } else { 0.1 };
                g.rrect(mark, 6.0, Some(faded(t.text, part)), None);
            }
            if item.checked {
                let cx = r.x + 24.0;
                let tick = [
                    (cx - 5.0, mid + 0.5),
                    (cx - 1.5, mid + 4.0),
                    (cx + 5.5, mid - 4.0),
                ];
                g.polyline(&tick, color, 1.5);
            } else if let Some(name) = item.icon {
                let at = Rect {
                    x: r.x + 15.0,
                    y: mid - 9.0,
                    w: 18.0,
                    h: 18.0,
                };
                g.icon(name, at, color);
            }
            let mut label = Rect {
                x: r.x + indent,
                w: r.w - indent - 40.0,
                ..row
            };
            if !item.value.is_empty() {
                // Nothing else is at the right end of such a line.
                let at = Rect {
                    w: r.w - indent - 20.0,
                    ..label
                };
                let ink = if color == t.text {
                    t.text_secondary
                } else {
                    color
                };
                g.text(&item.value, at, MENU_FONT, ink, Align::Right);
                label.w = at.w - g.text_width(&item.value, MENU_FONT).ceil() - VALUE_GAP;
            }
            g.text(&item.label, label, font, color, Align::Left);
            if let Some(c) = item.swatch {
                let dot = Rect {
                    x: r.x + r.w - 30.0,
                    y: mid - 7.0,
                    w: 14.0,
                    h: 14.0,
                };
                g.rrect(dot, 7.0, Some(c), Some((t.text_secondary, 1.0)));
            }
            let role = if row_of_menu {
                Role::MenuItem
            } else {
                Role::Text
            };
            ui.add(Widget {
                action: item.action,
                selected: item.checked,
                enabled: item.why.is_none(),
                value: item.why.clone().unwrap_or_else(|| item.value.clone()),
                ..Widget::new(id, role, row, item.label.clone())
            });
        }
    }
}

/// True for the colors the window uses in Windows' high contrast mode, where every surface has
/// the same color. Things told apart by their fill alone need an outline there.
pub fn high_contrast_theme(t: &Theme) -> bool {
    t.panel == t.tile
}

/// Color of borders and dividing lines.
pub fn rule(t: &Theme) -> Color {
    if high_contrast_theme(t) {
        t.text
    } else {
        t.tile
    }
}

/// The surface of something in front of the rest, with its shadow: glass where the page behind it
/// is at hand, else solid. The shadow of a tooltip, `radius` 8, ends 10 beside, 7 above and 13
/// below it.
pub fn popup(g: &mut Gfx, r: Rect, radius: f32, t: &Theme) {
    if high_contrast_theme(t) {
        g.rrect(r, radius, Some(t.panel), Some((t.text, 1.0)));
        return;
    }
    // A tooltip lies close to the page, the others far in front.
    let reach = if radius <= 8.0 { 10.0 } else { 34.0 };
    g.shadow(r, radius, reach, t.shadow());
    if g.glass(r, radius) {
        g.shaded(r, radius, t.front_tint(), t.rim());
    } else {
        g.shaded(r, radius, (t.panel, t.panel), (rule(t), rule(t)));
    }
}

/// Most characters a `TextBox` holds.
const MAX_CHARS: usize = 256;

/// Single-line text input.
///
/// shortcut: no selection but "all", no placing of the caret by mouse and no IME composition
/// window; upgrade when non-Latin search is needed.
#[derive(Default)]
pub struct TextBox {
    pub text: String,
    /// Caret position in characters.
    pub caret: usize,
    /// Everything is selected: the next input replaces it.
    all: bool,
    /// Takes digits only, and one point or comma.
    numbers: bool,
}

impl TextBox {
    /// A box for a number.
    pub fn numbers(text: impl Into<String>) -> TextBox {
        let text = text.into();
        TextBox {
            caret: text.chars().count(),
            text,
            all: false,
            numbers: true,
        }
    }

    /// True when the event changed the text or caret. Give it `Key` and `Char` events while its
    /// widget has the focus.
    pub fn on_event(&mut self, ev: &Event) -> bool {
        let before = (self.text.len(), self.caret, self.all);
        let len = self.text.chars().count();
        self.caret = self.caret.min(len);
        match *ev {
            Event::Char(c) => return self.insert(c.encode_utf8(&mut [0; 4])),
            Event::Key { vk, ctrl, .. } => match VIRTUAL_KEY(vk) {
                VK_BACK if self.all => return self.clear(),
                VK_DELETE if self.all => return self.clear(),
                VK_BACK if self.caret > 0 => {
                    self.caret -= 1;
                    self.text.remove(self.byte(self.caret));
                }
                VK_DELETE if self.caret < len => {
                    self.text.remove(self.byte(self.caret));
                }
                VK_LEFT => {
                    self.caret = if self.all {
                        0
                    } else {
                        self.caret.saturating_sub(1)
                    }
                }
                VK_RIGHT => self.caret = if self.all { len } else { self.caret + 1 }.min(len),
                VK_HOME => self.caret = 0,
                VK_END => self.caret = len,
                VK_A if ctrl => {
                    self.all = len > 0;
                    self.caret = len;
                    return before != (self.text.len(), self.caret, self.all);
                }
                VK_V if ctrl => return clipboard_text().is_some_and(|s| self.insert(&s)),
                _ => return false,
            },
            _ => return false,
        }
        self.all = false;
        before != (self.text.len(), self.caret, self.all)
    }

    /// Empties the box. True when there was something in it.
    pub fn clear(&mut self) -> bool {
        self.all = false;
        self.caret = 0;
        !std::mem::take(&mut self.text).is_empty()
    }

    /// Puts typed or pasted text at the caret, without control characters and cut to what fits.
    fn insert(&mut self, s: &str) -> bool {
        let mut point = self.all || !self.text.contains(['.', ',']);
        let numbers = self.numbers;
        let fits = |c: &char| match c {
            _ if !numbers => !c.is_control(),
            '.' | ',' => std::mem::take(&mut point),
            _ => c.is_ascii_digit(),
        };
        let new: String = s.chars().filter(fits).collect();
        if new.is_empty() {
            return false;
        }
        if self.all {
            self.clear();
        }
        let len = self.text.chars().count();
        self.caret = self.caret.min(len);
        let new: String = new.chars().take(MAX_CHARS.saturating_sub(len)).collect();
        self.text.insert_str(self.byte(self.caret), &new);
        self.caret += new.chars().count();
        !new.is_empty()
    }

    /// Byte offset of character `at`.
    fn byte(&self, at: usize) -> usize {
        let nth = self.text.char_indices().nth(at);
        nth.map_or(self.text.len(), |(i, _)| i)
    }

    /// Draws the text, or `hint` in gray when empty, and the caret when `focused`. The caller
    /// draws the background and adds the widget.
    pub fn draw(&self, g: &mut Gfx, r: Rect, hint: &str, focused: bool, t: &Theme) {
        if self.text.is_empty() {
            g.text(hint, r, MENU_FONT, t.text_secondary, Align::Left);
        }
        let caret = g.text_width(&self.text[..self.byte(self.caret)], MENU_FONT);
        // Long text slides left so that the caret stays inside.
        let shift = (caret - r.w + 2.0).max(0.0);
        let width = g.text_width(&self.text, MENU_FONT) + 2.0;
        let line = Rect {
            x: r.x - shift,
            w: width,
            ..r
        };
        g.push_clip(r);
        let mut color = t.text;
        if self.all && focused {
            let h = 20.0f32.min(r.h);
            let y = r.y + (r.h - h) / 2.0;
            g.rrect(Rect { y, h, ..line }, 2.0, Some(t.accent), None);
            color = t.on_accent;
        }
        g.text(&self.text, line, MENU_FONT, color, Align::Left);
        if focused {
            let (x, mid) = (line.x + caret + 0.5, r.y + r.h / 2.0);
            g.line((x, mid - 8.0), (x, mid + 8.0), t.text, 1.0, false);
        }
        g.pop_clip();
    }
}

/// The start of the clipboard's text, a little more than a `TextBox` holds.
fn clipboard_text() -> Option<String> {
    // Declared here because the `windows` crate's clipboard and memory features are not enabled.
    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(owner: HWND) -> i32;
        fn CloseClipboard() -> i32;
        fn GetClipboardData(format: u32) -> isize;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalLock(mem: isize) -> *const u16;
        fn GlobalUnlock(mem: isize) -> i32;
        fn GlobalSize(mem: isize) -> usize;
    }
    const CF_UNICODETEXT: u32 = 13;
    // SAFETY: the handle belongs to the clipboard and is read only while the clipboard is open,
    // within the size Windows gives for it.
    unsafe {
        if OpenClipboard(HWND::default()) == 0 {
            return None;
        }
        let mem = GetClipboardData(CF_UNICODETEXT);
        let mut text = None;
        if mem != 0 {
            let p = GlobalLock(mem);
            if !p.is_null() {
                let units = (GlobalSize(mem) / 2).min(4 * MAX_CHARS);
                let units = std::slice::from_raw_parts(p, units);
                let end = units.iter().position(|u| *u == 0).unwrap_or(units.len());
                text = Some(String::from_utf16_lossy(&units[..end]));
                GlobalUnlock(mem);
            }
        }
        CloseClipboard();
        text
    }
}

/// Of one group for the arrow keys. Two questions with radio buttons can follow each other: those of
/// one question are within 16 IDs.
fn together(a: &Widget, b: &Widget) -> bool {
    a.role == b.role && (a.role != Role::Radio || a.id >> 4 == b.id >> 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    fn widget(id: u32, role: Role) -> Widget {
        Widget {
            action: id,
            ..Widget::new(id, role, rect(id as f32 * 10.0, 0.0, 10.0, 10.0), "w")
        }
    }

    fn ui(widgets: Vec<Widget>) -> Ui {
        Ui {
            widgets,
            ..Ui::default()
        }
    }

    fn key(vk: VIRTUAL_KEY) -> Event {
        Event::Key {
            vk: vk.0,
            ctrl: false,
            shift: false,
        }
    }

    fn ctrl(vk: VIRTUAL_KEY) -> Event {
        Event::Key {
            vk: vk.0,
            ctrl: true,
            shift: false,
        }
    }

    #[test]
    fn eased_numbers_start_in_place_and_are_forgotten() {
        let mut ui = Ui::default();
        motion::set_on(true);
        assert_eq!(ui.eased(1, 5.0), 5.0);
        let on_its_way = ui.eased(1, 9.0);
        assert!((5.0..9.0).contains(&on_its_way));
        ui.begin();
        assert_eq!(ui.eased.len(), 1, "it was used in the last frame");
        ui.begin();
        assert!(ui.eased.is_empty());
        motion::set_on(false);
        assert_eq!((ui.eased(1, 5.0), ui.eased(1, 9.0)), (5.0, 9.0));
    }

    #[test]
    fn hit_returns_the_topmost() {
        let mut u = ui(vec![
            Widget::new(1, Role::Button, rect(0.0, 0.0, 100.0, 100.0), ""),
            Widget::new(2, Role::Button, rect(50.0, 50.0, 100.0, 100.0), ""),
            Widget::new(3, Role::Button, rect(300.0, 0.0, 10.0, 10.0), ""),
        ]);
        assert_eq!(u.hit(60.0, 60.0), Some(2));
        assert_eq!(u.hit(10.0, 10.0), Some(1));
        assert_eq!(u.hit(200.0, 10.0), None);
        // The right and bottom edges belong to the next widget.
        assert_eq!(u.hit(310.0, 5.0), None);
        // Behind something modal nothing is hit.
        u.begin_modal(Rect::default());
        assert_eq!(u.hit(60.0, 60.0), None);
        u.add(widget(4, Role::Button));
        assert_eq!(u.hit(45.0, 5.0), Some(4));
    }

    #[test]
    fn what_is_covered_is_gone_or_narrower() {
        let at = |id, x, y, w| Widget::new(id, Role::Button, rect(x, y, w, 10.0), "");
        let mut u = ui(vec![
            at(1, 10.0, 60.0, 50.0),  // beside
            at(2, 50.0, 60.0, 100.0), // partly under
            at(3, 120.0, 60.0, 50.0), // under
            at(4, 100.0, 60.0, 10.0), // from the edge on
            at(5, 120.0, 10.0, 50.0), // above
            at(6, 50.0, 60.0, 50.0),  // up to the edge
        ]);
        u.cover(0, rect(100.0, 50.0, 200.0, 300.0));
        let left: Vec<(u32, f32)> = u.widgets.iter().map(|w| (w.id, w.rect.w)).collect();
        assert_eq!(left, [(1, 50.0), (2, 50.0), (5, 50.0), (6, 50.0)]);
        assert_eq!(u.hit(110.0, 65.0), None);
        // What was there before stays.
        u.cover(2, rect(0.0, 0.0, 900.0, 900.0));
        assert_eq!(u.widgets.len(), 2);
        // Cut at the edges of a view, and still in the list.
        let mut u = ui(vec![
            at(1, 0.0, 0.0, 9.0),
            at(2, 0.0, 95.0, 9.0),
            at(3, 0.0, 300.0, 9.0),
        ]);
        u.cut(0, rect(0.0, 50.0, 100.0, 50.0));
        let left: Vec<(f32, f32)> = u.widgets.iter().map(|w| (w.rect.y, w.rect.h)).collect();
        assert_eq!(left, [(50.0, 0.0), (95.0, 5.0), (100.0, 0.0)]);
    }

    #[test]
    fn a_menu_button_per_row_leaves_one_stop() {
        let mut u = ui(Vec::new());
        for i in 1..=5 {
            u.add(widget(10 + i, Role::ListItem));
            u.add(Widget {
                tab: false,
                ..widget(20 + i, Role::Button)
            });
        }
        u.add(widget(40, Role::Button));
        assert_eq!(u.stops(), [11, 40]);
        u.focus = Some(12);
        assert!(u.arrow(VK_DOWN.0));
        assert_eq!(u.focus, Some(13));
        assert!(
            u.get(23).unwrap().focusable(),
            "for mouse and screen reader"
        );
    }

    #[test]
    fn a_box_for_numbers_takes_nothing_else() {
        let mut b = TextBox::numbers("3");
        for c in "a0,-5.1 ".chars() {
            b.on_event(&Event::Char(c));
        }
        assert_eq!(b.text, "30,51");
        b.on_event(&ctrl(VK_A));
        assert!(!b.on_event(&Event::Char('x')), "and what is selected stays");
        b.on_event(&Event::Char('.'));
        assert_eq!(b.text, ".");
    }

    #[test]
    fn focus_wraps_and_skips_what_is_disabled() {
        let mut u = ui((1..=4).map(|i| widget(i, Role::Button)).collect());
        u.widgets[1].enabled = false;
        u.widgets
            .push(Widget::new(9, Role::Text, Rect::default(), "t"));
        let mut seen = Vec::new();
        for _ in 0..4 {
            u.focus_next();
            seen.push(u.focus.unwrap());
        }
        assert_eq!(seen, [1, 3, 4, 1]);
        seen.clear();
        for _ in 0..4 {
            u.focus_prev();
            seen.push(u.focus.unwrap());
        }
        assert_eq!(seen, [4, 3, 1, 4]);
        // A focused widget that is gone starts the order again.
        u.focus = Some(77);
        u.focus_next();
        assert_eq!(u.focus, Some(1));
        let mut none = ui(Vec::new());
        none.focus_next();
        none.focus_prev();
        assert_eq!(none.focus, None);
    }

    #[test]
    fn tab_stops_once_per_group_and_arrows_move_inside() {
        let mut u = ui(vec![
            widget(1, Role::Tab),
            widget(2, Role::Tab),
            widget(3, Role::Tab),
            widget(4, Role::Edit),
            widget(5, Role::ListItem),
            widget(6, Role::ListItem),
            widget(7, Role::Tab),
        ]);
        u.widgets[1].selected = true;
        u.focus_next();
        assert_eq!(u.focus, Some(2), "the selected tab");
        assert!(u.arrow(VK_RIGHT.0));
        assert_eq!(u.focus, Some(3));
        assert!(u.arrow(VK_RIGHT.0));
        assert_eq!(u.focus, Some(1), "tabs wrap");
        assert!(!u.arrow(VK_DOWN.0));
        u.focus_next();
        assert_eq!(u.focus, Some(4), "Tab leaves the row of tabs");
        assert!(!u.arrow(VK_RIGHT.0), "arrows in a text box are its own");
        u.focus_next();
        assert!(u.arrow(VK_DOWN.0));
        assert_eq!(u.focus, Some(6));
        assert!(!u.arrow(VK_DOWN.0), "the screen may scroll here");
        u.focus_next();
        assert_eq!(u.focus, Some(7));
        assert!(u.arrow(VK_LEFT.0));
        assert_eq!(
            u.focus,
            Some(7),
            "another row of tabs is a group of its own"
        );
        u.focus_next();
        assert_eq!(u.focus, Some(2));
    }

    fn menu() -> Menu {
        Menu {
            owner: 1,
            anchor: rect(700.0, 6.0, 32.0, 32.0),
            items: vec![
                MenuItem::note("Head"),
                MenuItem::new("A", 10),
                MenuItem::separator(),
                MenuItem::new("B", 11).checked(true),
            ],
        }
    }

    #[test]
    fn menu_takes_and_returns_the_focus() {
        let mut u = ui(vec![widget(1, Role::Button)]);
        u.focus_next();
        u.open_menu(menu());
        assert_eq!(u.focus, Some(MENU_IDS + 3), "the checked row");
        u.begin();
        u.add(Widget {
            expanded: Some(false),
            ..widget(1, Role::Button)
        });
        assert_eq!(u.widgets[0].expanded, Some(true));
        u.begin_modal(Rect::default());
        for i in [1, 3] {
            u.add(widget(MENU_IDS + i, Role::MenuItem));
        }
        assert!(u.arrow(VK_DOWN.0));
        assert_eq!(u.focus, Some(MENU_IDS + 1), "menus wrap");
        assert!(u.get(1).is_none(), "what is behind cannot be used");
        assert!(u.close_menu());
        assert_eq!(u.focus, Some(1));
        assert!(!u.close_menu());
        // By mouse nothing is marked; an arrow key starts from the end it points away from.
        u.keyboard = false;
        u.open_menu(menu());
        assert_eq!(u.focus, None);
        assert!(u.arrow(VK_UP.0));
        assert_eq!(u.focus, Some(MENU_IDS + 3));
    }

    #[test]
    fn menu_stays_inside_the_window() {
        for win in [(853.0, 959.0), (640.0, 600.0), (300.0, 90.0)] {
            for anchor in [
                rect(700.0, 6.0, 32.0, 32.0),
                rect(0.0, 900.0, 50.0, 30.0),
                rect(-90.0, 40.0, 10.0, 10.0),
            ] {
                let m = Menu { anchor, ..menu() };
                let (r, squeeze) = m.place(220.0, win);
                assert!(r.x >= 0.0 && r.x + r.w <= win.0, "{win:?} {r:?}");
                assert!(r.y >= 0.0 && r.y + r.h <= win.1, "{win:?} {r:?}");
                assert!(squeeze > 0.0 && squeeze <= 1.0);
            }
        }
        let (r, _) = menu().place(220.0, (853.0, 959.0));
        assert_eq!(r.y, 42.0, "below its button");
        let low = Menu {
            anchor: rect(0.0, 900.0, 50.0, 30.0),
            ..menu()
        };
        let (r, _) = low.place(220.0, (853.0, 959.0));
        assert_eq!(r.y + r.h, 896.0, "above it when there is no room below");
    }

    fn typed(s: &str) -> TextBox {
        let mut b = TextBox::default();
        for c in s.chars() {
            assert!(b.on_event(&Event::Char(c)));
        }
        b
    }

    #[test]
    fn text_box_edits() {
        let mut b = typed("abc");
        assert_eq!((b.text.as_str(), b.caret), ("abc", 3));
        assert!(b.on_event(&key(VK_HOME)));
        assert!(!b.on_event(&key(VK_LEFT)), "nothing changed");
        assert!(b.on_event(&key(VK_DELETE)));
        assert_eq!(b.text, "bc");
        assert!(b.on_event(&ctrl(VK_A)));
        assert!(b.on_event(&Event::Char('x')));
        assert_eq!((b.text.as_str(), b.caret), ("x", 1));
        assert!(!b.on_event(&key(VK_DELETE)));
        assert!(b.on_event(&key(VK_BACK)));
        assert!(!b.on_event(&key(VK_BACK)));
        assert_eq!(b.text, "");
        b = typed("abc");
        b.on_event(&ctrl(VK_A));
        assert!(b.on_event(&key(VK_BACK)));
        assert_eq!((b.text.as_str(), b.caret), ("", 0));
        assert!(!b.on_event(&Event::Tick));
        // The owner may set both fields itself.
        b.text = "ab".into();
        b.caret = 99;
        assert!(b.on_event(&Event::Char('c')));
        assert_eq!((b.text.as_str(), b.caret), ("abc", 3));
    }

    #[test]
    fn text_box_takes_any_unicode() {
        let mut b = typed("a\u{1F600}\u{65E5}");
        b.on_event(&key(VK_LEFT));
        b.on_event(&key(VK_BACK));
        assert_eq!((b.text.as_str(), b.caret), ("a\u{65E5}", 1));
        b.on_event(&Event::Char('\u{1F680}'));
        assert_eq!(b.text, "a\u{1F680}\u{65E5}");
    }

    #[test]
    fn pasted_text_is_cleaned_and_cut() {
        let mut b = typed("ab");
        b.on_event(&key(VK_LEFT));
        assert!(b.insert("1\r\n2\t\u{0}\u{7F}\u{85}3"));
        assert_eq!((b.text.as_str(), b.caret), ("a123b", 4));
        assert!(!b.insert("\r\n"));
        b.on_event(&ctrl(VK_A));
        assert!(!b.insert("\t"), "nothing to insert keeps the selection");
        assert_eq!(b.text, "a123b");
        assert!(b.insert(&"\u{1F600}".repeat(10_000)));
        assert_eq!(b.text.chars().count(), MAX_CHARS);
        assert!(!b.on_event(&Event::Char('x')), "full");
    }
}
