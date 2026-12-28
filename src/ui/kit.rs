//! Drawing that all screens share. A2.
//!
//! What can be used with the mouse draws itself and adds its widget to `ui`, with `id` as the
//! action too.

use crate::ui::appicons::ICON;
use crate::ui::gfx::{Align, Font, Gfx, Rect};
use crate::ui::parts;
use crate::ui::theme::{Color, Theme};
use crate::ui::widgets::{high_contrast_theme, Role, Ui, Widget};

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
    Color(channel(24) | channel(16) | channel(8) | channel(0))
}

/// `c`, of which `part` is seen.
pub fn faded(c: Color, part: f32) -> Color {
    let alpha = ((c.0 >> 24) as f32 * part.clamp(0.0, 1.0)) as u32;
    Color(c.0 & 0x00FF_FFFF | alpha << 24)
}

/// What a button is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Look {
    Plain,
    /// What most people want.
    Main,
    /// Something is lost.
    Danger,
}

const LABEL: Font = font(13, 500);

/// The fill of `id`: from `rest` to `hot` under the pointer, a little darker while pressed.
pub fn hover(ui: &Ui, id: u32, rest: Color, hot: Color, t: &Theme) -> Color {
    let heat = ui.heat(id);
    let fill = mix(rest, hot, heat.min(1.0));
    if heat > 1.0 && !high_contrast_theme(t) {
        mix(fill, t.text, 0.08 * (heat - 1.0))
    } else {
        fill
    }
}

/// What lies over a surface that only shows under the pointer, more of it while pressed. The same
/// for rail, rows and icons, on glass and on solid ground. `None` at rest.
pub fn lit(ui: &Ui, id: u32, t: &Theme) -> Option<Color> {
    let heat = ui.heat(id);
    let part = 0.09 * heat.min(1.0) + 0.07 * (heat - 1.0).max(0.0);
    let ink = if high_contrast_theme(t) {
        t.panel
    } else {
        t.text
    };
    (heat > 0.0).then(|| faded(ink, part))
}

/// The shape of a button, without text and widget.
pub fn pill(g: &mut Gfx, ui: &Ui, id: u32, r: Rect, t: &Theme) {
    let fill = hover(ui, id, t.period_button, t.nav_pill, t);
    g.rrect(r, r.h / 2.0, Some(fill), edge(t));
}

/// Width that `button` needs for `text`.
pub fn button_width(g: &mut Gfx, text: &str) -> f32 {
    g.text_width(text, LABEL).ceil() + 33.0
}

/// A button with text. 28 to 32 high.
#[allow(clippy::too_many_arguments)]
pub fn button(
    g: &mut Gfx,
    ui: &mut Ui,
    id: u32,
    r: Rect,
    text: &str,
    look: Look,
    enabled: bool,
    t: &Theme,
) {
    let ink = if !enabled {
        g.rrect(r, r.h / 2.0, Some(t.action_button_disabled), edge(t));
        t.text_secondary
    } else if look == Look::Plain {
        pill(g, ui, id, r, t);
        t.text
    } else {
        let (fill, ink) = match look {
            Look::Danger => (t.clear_all, t.on_clear_all),
            _ => (t.accent, t.on_accent),
        };
        let lit = match high_contrast_theme(t) {
            true => fill,
            false => mix(fill, t.text, 0.12),
        };
        let fill = hover(ui, id, fill, lit, t);
        g.rrect(r, r.h / 2.0, Some(fill), None);
        ink
    };
    let at = rect(r.x + 16.0, r.y, (r.w - 32.0).max(0.0), r.h);
    g.text(text, at, LABEL, ink, Align::Center);
    ui.add(Widget {
        action: id,
        enabled,
        ..Widget::new(id, Role::Button, r, text)
    });
}

/// A button with an icon above its text, 108 by 52, for the actions of an app.
#[allow(clippy::too_many_arguments)]
pub fn tile(
    g: &mut Gfx,
    ui: &mut Ui,
    id: u32,
    r: Rect,
    icon: &str,
    text: &str,
    enabled: bool,
    t: &Theme,
) {
    let (fill, ink) = if !enabled {
        (t.action_button_disabled, t.text_secondary)
    } else {
        (hover(ui, id, t.action_button, t.nav_pill, t), t.text)
    };
    g.rrect(r, 8.0, Some(fill), edge(t));
    let at = rect(r.x + r.w / 2.0 - 9.0, r.y + 8.0, 18.0, 18.0);
    g.icon(icon, at, ink);
    let at = rect(r.x + 4.0, r.y + r.h - 23.0, r.w - 8.0, 18.0);
    g.text(text, at, COUNT, ink, Align::Center);
    ui.add(Widget {
        action: id,
        enabled,
        ..Widget::new(id, Role::Button, r, text)
    });
}

/// A button that is only an icon, in the middle of `r`. Its shape shows under the pointer.
pub fn icon_button(
    g: &mut Gfx,
    ui: &mut Ui,
    id: u32,
    r: Rect,
    (icon, size): (&str, f32),
    name: &str,
    t: &Theme,
) {
    if let Some(fill) = lit(ui, id, t) {
        g.rrect(r, r.w.min(r.h) / 2.0, Some(fill), edge(t));
    }
    let (x, y) = (r.x + (r.w - size) / 2.0, r.y + (r.h - size) / 2.0);
    g.icon(icon, rect(x, y, size, size), t.text);
    ui.add(Widget {
        action: id,
        ..Widget::new(id, Role::Button, r, name)
    });
}

/// Width that `choice` needs for `text`.
pub fn choice_width(g: &mut Gfx, text: &str) -> f32 {
    g.text_width(text, LABEL).ceil() + 43.0
}

/// A button with the value that is chosen and an arrow, 28 high. It opens a menu, for which `id`
/// is the owner and `r` the anchor.
pub fn choice(
    g: &mut Gfx,
    ui: &mut Ui,
    id: u32,
    r: Rect,
    text: &str,
    name: impl Into<String>,
    t: &Theme,
) {
    pill(g, ui, id, r, t);
    let at = rect(r.x + 12.0, r.y, (r.w - 42.0).max(0.0), r.h);
    g.text(text, at, LABEL, t.text, Align::Left);
    let at = rect(r.x + r.w - 26.0, r.y + r.h / 2.0 - 7.0, 14.0, 14.0);
    g.icon("alt_arrow_down", at, t.text);
    ui.add(Widget {
        action: id,
        expanded: Some(false),
        ..Widget::new(id, Role::Button, r, name)
    });
}

/// A switch at the right end of the row `r`, all of which can be clicked. The caller draws the
/// rest of the row, which says what `name` says.
#[allow(clippy::too_many_arguments)]
pub fn switch(
    g: &mut Gfx,
    ui: &mut Ui,
    id: u32,
    r: Rect,
    name: &str,
    on: bool,
    enabled: bool,
    t: &Theme,
) {
    let at = rect(r.x + r.w - 40.0, r.y + (r.h - 20.0) / 2.0, 40.0, 20.0);
    let contrast = high_contrast_theme(t);
    let part = ui.eased(id, f32::from(u8::from(on)));
    let full = mix(t.switch_off, t.switch_on, part.clamp(0.0, 1.0));
    let (fill, knob) = match (contrast, enabled) {
        (true, _) if on => (full, t.on_accent),
        (true, _) => (t.bg_bottom, t.text),
        (_, true) => (
            full,
            mix(Color(0xFFFF_FFFF), t.on_accent, part.clamp(0.0, 1.0)),
        ),
        (_, false) => (
            mix(t.panel, full, 0.4),
            mix(t.panel, Color(0xFFFF_FFFF), 0.6),
        ),
    };
    g.rrect(at, 10.0, Some(fill), edge(t));
    // Under the pointer the knob grows a little, and it stretches while pressed.
    let heat = if enabled { ui.heat(id) } else { 0.0 };
    let grow = 2.0 * heat.min(1.0);
    let long = 14.0 + grow + 3.0 * (heat - 1.0).max(0.0);
    let left = at.x + 3.0 - grow / 2.0;
    let x = left + part * (34.0 + grow - long);
    let knob_at = rect(x, at.y + 3.0 - grow / 2.0, long, 14.0 + grow);
    g.rrect(knob_at, knob_at.h / 2.0, Some(knob), None);
    ui.add(Widget {
        action: id,
        enabled,
        selected: on,
        ..Widget::new(id, Role::Switch, r, name)
    });
}

/// The box of a check box, 18 wide and high. `None`: only some of what it stands for is on. The
/// widget is up to the caller.
pub fn tick(g: &mut Gfx, ui: &mut Ui, id: u32, (x, y): (f32, f32), on: Option<bool>, t: &Theme) {
    let at = rect(x, y, 18.0, 18.0);
    let full = on != Some(false);
    let part = ui.eased(id, f32::from(u8::from(full))).clamp(0.0, 1.0);
    let line = mix(t.text_secondary, t.text, ui.heat(id).min(1.0));
    let inner = rect(at.x + 0.75, at.y + 0.75, 16.5, 16.5);
    g.rrect(inner, 4.0, lit(ui, id, t), Some((line, 1.5)));
    if part > 0.0 {
        g.rrect(at, 4.0, Some(faded(t.accent, part)), None);
        let tick = [(x + 4.5, y + 9.5), (x + 7.7, y + 12.7), (x + 13.5, y + 5.7)];
        let dash = [(x + 5.0, y + 9.0), (x + 13.0, y + 9.0)];
        let shape = if on.is_none() { &dash[..] } else { &tick };
        g.polyline(shape, faded(t.on_accent, part), 1.8);
    }
}

/// A check box with its text, at the left of `r`.
pub fn check(g: &mut Gfx, ui: &mut Ui, id: u32, r: Rect, text: &str, on: bool, t: &Theme) {
    let y = r.y + (r.h - 18.0) / 2.0;
    tick(g, ui, id, (r.x, y), Some(on), t);
    let w = (g.text_width(text, TEXT).ceil() + 1.0).min((r.w - 28.0).max(0.0));
    let at = rect(r.x + 28.0, r.y, w, r.h);
    parts::lines(g, text, at, TEXT, t.text);
    let all = rect(r.x, r.y, 28.0 + w, r.h);
    ui.add(Widget {
        action: id,
        selected: on,
        ..Widget::new(id, Role::Switch, all, text)
    });
}

/// The ground for things that belong together.
pub fn card(g: &mut Gfx, r: Rect, t: &Theme) {
    g.rrect(r, 8.0, Some(t.card), edge(t));
}

/// The name of a group of things, above them. 20 high.
pub fn heading(g: &mut Gfx, ui: &mut Ui, id: u32, r: Rect, text: &str, t: &Theme) {
    g.text(text, r, font(13, 700), t.text_secondary, Align::Left);
    ui.add(Widget::new(id, Role::Text, r, text));
}

/// A word on a colored ground, such as "Unsigned", with its left end at `x` and its middle at
/// `mid`. Returns its right end. What it says has to be in the name or value of a widget.
pub fn tag(
    g: &mut Gfx,
    (x, mid): (f32, f32),
    text: &str,
    (fill, ink): (Color, Color),
    t: &Theme,
) -> f32 {
    let w = g.text_width(text, COUNT).ceil() + 17.0;
    let r = rect(x, mid - 10.0, w, 20.0);
    g.rrect(r, 10.0, Some(fill), edge(t));
    g.text(text, r, COUNT, ink, Align::Center);
    x + w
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
