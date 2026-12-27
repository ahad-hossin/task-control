//! Scroll position and scroll bar of a list or a panel. A2.
//!
//! Call `set` in `draw`, before anything is placed by `y`, and pass the mouse events on to
//! `on_event`. The bar goes into the margin at the right of the view, which has to be 15 wide.

use windows::Win32::UI::Input::KeyboardAndMouse::{
    VIRTUAL_KEY, VK_DOWN, VK_END, VK_HOME, VK_NEXT, VK_PRIOR, VK_UP,
};

use crate::ui::gfx::{Gfx, Rect};
use crate::ui::kit::{mix, rect};
use crate::ui::theme::Theme;
use crate::ui::widgets::{high_contrast_theme, inside, Event, Role, Ui, Widget};

/// DIPs per notch of the wheel.
const NOTCH: f32 = 100.0;
/// DIPs per arrow key.
const STEP: f32 = 40.0;

#[derive(Default)]
pub struct Scroll {
    /// How far the content is moved up. `set` keeps it in range.
    pub y: f32,
    view: Rect,
    /// Height of the content.
    height: f32,
    /// Distance from the top of the thumb to the pointer that drags it.
    drag: Option<f32>,
}

impl Scroll {
    /// Where the content is shown and how high all of it is.
    pub fn set(&mut self, view: Rect, height: f32) {
        (self.view, self.height) = (view, height);
        self.y = self.y.clamp(0.0, self.most());
    }

    /// The largest `y`; 0 when everything fits.
    pub fn most(&self) -> f32 {
        (self.height - self.view.h).max(0.0)
    }

    /// The mouse is dragging the bar.
    pub fn dragged(&self) -> bool {
        self.drag.is_some()
    }

    /// Track, and top and height of the thumb. `None` when everything fits.
    pub fn bar(&self) -> Option<(Rect, f32, f32)> {
        let (view, most) = (self.view, self.most());
        if most <= 0.0 || view.h < 40.0 {
            return None;
        }
        let track = rect(view.x + view.w + 3.0, view.y, 12.0, view.h);
        let h = (view.h * view.h / (most + view.h)).max(24.0);
        let y = track.y + (track.h - h) * (self.y / most).clamp(0.0, 1.0);
        Some((track, y, h))
    }

    /// Wheel, and drag of the bar. True when the event was used: draw again. The wheel is used
    /// wherever the pointer is.
    pub fn on_event(&mut self, ev: &Event) -> bool {
        match *ev {
            Event::Wheel { delta, .. } => {
                self.y = (self.y - delta * NOTCH).clamp(0.0, self.most());
                true
            }
            Event::MouseDown { x, y } => {
                let Some((_, top, h)) = self.bar().filter(|b| inside(b.0, x, y)) else {
                    return false;
                };
                let grip = if (top..top + h).contains(&y) {
                    y - top
                } else {
                    h / 2.0
                };
                self.drag = Some(grip);
                self.drag_to(y, grip);
                true
            }
            Event::MouseMove { y, .. } => {
                if let Some(grip) = self.drag {
                    self.drag_to(y, grip);
                }
                self.drag.is_some()
            }
            Event::MouseUp { .. } | Event::MouseLeave => self.drag.take().is_some(),
            _ => false,
        }
    }

    fn drag_to(&mut self, y: f32, grip: f32) {
        if let Some((track, _, h)) = self.bar() {
            let part = (y - grip - track.y) / (track.h - h).max(1.0);
            self.y = part.clamp(0.0, 1.0) * self.most();
        }
    }

    /// Arrow, page, Home and End keys, for content without a selection of its own. True when it
    /// moved.
    pub fn key(&mut self, vk: u16) -> bool {
        let page = (self.view.h - STEP).max(STEP);
        let to = match VIRTUAL_KEY(vk) {
            VK_UP => self.y - STEP,
            VK_DOWN => self.y + STEP,
            VK_PRIOR => self.y - page,
            VK_NEXT => self.y + page,
            VK_HOME => 0.0,
            VK_END => self.most(),
            _ => return false,
        };
        let to = to.clamp(0.0, self.most());
        std::mem::replace(&mut self.y, to) != to
    }

    /// Moves as little as needed to show the content from `top` to `bottom`, counted from the
    /// top of the content; `top` when both do not fit.
    pub fn reveal(&mut self, top: f32, bottom: f32) {
        self.y = self.y.max(bottom - self.view.h).min(top);
    }

    /// Draws the bar, if there is something to scroll, and adds it to `ui` as `id`.
    pub fn draw(&self, g: &mut Gfx, ui: &mut Ui, id: u32, t: &Theme) {
        let Some((track, y, h)) = self.bar() else {
            return;
        };
        let hot = self.drag.is_some() || ui.hot == Some(id);
        let (w, color) = if hot {
            (6.0, t.text_secondary)
        } else {
            (4.0, mix(t.bg_bottom, t.text_secondary, 0.5))
        };
        let thumb = rect(track.x + (track.w - w) / 2.0, y, w, h);
        let color = if high_contrast_theme(t) {
            t.text
        } else {
            color
        };
        g.rrect(thumb, w / 2.0, Some(color), None);
        let part = (self.y / self.most() * 100.0).round();
        ui.add(Widget {
            value: format!("{part}%"),
            ..Widget::new(id, Role::Text, track, "Scroll position")
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_reveal_stay_in_range() {
        let mut s = Scroll::default();
        assert!(s.bar().is_none());
        assert!(!s.key(VK_DOWN.0), "nothing to scroll");
        s.set(rect(0.0, 100.0, 300.0, 400.0), 1000.0);
        assert!(s.key(VK_NEXT.0));
        assert_eq!(s.y, 360.0);
        assert!(s.key(VK_NEXT.0) && !s.key(VK_NEXT.0));
        assert_eq!(s.y, 600.0);
        assert!(s.key(VK_HOME.0) && !s.key(VK_UP.0));
        s.reveal(100.0, 140.0);
        assert_eq!(s.y, 0.0, "in view already");
        s.reveal(500.0, 540.0);
        assert_eq!(s.y, 140.0);
        s.reveal(100.0, 900.0);
        assert_eq!(s.y, 100.0, "the top of what does not fit");
        // The content gets shorter.
        s.y = 600.0;
        s.set(rect(0.0, 100.0, 300.0, 400.0), 500.0);
        assert_eq!(s.y, 100.0);
    }
}
