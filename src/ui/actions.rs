//! What can be done with an app: the row menu, the questions before it, and the result. A6.
//!
//! The window has one `Flow` for as long as it is open. A screen asks for the menu of an app with
//! `Cmd::AppMenu` and for an action with `Cmd::Act`; everything after that happens here. It gets
//! its menu's `Event::Action`, `Event::Answer` and replies like a screen, and answers with `Cmd`s,
//! but is never drawn.
//!
//! Widget IDs and actions from `0x8000_0000`, requests with `OWNER`.
//!
//! Stub: there is no menu, and only what opens another screen is done.

use std::mem::take;
use std::sync::Arc;

use crate::control::Prio;
use crate::model::ProcKey;
use crate::recorder::Shared;
use crate::ui::gfx::{Gfx, Rect};
use crate::ui::screens::{Cmd, Page, Panel, Screen};
use crate::ui::theme::Theme;
use crate::ui::widgets::{Event, Menu, Ui};

pub const OWNER: u8 = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Verb {
    /// All processes of the app.
    Kill,
    KillOne(ProcKey),
    Suspend,
    Resume,
    Disable,
    Enable,
    /// Its network.
    Block,
    Unblock,
    /// `None` lets go of the priority that was set.
    Priority(Option<Prio>),
    Details,
    Events,
}

pub struct Flow {
    pub shared: Arc<Shared>,
    out: Vec<Cmd>,
}

impl Flow {
    pub fn new(shared: &Arc<Shared>) -> Flow {
        Flow {
            shared: shared.clone(),
            out: Vec::new(),
        }
    }

    /// The menu of `app`, for the widget `owner` at `anchor`.
    pub fn menu(&mut self, _app: u32, _owner: u32, _anchor: Rect) -> Option<Menu> {
        None
    }

    /// Does it, after asking the user where that is needed.
    pub fn act(&mut self, app: u32, verb: Verb) {
        match verb {
            Verb::Details => self.out.push(Cmd::Open(Panel::App(app))),
            Verb::Events => self.out.push(Cmd::Filter(Page::Events, app)),
            _ => {}
        }
    }
}

impl Screen for Flow {
    fn draw(&mut self, _g: &mut Gfx, _ui: &mut Ui, _r: Rect, _t: &Theme) {}

    fn on_event(&mut self, _ev: &Event) -> bool {
        false
    }

    fn commands(&mut self) -> Vec<Cmd> {
        take(&mut self.out)
    }
}
