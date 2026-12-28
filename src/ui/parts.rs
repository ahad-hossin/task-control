//! What all pages have in common, so that they look and work as one: margins, rows, the search
//! field, filter chips, group names, quiet marks, and what is said where there is nothing to
//! list. Buttons, switches and the like are in `kit.rs`.
//!
//! The window draws the ground of a page. So nothing here is mixed with a color of the ground:
//! what is pale is see-through.

use crate::ui::appicons::ICON;
use crate::ui::gfx::{Align, Font, Gfx, Rect};
use crate::ui::kit::{self, edge, faded, font, rect};
use crate::ui::theme::{Color, Theme};
use crate::ui::widgets::{high_contrast_theme, Role, TextBox, Ui, Widget};

/// Space at the left and right of everything on a page. Text and icons begin exactly there.
pub const MARGIN: f32 = 16.0;
/// From the title bar to the first thing on a page.
pub const TOP: f32 = 12.0;
/// Every row of every list.
pub const ROW_H: f32 = 36.0;
/// How far the ground of a row goes into the margins, so that its content lines up with the page.
pub const BLEED: f32 = 8.0;
/// Height of the line with the search field.
pub const SEARCH_H: f32 = 32.0;
/// Space between controls in one line.
pub const GAP: f32 = 8.0;
/// Where the name in a row begins, after its icon.
pub const INDENT: f32 = 28.0;

pub const TEXT: Font = font(14, 400);
pub const NAME: Font = font(14, 500);
pub const SMALL: Font = font(13, 400);
pub const HEADING: Font = font(13, 700);
pub const LABEL: Font = font(13, 500);
pub const COUNT: Font = font(12, 500);

/// The widget of a row whose content is `r`: with the space around it, up to the scroll bar.
pub fn row(r: Rect) -> Rect {
    rect(r.x - BLEED, r.y, r.w + BLEED + 3.0, r.h)
}

/// The ground of a row that is chosen or under the pointer. `r` is the row as wide as its
/// content.
pub fn ground(g: &mut Gfx, ui: &Ui, id: u32, r: Rect, chosen: bool, t: &Theme) {
    let part = if chosen {
        0.08
    } else {
        0.05 * ui.heat(id).min(1.0)
    };
    if part <= 0.0 {
        return;
    }
    let at = rect(
        r.x - BLEED,
        r.y + 1.0,
        r.w + BLEED + 5.0,
        (r.h - 2.0).max(0.0),
    );
    g.rrect(at, 8.0, Some(faded(t.text, part)), edge(t));
}

/// `y` on a whole pixel, or icons and thin lines get soft.
pub fn snap(g: &Gfx, y: f32) -> f32 {
    (y * g.scale()).round() / g.scale()
}

/// The least width at which `text` takes two lines.
pub fn half_width(g: &mut Gfx, text: &str, f: Font) -> f32 {
    let whole = g.text_width(text, f);
    let ends = text.match_indices(' ').map(|(at, _)| at);
    let widths = ends.map(|at| {
        let (a, b) = text.split_at(at);
        g.text_width(a, f).max(g.text_width(b.trim_start(), f))
    });
    widths.fold(whole, f32::min).ceil() + 1.0
}

/// `text` in the middle of `r`: on one line, else on more or in a smaller font, whatever has room.
/// What does not fit even then ends in an ellipsis.
#[cfg_attr(test, track_caller)]
pub fn lines(g: &mut Gfx, text: &str, r: Rect, f: Font, ink: Color) {
    let sized = |size| font(size, f.weight);
    let least = f.size.min(12);
    let one = |g: &mut Gfx, size| g.text_width(text, sized(size)).ceil() <= r.w;
    // One size less is hardly seen.
    for size in [f.size, f.size.saturating_sub(1).max(least)] {
        if one(g, size) {
            return g.text(text, r, sized(size), ink, Align::Left);
        }
    }
    for size in (least..=f.size).rev() {
        let f = sized(size);
        // A word is not broken. Below the last line is space that nobody misses.
        let mut words = text.split_whitespace();
        let high = g.paragraph(text, (0.0, 0.0), r.w, f, None);
        if high <= r.h + 6.0 && words.all(|w| g.text_width(w, f).ceil() <= r.w) {
            let y = snap(g, r.y + (r.h - high) / 2.0);
            g.paragraph(text, (r.x, y), r.w, f, Some(ink));
            return;
        }
    }
    let size = (least..=f.size).rev().find(|s| one(g, *s));
    g.text(text, r, sized(size.unwrap_or(f.size)), ink, Align::Left);
}

/// The height that `lines` needs for `text`: `one` for one line, else that of all.
pub fn lines_h(g: &mut Gfx, text: &str, w: f32, f: Font, one: f32) -> f32 {
    let least = font(f.size.saturating_sub(1).max(f.size.min(12)), f.weight);
    match g.text_width(text, least).ceil() <= w {
        true => one,
        false => g.paragraph(text, (0.0, 0.0), w, f, None).max(one),
    }
}

/// A field to type into, with an icon at its left and, once there is text, a button `clear` at
/// its right.
#[allow(clippy::too_many_arguments)]
pub fn field(
    g: &mut Gfx,
    ui: &mut Ui,
    id: u32,
    r: Rect,
    text: &TextBox,
    (icon, hint, name): (&str, &str, &str),
    clear: u32,
    t: &Theme,
) {
    let focused = ui.focus == Some(id);
    // For the keyboard the window draws its own ring.
    let line = edge(t).or((focused && !ui.keyboard).then_some((t.focus, 1.0)));
    g.rrect(r, r.h / 2.0, Some(t.search), line);
    if !focused && ui.hot == Some(id) {
        g.rrect(r, r.h / 2.0, Some(faded(t.text, 0.03)), None);
    }
    let at = rect(r.x + 12.0, r.y + (r.h - 16.0) / 2.0, 16.0, 16.0);
    g.icon(icon, at, t.text_secondary);
    let mut own = r;
    if !text.text.is_empty() {
        own.w = (r.w - 32.0).max(0.0);
    }
    let line = rect(r.x + 36.0, r.y, (own.w - 48.0).max(0.0), r.h);
    text.draw(g, line, hint, focused, t);
    ui.add(Widget {
        value: text.text.clone(),
        ..Widget::new(id, Role::Edit, own, name)
    });
    if own.w < r.w {
        let at = rect(r.x + r.w - 30.0, r.y + (r.h - 28.0) / 2.0, 28.0, 28.0);
        kit::icon_button(g, ui, clear, at, ("close", 14.0), t!("Clear search"), t);
    }
}

/// An app: its icon at the left end of `r` and its name, cut off at the right end. Returns where
/// the name ends. The widget is up to the caller.
pub fn app(
    g: &mut Gfx,
    ui: &mut Ui,
    r: Rect,
    (id, path, name): (u32, &str, &str),
    (font, ink): (Font, Color),
    t: &Theme,
) -> f32 {
    let at = rect(
        (r.x * g.scale()).round() / g.scale(),
        snap(g, r.y + (r.h - ICON) / 2.0),
        ICON,
        ICON,
    );
    ui.icons.draw(g, id, path, at, t);
    let x = r.x + INDENT;
    let w = (g.text_width(name, font).ceil() + 1.0).min((r.w - INDENT).max(0.0));
    g.text(name, rect(x, r.y, w, r.h), font, ink, Align::Left);
    x + w
}

/// A filter that is on. A click takes it away. Returns its right end; nothing is drawn, and `x`
/// is returned, when there is no room up to `end`.
pub fn chip(
    g: &mut Gfx,
    ui: &mut Ui,
    (id, action): (u32, u32),
    (x, y, end): (f32, f32, f32),
    text: &str,
    t: &Theme,
) -> f32 {
    let w = chip_width(g, text).min(end - x);
    if w < 60.0 {
        return x;
    }
    let at = rect(x, y, w, 28.0);
    kit::pill(g, ui, id, at, t);
    let label = rect(x + 12.0, y, w - 42.0, 28.0);
    g.text(text, label, LABEL, t.text, Align::Left);
    g.icon("close", rect(x + w - 24.0, y + 8.0, 12.0, 12.0), t.text);
    ui.add(Widget {
        action,
        ..Widget::new(
            id,
            Role::Button,
            at,
            tf!("Remove filter: {text}", text = text),
        )
    });
    x + w
}

/// The filters that are on, each with its ID and action, one after the other from the top of `r` and
/// on as many lines as they need. Returns the height of all, with the space below.
pub fn chips(
    g: &mut Gfx,
    ui: &mut Ui,
    r: Rect,
    all: impl IntoIterator<Item = (u32, u32, String)>,
    t: &Theme,
) -> f32 {
    const STEP: f32 = 36.0;
    let (mut x, mut y) = (r.x, r.y);
    for (id, action, text) in all {
        if x > r.x && x + chip_width(g, &text) > r.x + r.w {
            (x, y) = (r.x, y + STEP);
        }
        x = chip(g, ui, (id, action), (x, y, r.x + r.w), &text, t) + GAP;
    }
    match x > r.x {
        true => y + STEP - r.y,
        false => 0.0,
    }
}

fn chip_width(g: &mut Gfx, text: &str) -> f32 {
    g.text_width(text, LABEL).ceil() + 43.0
}

/// The space between two tabs.
pub const TAB_GAP: f32 = 6.0;

/// The card of a tab, without its text: it has to look like something to click before the pointer
/// is over it.
pub fn tab_card(g: &mut Gfx, ui: &Ui, id: u32, r: Rect, on: bool, t: &Theme) {
    let heat = ui.heat(id).min(1.0);
    let (fill, line) = match on {
        true => (faded(t.accent, 0.16), (t.accent, 1.5)),
        false => (
            faded(t.text, 0.05 + 0.06 * heat),
            edge(t).unwrap_or((faded(t.text, 0.1 + 0.12 * heat), 1.0)),
        ),
    };
    g.rrect(r, 8.0, Some(fill), Some(line));
}

/// A tab of a page, 32 high, whose card begins at `x`. Returns where the next one begins.
pub fn tab(
    g: &mut Gfx,
    ui: &mut Ui,
    id: u32,
    (x, y): (f32, f32),
    (name, on): (&str, bool),
    t: &Theme,
) -> f32 {
    const PAD: f32 = 14.0;
    let w = g.text_width(name, font(14, 600)).ceil() + 1.0;
    let at = rect(x, y, w + 2.0 * PAD, 32.0);
    tab_card(g, ui, id, at, on, t);
    let ink = match on || ui.hot == Some(id) {
        true => t.text,
        false => t.text_secondary,
    };
    let text = rect(x + PAD, y, w, 32.0);
    g.text(name, text, font(14, 600), ink, Align::Left);
    ui.add(Widget {
        action: id,
        selected: on,
        ..Widget::new(id, Role::Tab, at, name)
    });
    x + at.w + TAB_GAP
}

/// The name of a group of rows, and how many there are.
pub fn group(g: &mut Gfx, r: Rect, name: &str, count: &str, t: &Theme) {
    let count_w = g.text_width(count, COUNT).ceil() + 1.0;
    let w = (g.text_width(name, HEADING).ceil() + 1.0).min((r.w - count_w - GAP).max(0.0));
    let at = rect(r.x, r.y, w, r.h);
    g.text(name, at, HEADING, t.text_secondary, Align::Left);
    let at = rect(r.x + w + GAP, r.y, count_w, r.h);
    g.text(count, at, COUNT, t.text_secondary, Align::Left);
}

/// Width of `mark`.
pub fn mark_width(g: &mut Gfx, word: &str) -> f32 {
    g.text_width(word, COUNT).ceil() + 17.0
}

/// A word about a row, such as "Suspended": seen, but quieter than the name. Returns its right
/// end. What it says has to be in the name or value of a widget.
pub fn mark(g: &mut Gfx, at: (f32, f32), word: &str, t: &Theme) -> f32 {
    let fill = match high_contrast_theme(t) {
        true => t.bg_bottom,
        false => faded(t.text, 0.06),
    };
    kit::tag(g, at, word, (fill, t.text_secondary), t)
}

/// What is said where a list would be: what is the matter, what that means or what to do now,
/// and a button for it (ID, which is the action too, and text).
pub fn say(
    g: &mut Gfx,
    ui: &mut Ui,
    id: u32,
    r: Rect,
    (title, text): (&str, &str),
    button: Option<(u32, &str)>,
    t: &Theme,
) {
    if r.w < 40.0 || r.h < 24.0 {
        return;
    }
    // Not wider than it is easy to read.
    let most = (r.w - 2.0 * MARGIN).min(440.0);
    let text_w = (g.text_width(text, SMALL).ceil() + 1.0).min(most);
    let text_h = match text {
        "" => 0.0,
        _ => g.paragraph(text, (0.0, 0.0), text_w, SMALL, None),
    };
    let high = 24.0 + text_h + if button.is_some() { 44.0 } else { 0.0 };
    // Above the middle, where the eye is, and never too low to be seen.
    let top = snap(g, r.y + ((r.h - high) * 0.35).clamp(0.0, 120.0));
    let bottom = r.y + r.h;
    let at = rect(r.x, top, r.w, 24.0);
    g.text(title, at, NAME, t.text, Align::Center);
    let mut y = top + 24.0;
    let mut all = title.to_string();
    if !text.is_empty() {
        if y + text_h <= bottom {
            let x = r.x + (r.w - text_w) / 2.0;
            g.paragraph(text, (x, y), text_w, SMALL, Some(t.text_secondary));
            y += text_h;
        }
        all = format!("{title}. {text}");
    }
    ui.add(Widget::new(
        id,
        Role::Text,
        rect(r.x, top, r.w, y - top),
        all,
    ));
    if let Some((id, label)) = button.filter(|_| y + 44.0 <= bottom) {
        let w = kit::button_width(g, label);
        let at = rect(r.x + (r.w - w) / 2.0, y + 16.0, w, 28.0);
        kit::button(g, ui, id, at, label, kit::Look::Plain, true, t);
    }
}

/// A button that is only text until it is under the pointer, 28 high. `chosen` is for one of
/// several: whether it is the one that is on. The text begins 8 after `r.x`.
#[allow(clippy::too_many_arguments)]
pub fn plain(
    g: &mut Gfx,
    ui: &mut Ui,
    id: u32,
    r: Rect,
    text: &str,
    chosen: Option<bool>,
    name: impl Into<String>,
    t: &Theme,
) {
    let part = match chosen {
        Some(true) => 0.10,
        _ => 0.06 * ui.heat(id).min(1.0),
    };
    if part > 0.0 {
        g.rrect(r, 8.0, Some(faded(t.text, part)), edge(t));
    }
    let ink = if chosen != Some(false) || ui.hot == Some(id) {
        t.text
    } else {
        t.text_secondary
    };
    let at = rect(r.x + 8.0, r.y, (r.w - 16.0).max(0.0), r.h);
    g.text(text, at, COUNT, ink, Align::Left);
    ui.add(Widget {
        action: id,
        selected: chosen == Some(true),
        ..Widget::new(id, Role::Button, r, name)
    });
}

/// Width that `plain` needs for `text`.
pub fn plain_width(g: &mut Gfx, text: &str) -> f32 {
    g.text_width(text, COUNT).ceil() + 17.0
}
