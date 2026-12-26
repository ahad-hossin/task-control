//! Drawing that all screens share. A2.
//!
//! What can be used with the mouse draws itself and adds its widget to `ui`, with `id` as the
//! action too.

use crate::ui::appicons::ICON;
use crate::ui::gfx::{Align, Font, Gfx, Rect};
use crate::ui::theme::{Color, Theme};
use crate::ui::widgets::{high_contrast_theme, Ui};

pub const fn font(size: u8, weight: u16) -> Font {
    Font { size, weight }
}

pub const fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect { x, y, w, h }
}

/// Outline that stands in for a fill in high contrast mode.
pub fn edge(t: &Theme) -> Option<(Color, f32)> {
    high_contrast_theme(t).then_some((t.text, 1.0))
}

/// `a` with `part` of `b` in it.
pub fn mix(a: Color, b: Color, part: f32) -> Color {
    let channel = |shift: u32| {
        let (a, b) = ((a.0 >> shift & 0xFF) as f32, (b.0 >> shift & 0xFF) as f32);
        ((a + (b - a) * part).round() as u32) << shift
    };
    Color(0xFF00_0000 | channel(16) | channel(8) | channel(0))
}

/// `c`, of which `part` is seen.
pub fn faded(c: Color, part: f32) -> Color {
    let alpha = (part.clamp(0.0, 1.0) * 255.0) as u32;
    Color(c.0 & 0x00FF_FFFF | alpha << 24)
}

/// The shape of a button, without text and widget.
pub fn pill(g: &mut Gfx, ui: &Ui, id: u32, r: Rect, t: &Theme) {
    let hot = ui.hot == Some(id);
    let fill = if hot { t.nav_pill } else { t.period_button };
    g.rrect(r, r.h / 2.0, Some(fill), edge(t));
}

/// An app, as a list or a heading shows it.
#[derive(Clone, Copy, Default, Debug)]
pub struct AppLine<'a> {
    pub app: u32,
    pub name: &'a str,
    pub path: &'a str,
    /// Publisher or signer. It gives way when there is no room.
    pub by: &'a str,
    pub procs: u32,
    /// Shows a triangle after the name.
    pub running: bool,
}

const TEXT: Font = font(14, 400);
const NAME: Font = font(14, 500);
const COUNT: Font = font(12, 500);

/// Icon, name, triangle, number of processes and publisher, in one line in the middle of `r`.
/// Returns where it ends. The widget is up to the caller.
pub fn app_name(g: &mut Gfx, ui: &mut Ui, r: Rect, app: &AppLine, t: &Theme) -> f32 {
    let snap = |v: f32| (v * g.scale()).round() / g.scale();
    let mid = r.y + r.h / 2.0;
    let end = r.x + r.w;
    let at = rect(snap(r.x), snap(mid - ICON / 2.0), ICON, ICON);
    ui.icons.draw(g, app.app, app.path, at, t);

    let x = r.x + 24.0;
    let room = (end - x).max(0.0);
    let count = (app.procs > 1).then(|| format!("\u{D7}{}", app.procs));
    let count_w = count
        .as_ref()
        .map_or(0.0, |c| g.text_width(c, COUNT).ceil() + 1.0);
    let extra =
        if app.running { 14.0 } else { 0.0 } + if count_w > 0.0 { count_w + 6.0 } else { 0.0 };
    let by_w = if app.by.is_empty() {
        0.0
    } else {
        g.text_width(app.by, TEXT).ceil() + 13.0
    };
    // The publisher gives way first, but a long name leaves it a part.
    let most = (room - extra - by_w).max((room - extra) * 0.65).max(0.0);
    let name_w = (g.text_width(app.name, NAME).ceil() + 1.0).min(most);
    let at = rect(x, r.y, name_w, r.h);
    g.text(app.name, at, NAME, t.text, Align::Left);
    let mut x = x + name_w;
    if app.running {
        let left = x + 8.0;
        let shape = [(left, mid - 3.5), (left + 5.5, mid), (left, mid + 3.5)];
        g.gradient_fill(&shape, t.accent, t.accent);
        x += 14.0;
    }
    if let Some(count) = count {
        let at = rect(x + 6.0, r.y, count_w, r.h);
        g.text(&count, at, COUNT, t.text_secondary, Align::Left);
        x += 6.0 + count_w;
    }
    let left = end - x - 12.0;
    if left >= 24.0 && by_w > 0.0 {
        let at = rect(x + 12.0, r.y, left, r.h);
        g.text(app.by, at, TEXT, t.text_secondary, Align::Left);
        x += (by_w - 1.0).min(left + 12.0);
    }
    x
}
