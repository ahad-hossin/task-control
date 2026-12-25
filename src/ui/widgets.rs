//! Per-frame widget list, hit test, focus, menu, text box. T14.

use crate::ui::gfx::Rect;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Button,
    Tab,
    ListItem,
    Edit,
    MenuItem,
    Text,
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
}

/// Input passed from the window to the screen.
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
    MouseLeave,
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
    KeyUp {
        vk: u16,
    },
    Char(char),
    /// A widget's `action` was run.
    Action(u32),
    /// A new row is in the live ring.
    Tick,
    /// `Shared::replies` has a new entry.
    QueryDone,
}

/// The widgets of the current frame. Serves hit testing, focus order and the screen reader tree.
#[derive(Default)]
pub struct Ui {
    pub widgets: Vec<Widget>,
    /// ID of the focused widget.
    pub focus: Option<u32>,
}

impl Ui {
    pub fn add(&mut self, _w: Widget) {
        todo!()
    }

    /// ID of the topmost widget at the point.
    pub fn hit(&self, _x: f32, _y: f32) -> Option<u32> {
        todo!()
    }

    pub fn focus_next(&mut self) {
        todo!()
    }

    pub fn focus_prev(&mut self) {
        todo!()
    }
}

/// Custom-drawn popup list inside the window.
#[derive(Default)]
pub struct Menu {}

/// Single-line text input.
#[derive(Default)]
pub struct TextBox {
    pub text: String,
    /// Caret position in characters.
    pub caret: usize,
}

impl TextBox {
    /// True when the event changed the text or caret.
    pub fn on_event(&mut self, _ev: &Event) -> bool {
        todo!()
    }
}
