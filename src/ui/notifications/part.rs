//! What an open entry is made of, and how it is drawn.

use std::borrow::Cow;

use crate::ai::Level;
use crate::ui::gfx::{Align, Font, Gfx, Rect};
use crate::ui::kit::{self, edge, faded, rect, Look};
use crate::ui::parts::{self, HEADING, INDENT, NAME, SMALL, TEXT};
use crate::ui::theme::Theme;
use crate::ui::widgets::{high_contrast_theme, Role, Ui, Widget};

use super::flag::level_name;
use super::picture::{self, Picture};

/// Width of the names of the facts.
const LABEL_W: f32 = 132.0;
/// Between the buttons that do something and those that leave it alone.
const APART: f32 = 24.0;

#[derive(Clone, PartialEq, Debug)]
pub(in crate::ui) struct Button {
    pub id: u32,
    pub label: Cow<'static, str>,
    /// For a screen reader.
    pub name: String,
    pub enabled: bool,
    /// What we would do. One at most in an entry.
    pub main: bool,
}

/// One thing in an entry. All of them are measured before the ground is drawn.
#[derive(Clone, PartialEq, Debug)]
pub(in crate::ui) enum Part {
    /// Everything that comes from the AI: who, how bad, why, what it saw, what it would do.
    Ai {
        who: String,
        level: Level,
        reason: String,
        evidence: Vec<String>,
        suggests: &'static str,
    },
    Head(&'static str),
    /// Our own word on it, and whether it is a warning.
    Verdict(String, bool),
    /// It is over, or done.
    Over(String),
    /// Why Task Control tells it.
    Why(String),
    Fact(String, String, Option<Button>),
    Picture(Picture),
    /// Side by side; a group stays together. The first are the ones that do something.
    Buttons(Vec<Vec<Button>>, Line),
    Hint(String),
    Space(f32),
}

/// How a line of buttons looks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::ui) enum Line {
    /// Decisions.
    Full,
    /// What only shows something.
    Quiet,
}

pub(in crate::ui) type Card = Vec<(Part, f32)>;

const REASON: Font = TEXT;
const AI_PAD: f32 = 12.0;

impl Part {
    /// Space above it.
    pub fn gap(&self) -> f32 {
        match self {
            Part::Ai { .. } => 4.0,
            Part::Head(_) => 20.0,
            Part::Why(_) => 0.0,
            Part::Verdict(..) => 4.0,
            Part::Over(_) => 10.0,
            Part::Picture(_) => 24.0,
            Part::Fact(..) => 4.0,
            Part::Buttons(_, Line::Full) => 20.0,
            Part::Buttons(_, Line::Quiet) => 8.0,
            Part::Hint(_) => 10.0,
            Part::Space(h) => *h,
        }
    }

    /// Draws it into `r`, whose height does not count, or only measures it. Returns its height.
    pub fn draw(&self, g: &mut Gfx, ui: Option<&mut Ui>, id: u32, r: Rect, t: &Theme) -> f32 {
        let ink = |c| ui.is_some().then_some(c);
        let (text, gray) = (ink(t.text), ink(t.text_secondary));
        match self {
            Part::Ai {
                who,
                level,
                reason,
                evidence,
                suggests,
            } => {
                let inner = rect(
                    r.x + AI_PAD + 4.0,
                    r.y + AI_PAD,
                    r.w - 2.0 * AI_PAD - 4.0,
                    0.0,
                );
                let mut y = inner.y + 20.0 + 8.0;
                let mut all = format!("{who}: {}. {reason}", level_name(*level));
                // Measured first, as the ground lies under it.
                let mut h = 28.0 + g.paragraph(reason, (0.0, 0.0), inner.w, REASON, None);
                let points = |g: &mut Gfx, s: &str| {
                    g.paragraph(s, (0.0, 0.0), inner.w - 16.0, SMALL, None) + 4.0
                };
                if !evidence.is_empty() {
                    h += 6.0 + evidence.iter().map(|s| points(g, s)).sum::<f32>();
                }
                if !suggests.is_empty() {
                    h += 26.0;
                }
                h += 2.0 * AI_PAD;
                let Some(ui) = ui else { return h };
                let ground = rect(r.x, r.y, r.w, h);
                g.rrect(ground, 8.0, Some(faded(t.accent, 0.08)), edge(t));
                let bar = rect(r.x, r.y + 8.0, 3.0, h - 16.0);
                g.rrect(bar, 1.5, Some(t.accent), None);
                let tag_w = parts::mark_width(g, level_name(*level));
                let line = rect(inner.x, inner.y, inner.w - tag_w - 8.0, 20.0);
                g.text(who, line, HEADING, t.text, Align::Left);
                let at = (inner.x + inner.w - tag_w, inner.y + 10.0);
                draw_level(g, at, *level, level_name(*level), t);
                y += g.paragraph(reason, (inner.x, y), inner.w, REASON, text);
                if !evidence.is_empty() {
                    y += 6.0;
                    all = format!("{all} {} ", t!("It saw:"));
                }
                for s in evidence {
                    let dot = rect(inner.x + 4.0, y + 7.0, 4.0, 4.0);
                    g.rrect(dot, 2.0, Some(t.text_secondary), None);
                    let x = inner.x + 16.0;
                    y += g.paragraph(s, (x, y), inner.w - 16.0, SMALL, text) + 4.0;
                    all += s;
                    all += ". ";
                }
                if !suggests.is_empty() {
                    let at = rect(inner.x, y + 6.0, inner.w, 20.0);
                    g.text(suggests, at, SMALL, t.text_secondary, Align::Left);
                    all += " ";
                    all += suggests;
                }
                ui.add(Widget::new(id, Role::Text, ground, all));
                h
            }
            Part::Head(name) => {
                if let Some(ui) = ui {
                    kit::heading(g, ui, id, rect(r.x, r.y, r.w, 20.0), name, t);
                }
                24.0
            }
            Part::Why(words) => {
                let h = g.paragraph(words, (r.x, r.y), r.w, TEXT, text);
                if let Some(ui) = ui {
                    let at = rect(r.x, r.y, r.w, h);
                    ui.add(Widget::new(id, Role::Text, at, words.clone()));
                }
                h
            }
            Part::Picture(picture) => {
                if let Some(ui) = ui {
                    picture.draw(g, ui, id, rect(r.x, r.y, r.w, picture::H), t);
                }
                picture::H
            }
            Part::Verdict(words, _) | Part::Over(words) => {
                let w = r.w - INDENT;
                let h = g.paragraph(words, (r.x + INDENT, r.y), w, NAME, text);
                if let Some(ui) = ui {
                    let icon = match self {
                        Part::Verdict(_, true) => "danger_triangle",
                        Part::Over(_) => "check",
                        _ => "info_circle",
                    };
                    g.icon(icon, rect(r.x, r.y + 1.0, 18.0, 18.0), t.text);
                    let at = rect(r.x, r.y, r.w, h);
                    ui.add(Widget::new(id, Role::Text, at, words.clone()));
                }
                h + 4.0
            }
            Part::Fact(label, value, button) => {
                let button_w = match button {
                    Some(b) => parts::plain_width(g, &b.label),
                    None => 0.0,
                };
                let x = r.x + LABEL_W;
                let w = (r.w - LABEL_W - button_w).max(40.0);
                // One line stands in the middle of its button.
                let top = if button.is_some() { 5.0 } else { 0.0 };
                let h = g.paragraph(value, (x, r.y + top), w - 8.0, SMALL, text);
                let label_w = LABEL_W - 8.0;
                let label_h = g
                    .paragraph(label, (0.0, 0.0), label_w, SMALL, None)
                    .max(18.0);
                let h = h.max(label_h);
                if let Some(ui) = ui {
                    let at = rect(r.x, r.y + top, label_w, label_h);
                    parts::lines(g, label, at, SMALL, t.text_secondary);
                    let at = rect(r.x, r.y + top, r.w - button_w, h);
                    ui.add(Widget::new(id, Role::Text, at, format!("{label}: {value}")));
                    if let Some(b) = button {
                        let at = rect(r.x + r.w - button_w, r.y, button_w, 28.0);
                        let name = b.name.clone();
                        parts::plain(g, ui, b.id, at, &b.label, None, name, t);
                    }
                }
                match button {
                    Some(_) => (h + 10.0).max(28.0),
                    None => h,
                }
            }
            Part::Buttons(groups, line) => {
                let width = |g: &mut Gfx, b: &Button| match line {
                    Line::Full => kit::button_width(g, &b.label),
                    Line::Quiet => parts::plain_width(g, &b.label),
                };
                let high = if *line == Line::Full { 32.0 } else { 28.0 };
                let sizes: Vec<Vec<f32>> = groups
                    .iter()
                    .map(|all| all.iter().map(|b| width(g, b)).collect())
                    .collect();
                let wide = |s: &[f32]| s.iter().sum::<f32>() + 8.0 * (s.len().max(1) - 1) as f32;
                let gaps = APART * (groups.len().max(1) - 1) as f32;
                let one_line = sizes.iter().map(|s| wide(s)).sum::<f32>() + gaps <= r.w;
                // The words of a quiet button stand in line with the rest.
                let r = match line {
                    Line::Full => r,
                    Line::Quiet => rect(r.x - 8.0, r.y, r.w + 8.0, r.h),
                };
                let (mut x, mut y) = (r.x, r.y);
                let mut ui = ui;
                for (i, (all, sizes)) in groups.iter().zip(&sizes).enumerate() {
                    if i > 0 && one_line {
                        x += APART - 8.0;
                    } else if i > 0 {
                        (x, y) = (r.x, y + high + 8.0);
                    }
                    for (b, w) in all.iter().zip(sizes) {
                        if x > r.x && x + w > r.x + r.w {
                            (x, y) = (r.x, y + high + 8.0);
                        }
                        let at = rect(x, y, *w, high);
                        if let Some(ui) = ui.as_deref_mut() {
                            match line {
                                Line::Full => {
                                    let look = if b.main { Look::Main } else { Look::Plain };
                                    kit::button(g, ui, b.id, at, &b.label, look, b.enabled, t);
                                    if let Some(w) = ui.widgets.last_mut() {
                                        w.name.clone_from(&b.name);
                                    }
                                }
                                Line::Quiet => {
                                    let name = b.name.clone();
                                    parts::plain(g, ui, b.id, at, &b.label, None, name, t);
                                }
                            }
                        }
                        x += w + 8.0;
                    }
                }
                y + high - r.y
            }
            Part::Space(_) => 0.0,
            Part::Hint(words) => {
                let h = g.paragraph(words, (r.x, r.y), r.w, SMALL, gray);
                if let Some(ui) = ui {
                    let at = rect(r.x, r.y, r.w, h);
                    ui.add(Widget::new(id, Role::Text, at, words.clone()));
                }
                h
            }
        }
    }

    pub fn has(&self, id: u32) -> bool {
        match self {
            Part::Fact(_, _, Some(b)) => b.id == id,
            Part::Buttons(all, _) => all.iter().flatten().any(|b| b.id == id),
            _ => false,
        }
    }
}

/// How bad it is, in the word `name`. Red is only for the worst.
pub(super) fn draw_level(g: &mut Gfx, at: (f32, f32), level: Level, name: &str, t: &Theme) -> f32 {
    match level {
        Level::Look => parts::mark(g, at, name, t),
        Level::Suspicious => kit::tag(g, at, name, (t.unsigned, t.on_unsigned), t),
        Level::Dangerous if high_contrast_theme(t) => parts::mark(g, at, name, t),
        Level::Dangerous => kit::tag(g, at, name, (t.clear_all, t.on_clear_all), t),
    }
}

pub(in crate::ui) fn fact(label: &str, value: impl Into<String>, button: Option<Button>) -> Part {
    Part::Fact(label.into(), value.into(), button)
}
