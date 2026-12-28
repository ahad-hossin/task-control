//! What a screen is, the list of all screens, and what a screen can ask the window for. A2.
//!
//! The window shows one page, with at most one side panel over its right part.
//!
//! - **Numbers.** The top four bits of a widget ID or an action are the number of its owner, and
//!   the top eight bits of a request ID are the same number: use `Shared::ask`, `ask_db`,
//!   `new_id` and `control::ask` with it. `owner` in this file and the constants of the files say
//!   who has which. Inside its range each numbers freely, so "base plus app ID" always fits.
//!   `SEARCH_ID` is the search box of whatever page is shown.
//! - **Life.** A page is made when it is first shown and kept until the window closes. While
//!   another is shown it still gets `Tick`, `QueryDone` and its replies, but is not drawn. A
//!   panel is made when it opens and dropped when it closes or shows something else; replies that
//!   come later are dropped too.
//! - **Events.** `MouseMove` and the other mouse events go to who is under the pointer, and all of
//!   a drag to who got the press. `Key` and `Char` go to who has the focus, or else to the panel.
//!   `Focus` and `KeyUp` go to the page and the panel, so an ID can be one of the other's.
//!   `Action` goes to the owner of its number, whoever added the widget: a panel can use an
//!   action of the window, such as `window::THEME`.
//! - **Commands.** `Screen::commands` is asked after every event, reply and frame.

use std::sync::Arc;

use crate::ai::About;
use crate::model::{Measure, ProcKey};
use crate::recorder::{Reply, Shared};
use crate::ui::actions::Verb;
use crate::ui::dialog::Dialog;
use crate::ui::gfx::{Gfx, Rect};
use crate::ui::monitor::Monitor;
use crate::ui::notifications::Key;
use crate::ui::theme::Theme;
use crate::ui::widgets::{Event, Menu, Ui};
use crate::ui::{
    ai_panel, apps, cost, details, event_panel, events, installed, notifications, pagefile, run,
    settings, system,
};

/// What fills the area between the title bar and the navigation bar, or the panel in it.
///
/// It is called while the window's state is in use, so it must not show a dialog of Windows or
/// run a message loop. Ask for things with `commands`.
pub trait Screen {
    /// Draws into `r`, in the window's DIPs, and adds the widgets to `ui`.
    ///
    /// A panel draws from `r.y` down as far as it needs: `r.h` is only what is seen at once. The
    /// window scrolls it, cuts it off and draws its frame, title and close button.
    fn draw(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, theme: &Theme);
    /// Pages only: draws what lies on top of that, such as a tooltip. Called after `draw`, and
    /// also without it while the picture of the last `draw` is still right: see `over`.
    fn draw_over(&mut self, _g: &mut Gfx, _ui: &mut Ui, _r: Rect, _theme: &Theme) {}
    /// Pages only: where `draw_over` draws something that may have moved or changed since it last
    /// did. `None` when that is unknown, or when `draw` would not draw exactly the same again:
    /// then everything is drawn. The window sees to all that it knows itself, such as `Ui`, theme
    /// and panel. `r` is what `draw_over` gets: the part of the page beside the panel.
    fn over(&self, _r: Rect) -> Option<Rect> {
        None
    }
    /// Pages only: `draw_over` will draw a surface in front of the page. Unlike `over` this is
    /// known also while everything has to be drawn again.
    fn floats(&self) -> bool {
        false
    }
    /// True when the screen must be redrawn. For a `Key`, also that the window shall not use it:
    /// to move the focus, to scroll, or, for Esc, to close the panel.
    fn on_event(&mut self, ev: &Event) -> bool;
    /// The answer to a request with the owner number of this screen. True when the screen must be
    /// redrawn.
    fn on_reply(&mut self, _id: u64, _reply: Reply) -> bool {
        false
    }
    /// For System, after `Cmd::Find`.
    fn look_for(&mut self, _about: &About, _name: &str) {}
    /// For Alerts, after `Cmd::Alert`: opens that entry.
    fn show_alert(&mut self, _key: Key) {}
    /// Hands over what the window shall do, in this order.
    fn commands(&mut self) -> Vec<Cmd> {
        Vec::new()
    }
    /// Panels only.
    fn title(&self) -> Title {
        Title::default()
    }
    /// Panels only: how high the content was when it was last drawn.
    fn height(&self) -> f32 {
        0.0
    }
    /// Panels only: how far the content is scrolled, asked before and after `draw`. An answer
    /// scrolls it there.
    fn scroll(&mut self, _now: f32) -> Option<f32> {
        None
    }
    /// Pages only: the number on the item in the navigation bar, 0 for none.
    fn badge(&self) -> u32 {
        0
    }
}

/// Head of a panel.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Title {
    pub icon: TitleIcon,
    pub text: String,
}

#[derive(Clone, PartialEq, Debug, Default)]
pub enum TitleIcon {
    #[default]
    None,
    /// Name in `icons::ICONS`.
    Icon(&'static str),
    /// A button with this ID and action that leads back to the start of Settings.
    Back(u32),
    /// The app's own icon.
    App { app: u32, path: String },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Monitor,
    Apps,
    System,
    Events,
    Notifications,
}

impl Page {
    /// In the order of the navigation bar.
    pub const ALL: [Page; 5] = [
        Page::Monitor,
        Page::Apps,
        Page::System,
        Page::Events,
        Page::Notifications,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Page::Monitor => t!("Monitor"),
            Page::Apps => t!("Apps"),
            Page::System => t!("System"),
            Page::Events => t!("Events"),
            Page::Notifications => t!("Alerts"),
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Page::Monitor => "pulse",
            Page::Apps => "widget",
            Page::System => "server_square",
            Page::Events => "history",
            Page::Notifications => "bell",
        }
    }

    pub fn owner(self) -> u8 {
        match self {
            Page::Monitor => 0,
            Page::Apps => 1,
            Page::System => 2,
            Page::Events => 3,
            // 4 is the app panel.
            Page::Notifications => 12,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Panel {
    /// Details of an app, by its ID.
    App(u32),
    /// One event, by its ID.
    Event(i64),
    Cost,
    Settings,
    /// The same, open at one of its settings.
    Setting(settings::Row),
    /// Starts a program.
    Run,
    /// The page file.
    PageFile,
    /// "Your AI".
    Ai,
}

impl Panel {
    pub fn owner(self) -> u8 {
        match self {
            Panel::App(_) => 4,
            Panel::Event(_) => 5,
            Panel::Settings | Panel::Setting(_) => 6,
            Panel::Cost => 9,
            Panel::Run => 10,
            Panel::PageFile => 11,
            Panel::Ai => 13,
        }
    }
}

/// Owner number of a widget ID or an action. 7 is the frame of the panel, `actions::OWNER` the
/// menu of an app, 15 the window. `None` for those below `0x100`, which belong to the page shown.
pub fn owner(id: u32) -> Option<u8> {
    (id >= 0x100).then_some((id >> 28) as u8)
}

/// What a screen asks the window for.
#[derive(Clone, PartialEq, Debug)]
pub enum Cmd {
    Go(Page),
    /// Goes to a page, which gets `Event::Filter` with the app. Monitor opens its row.
    Filter(Page, u32),
    /// Opens a panel, in place of the one that is open.
    Open(Panel),
    /// Closes the panel.
    Close,
    /// Opens a menu. The choice comes back as `Event::Action` to the owner of its number.
    Menu(Menu),
    /// Shows a dialog, after those that are open. The answer is `Event::Answer`.
    Ask(Dialog),
    /// Opens the menu of an app for the widget `owner`, whose place is `anchor`.
    AppMenu {
        app: u32,
        owner: u32,
        anchor: Rect,
    },
    /// The menu of a row in the table of processes, which is an app with what it has started.
    RowMenu {
        app: u32,
        owner: u32,
        anchor: Rect,
    },
    /// The same for one process of an app.
    ProcMenu {
        app: u32,
        key: ProcKey,
        owner: u32,
        anchor: Rect,
    },
    Act(u32, Verb),
    /// An action on an app from an entry in Alerts, which is decided once it has worked. For a
    /// flag of the AI it always asks first. `changed` when the file is not the one the AI looked
    /// at.
    ActFor {
        key: Key,
        app: u32,
        verb: Verb,
        changed: bool,
    },
    /// Goes to System and looks there for what a flag is about, by its name.
    Find(About, String),
    /// Goes to Alerts and opens this entry.
    Alert(Key),
    /// Goes to Monitor and shows it at that time.
    Moment {
        t: i64,
        measure: Measure,
    },
}

/// True for a page that is built. The others are not in the navigation bar.
pub fn ready(p: Page) -> bool {
    match p {
        Page::Monitor => true,
        Page::Apps => apps::READY,
        Page::System => system::READY,
        Page::Events => events::READY,
        Page::Notifications => notifications::READY,
    }
}

/// `None` for a page that is not built yet.
pub fn page(p: Page, shared: &Arc<Shared>) -> Option<Box<dyn Screen>> {
    match p {
        Page::Monitor => Some(Box::new(Monitor::open(shared.clone()))),
        Page::Apps => installed::open(shared),
        Page::System => system::open(shared),
        Page::Events => events::open(shared),
        Page::Notifications => notifications::open(shared),
    }
}

/// `None` for a panel that is not built yet.
pub fn panel(p: &Panel, shared: &Arc<Shared>) -> Option<Box<dyn Screen>> {
    match *p {
        Panel::App(app) => details::open(shared, app),
        Panel::Event(event) => event_panel::open(shared, event),
        Panel::Cost => cost::open(shared),
        Panel::Settings => settings::open(shared, None),
        Panel::Setting(row) => settings::open(shared, Some(row)),
        Panel::Run => run::open(shared),
        Panel::PageFile => pagefile::open(shared),
        Panel::Ai => ai_panel::open(shared),
    }
}

impl Screen for Monitor {
    fn draw(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, theme: &Theme) {
        Monitor::draw(self, g, ui, r, theme);
    }

    fn draw_over(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, theme: &Theme) {
        Monitor::draw_over(self, g, ui, r, theme);
    }

    fn over(&self, r: Rect) -> Option<Rect> {
        Monitor::over(self, r)
    }

    fn floats(&self) -> bool {
        Monitor::floats(self)
    }

    fn on_event(&mut self, ev: &Event) -> bool {
        Monitor::on_event(self, ev)
    }

    fn on_reply(&mut self, id: u64, reply: Reply) -> bool {
        Monitor::on_reply(self, id, reply)
    }

    fn commands(&mut self) -> Vec<Cmd> {
        std::mem::take(&mut self.commands)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_page_and_panel_has_its_own_owner_number() {
        let panels = [
            Panel::App(1),
            Panel::Event(1),
            Panel::Cost,
            Panel::Settings,
            Panel::Run,
            Panel::PageFile,
            Panel::Ai,
        ];
        let pages = Page::ALL.map(Page::owner);
        let mut all: Vec<u8> = pages.into_iter().chain(panels.map(Panel::owner)).collect();
        // The panel's frame, the menu of an app, the setup and the window.
        all.extend([7, crate::ui::actions::OWNER, crate::ui::welcome::OWNER, 15]);
        let n = all.len();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), n);
        // `window.rs` and `gallery.rs` use the place in `ALL` for a page.
        for (i, p) in Page::ALL.into_iter().enumerate() {
            assert_eq!(p as usize, i);
        }
    }
}
