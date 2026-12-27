//! A question in front of everything else. A2.
//!
//! Ask with `Cmd::Ask`. The answer goes to the screen with the number `owner` as `Event::Answer`,
//! and is lost when that screen is gone. Esc is the first button. Text is typed in panels, not in
//! dialogs.

use crate::ui::gfx::{Align, Gfx, Rect};
pub use crate::ui::kit::Look;
use crate::ui::kit::{self, font, rect};
use crate::ui::theme::{Color, Theme};
use crate::ui::widgets::{popup, Role, Ui, Widget, WINDOW_IDS};

/// Widget IDs of the open dialog, which are the actions too.
pub(super) const CHECK: u32 = WINDOW_IDS + 0x102;
/// The first button, "Cancel". The others follow.
pub(super) const BUTTON: u32 = WINDOW_IDS + 0x110;
const TITLE: u32 = WINDOW_IDS + 0x100;
const TEXT: u32 = WINDOW_IDS + 0x101;

#[derive(Clone, PartialEq, Debug)]
pub struct Dialog {
    /// Number of the screen that gets the answer: see `screens.rs`.
    pub owner: u8,
    /// Comes back with the answer.
    pub tag: u32,
    pub title: String,
    /// Can have several lines. What is too much for the window is cut off. A tab begins another
    /// column beside the text before it; then the first line of each is its heading.
    pub text: String,
    /// A check box with this text, off at first.
    pub check: Option<&'static str>,
    /// From left to right. The first one is "Cancel" or "Close": the one that changes nothing.
    pub buttons: Vec<(String, Look)>,
}

const PAD: f32 = 24.0;
const GAP: f32 = 8.0;

impl Dialog {
    /// Draws it in the middle of a window of `size` DIPs, as the only thing that can be used.
    pub(super) fn draw(
        &self,
        g: &mut Gfx,
        ui: &mut Ui,
        (w, h): (f32, f32),
        checked: bool,
        t: &Theme,
    ) {
        let wide = |g: &mut Gfx, text: &str| kit::button_width(g, text).max(88.0);
        let widths: Vec<f32> = self.buttons.iter().map(|b| wide(g, &b.0)).collect();
        let row = widths.iter().sum::<f32>() + GAP * widths.len().saturating_sub(1) as f32;
        let most = w - 32.0;
        let cw = (row + 2.0 * PAD).clamp(420.0f32.min(most), most);
        let inner = cw - 2.0 * PAD;
        let (big, normal) = (font(16, 700), font(14, 400));
        let title_h = g.paragraph(&self.title, (0.0, 0.0), inner, big, None);
        let check_h = if self.check.is_some() { 40.0 } else { 0.0 };
        let rest = PAD + title_h + 12.0 + check_h + 20.0 + 32.0 + PAD;
        let columns: Vec<&str> = self.text.split('\t').collect();
        let part = (inner + PAD) / columns.len() as f32;
        let (head_h, ink) = match columns.len() {
            1 => (0.0, t.text_secondary),
            _ => (24.0, t.text),
        };
        // Heading and what is below it.
        let split = |c: &str| match c.split_once('\n').filter(|_| head_h > 0.0) {
            Some((head, rest)) => (head.to_string(), rest.to_string()),
            None => (String::new(), c.to_string()),
        };
        let pairs: Vec<(String, String)> = columns.iter().map(|c| split(c)).collect();
        let high = |c: &(String, String)| g.paragraph(&c.1, (0.0, 0.0), part - PAD, normal, None);
        let text_h = pairs.iter().map(high).fold(0.0, f32::max) + head_h;
        let text_h = text_h.min(h - 32.0 - rest).max(0.0);

        g.rrect(rect(0.0, 0.0, w, h), 0.0, Some(Color(0x5A00_0000)), None);
        let ch = rest + text_h;
        let card = rect(((w - cw) / 2.0).round(), ((h - ch) / 2.0).round(), cw, ch);
        ui.begin_modal(card);
        let text = columns.join("\n");
        ui.dialog = format!("{}. {text}", self.title);
        popup(g, card, 12.0, t);
        let (x, mut y) = (card.x + PAD, card.y + PAD);
        g.paragraph(&self.title, (x, y), inner, big, Some(t.text));
        let at = rect(x, y, inner, title_h);
        ui.add(Widget::new(TITLE, Role::Text, at, self.title.clone()));
        y += title_h + 12.0;
        if text_h > 0.0 {
            let at = rect(x, y, inner, text_h);
            g.push_clip(at);
            for (i, (head, rest)) in pairs.iter().enumerate() {
                let x = x + part * i as f32;
                let at = rect(x, y, part - PAD, 20.0);
                g.text(head, at, font(13, 400), t.text_secondary, Align::Left);
                g.paragraph(rest, (x, y + head_h), part - PAD, normal, Some(ink));
            }
            g.pop_clip();
            ui.add(Widget::new(TEXT, Role::Text, at, text));
        }
        y += text_h;
        if let Some(text) = self.check {
            let at = rect(x, y + 12.0, inner, 28.0);
            kit::check(g, ui, CHECK, at, text, checked, t);
        }
        y += check_h + 20.0;
        // Too many or too long for the window, they share the room.
        let part = (inner / row.max(1.0)).min(1.0);
        let mut x = card.x + cw - PAD - row * part;
        for (i, ((text, look), w)) in self.buttons.iter().zip(&widths).enumerate() {
            let at = Rect {
                x,
                y,
                w: w * part,
                h: 32.0,
            };
            kit::button(g, ui, BUTTON + i as u32, at, text, *look, true, t);
            x += (w + GAP) * part;
        }
    }
}
