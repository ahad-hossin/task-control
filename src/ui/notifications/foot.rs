//! What the page shows when nothing waits, and its foot: the switch for Windows' notifications
//! and the one card about the user's own AI.

use crate::ai::{Client, ClientState};
use crate::alerts::Quiet;
use crate::lang;
use crate::recorder::{lock, WriterMsg};
use crate::ui::ai_panel::client_name;
use crate::ui::events::unix_now;

use super::*;

/// Setting, "0" when new alerts are shown in the window only.
pub(in crate::ui) const NOTIFY: &str = "alert_notices";

/// What is looked after: icon and name.
const WATCHED: [(&str, &str); 10] = [
    ("close_square", n!("Crashes")),
    ("moon_sleep", n!("Hanging apps")),
    ("cpu", n!("Processor")),
    ("database", n!("Memory")),
    ("ssd_round", n!("Disk use")),
    ("global", n!("Uploads")),
    ("temperature", n!("Heat")),
    ("server_minimalistic", n!("Disk space, health")),
    ("power", n!("Sudden restarts")),
    ("shield", n!("New programs")),
];
const CELL: (f32, f32) = (152.0, 30.0);
/// Known for a shorter time, an app has no "usual" yet.
const LEARNS: i64 = 2 * 86_400;

/// When an AI has last looked.
fn looked(name: &str, secs: i64) -> String {
    match secs {
        ..60 => tf!("{name} looked just now", name = name),
        60..3600 => tn!(
            n = secs / 60,
            "{name} looked {n} minute ago",
            "{name} looked {n} minutes ago",
            name = name
        ),
        3600..86_400 => tn!(
            n = secs / 3600,
            "{name} looked {n} hour ago",
            "{name} looked {n} hours ago",
            name = name
        ),
        _ => tn!(
            n = secs / 86_400,
            "{name} looked {n} day ago",
            "{name} looked {n} days ago",
            name = name
        ),
    }
}

/// `Last 7 days: 2 crashes, 1 app that hung`. What was recorded for less than that is not said to
/// be a week.
pub(super) fn week(q: &Quiet, now: i64) -> String {
    let whole = q.since.is_some_and(|since| now - since >= 7 * 86_400);
    let days = match whole {
        true => t!("Last 7 days"),
        false => t!("So far"),
    };
    let all = [
        (q.crashes, tn!(n = q.crashes, "{n} crash", "{n} crashes")),
        (
            q.hangs,
            tn!(n = q.hangs, "{n} app that hung", "{n} times an app hung"),
        ),
        (
            q.restarts,
            tn!(n = q.restarts, "{n} sudden restart", "{n} sudden restarts"),
        ),
    ];
    let all: Vec<String> = all.into_iter().filter(|a| a.0 > 0).map(|a| a.1).collect();
    match all.is_empty() {
        true => format!("{days}: {}", t!("no crash, nothing hung")),
        false => format!("{days}: {}", all.join(", ")),
    }
}

/// How the user's AI is doing, in one line.
pub(super) fn ai_line(clients: &[Client], on: bool, trouble: bool, now: i64) -> String {
    let name = |c: &Client| client_name(&c.name);
    let of = |state| clients.iter().filter(move |c| c.state == state);
    let last = of(ClientState::Allowed).max_by_key(|c| c.last);
    if !on {
        return t!("Your AI is switched off").into();
    }
    if trouble {
        return t!("Your AI cannot look at this PC now").into();
    }
    match (
        last,
        of(ClientState::New).next(),
        of(ClientState::Asked).next(),
    ) {
        (Some(c), ..) => match c.last {
            Some(t) => looked(&name(c), now - t),
            None => tf!("{name} may look, and has not yet", name = name(c)),
        },
        (None, _, Some(c)) => tf!("{name} waits for your answer", name = name(c)),
        (None, Some(c), _) => tf!("{name} is set up, and has not looked yet", name = name(c)),
        _ => t!("Your AI is not allowed to look").into(),
    }
}

impl Notifications {
    /// "All is well". Drawn, or only measured without `ui`, like the rest here.
    pub(super) fn well(&self, g: &mut Gfx, ui: Option<&mut Ui>, r: Rect, t: &Theme) -> f32 {
        const DISC: f32 = 44.0;
        if let Some(ui) = ui {
            let disc = rect(r.x, r.y + 8.0, DISC, DISC);
            g.rrect(disc, DISC / 2.0, Some(faded(t.accent, 0.16)), edge(t));
            let (x, y) = (disc.x, disc.y);
            let tick = [
                (x + 14.5, y + 23.0),
                (x + 19.5, y + 28.0),
                (x + 30.0, y + 16.5),
            ];
            g.polyline(&tick, t.accent, 2.5);
            let x = r.x + DISC + 16.0;
            let w = (r.x + r.w - x).max(0.0);
            let line = rect(x, r.y + 6.0, w, 28.0);
            let well = t!("All is well");
            g.text(well, line, font(20, 600), t.text, Align::Left);
            let words = t!("Nothing waits for your decision.");
            let line = rect(x, r.y + 33.0, w, 20.0);
            g.text(words, line, TEXT, t.text_secondary, Align::Left);
            let all = rect(r.x, r.y + 6.0, r.w, 50.0);
            ui.add(Widget::new(
                HEAD,
                Role::Text,
                all,
                format!("{well}. {words}"),
            ));
        }
        72.0
    }

    /// What is watched, since when, and what the last days were like.
    pub(super) fn watch(&self, g: &mut Gfx, mut ui: Option<&mut Ui>, r: Rect, t: &Theme) -> f32 {
        let q = &self.quiet;
        let now = unix_now();
        let since = match q.since {
            Some(since) if now - since >= LEARNS => tf!(
                "Task Control has watched {n} apps since {day} and knows what is usual for them. \
                 When something is wrong or out of the ordinary, it tells you here and asks what \
                 to do.",
                n = q.apps,
                day = super::alert::lower(&self.clock.day_of(since))
            ),
            _ => t!(
                "Task Control tells you here when something is wrong, and asks what to do. What is \
                 unusual for an app it can say after two days, when it knows what is usual."
            )
            .into(),
        };
        let gray = ui.is_some().then_some(t.text_secondary);
        let mut y = r.y + 16.0;
        if let Some(ui) = ui.as_deref_mut() {
            let line = rect(r.x, y, r.w, 20.0);
            kit::heading(g, ui, WATCH, line, t!("Watched for you"), t);
        }
        y += 26.0;
        // Not wider than it is easy to read.
        let w = r.w.min(620.0);
        let h = g.paragraph(&since, (r.x, y), w, SMALL, gray);
        if let Some(ui) = ui.as_deref_mut() {
            ui.add(Widget::new(
                WATCH + 1,
                Role::Text,
                rect(r.x, y, w, h),
                since,
            ));
        }
        y += h + 12.0;
        let names = WATCHED.map(|w| g.text_width(lang::get(w.1), SMALL).ceil() + 31.0);
        let least = names.into_iter().fold(CELL.0, f32::max);
        let wide = ((r.w / least) as usize).clamp(1, 5);
        let cell = r.w / wide as f32;
        if let Some(ui) = ui.as_deref_mut() {
            for (i, (icon, name)) in WATCHED.iter().enumerate() {
                let (col, row) = ((i % wide) as f32, (i / wide) as f32);
                let at = rect(r.x + col * cell, y + row * CELL.1, cell, CELL.1);
                let mark = rect(at.x, parts::snap(g, at.y + 7.0), 16.0, 16.0);
                g.icon(icon, mark, t.text_secondary);
                let line = rect(at.x + 26.0, at.y, at.w - 30.0, at.h);
                g.text(lang::get(name), line, SMALL, t.text, Align::Left);
            }
            let rows = WATCHED.len().div_ceil(wide) as f32;
            let all = WATCHED.map(|w| lang::get(w.1)).join(", ");
            let at = rect(r.x, y, r.w, rows * CELL.1);
            ui.add(Widget::new(WATCH + 2, Role::Text, at, all));
        }
        y += WATCHED.len().div_ceil(wide) as f32 * CELL.1 + 8.0;
        if let Some(ui) = ui {
            let button = t!("Show in Events");
            let button_w = parts::plain_width(g, button);
            let text = week(q, now);
            let w = (g.text_width(&text, NAME).ceil() + 1.0).min(r.w - button_w - 8.0);
            let line = rect(r.x, y, w, 28.0);
            g.text(&text, line, NAME, t.text, Align::Left);
            ui.add(Widget::new(WATCH + 3, Role::Text, line, text));
            if q.crashes + q.hangs + q.restarts > 0 {
                let at = rect(line.x + w + 4.0, y, button_w, 28.0);
                parts::plain(g, ui, TO_EVENTS, at, button, None, button, t);
            }
        }
        y + 28.0 + 8.0 - r.y
    }

    fn notifies(&self) -> bool {
        lock(&self.shared.settings)
            .get(NOTIFY)
            .is_none_or(|v| v != "0")
    }

    pub(super) fn switch_notify(&self) {
        let value = if self.notifies() { "0" } else { "1" };
        let Some(writer) = self.shared.writer.get() else {
            return;
        };
        if writer
            .send(WriterMsg::Setting(NOTIFY.into(), value.into()))
            .is_ok()
        {
            // The writer does the same and tells everyone, but can be busy for a while.
            lock(&self.shared.settings).insert(NOTIFY.into(), value.into());
        }
    }

    /// The switch, and the user's own AI: a card until there is one, then a line.
    pub(super) fn foot(&self, g: &mut Gfx, ui: Option<&mut Ui>, r: Rect, t: &Theme) -> f32 {
        let mut ui = ui;
        let mut y = r.y + 20.0;
        if let Some(ui) = ui.as_deref_mut() {
            let row = rect(r.x, y, r.w, 36.0);
            g.icon("bell", rect(row.x, y + 10.0, 16.0, 16.0), t.text_secondary);
            let text = t!("Also tell me with a Windows notification");
            let line = rect(row.x + INDENT, y, row.w - INDENT - 56.0, row.h);
            g.text(text, line, SMALL, t.text, Align::Left);
            kit::switch(g, ui, TRAY, row, text, self.notifies(), true, t);
        }
        y += 36.0 + 4.0;
        if !self.ais.is_empty() {
            if let Some(ui) = ui {
                let row = rect(r.x, y, r.w, 36.0);
                parts::ground(g, ui, YOUR_AI, row, false, t);
                g.icon("user", rect(row.x, y + 10.0, 16.0, 16.0), t.text_secondary);
                let on = ai_panel::is_on(&self.shared);
                let trouble = lock(&self.shared.ai_access).trouble().is_some();
                let text = ai_line(&self.ais, on, trouble, unix_now());
                let line = rect(row.x + INDENT, y, row.w - INDENT - 28.0, row.h);
                g.text(&text, line, SMALL, t.text, Align::Left);
                let at = rect(row.x + row.w - 16.0, y + 11.0, 14.0, 14.0);
                g.icon("alt_arrow_right", at, t.text_secondary);
                ui.add(Widget {
                    action: YOUR_AI,
                    ..Widget::new(
                        YOUR_AI,
                        Role::Button,
                        parts::row(row),
                        format!("{}: {text}", t!("Your AI")),
                    )
                });
            }
            return y + 36.0 - r.y;
        }
        y += 8.0;
        let title = t!("Let your own AI look too");
        let words = t!(
            "Claude or another AI can read what runs here and flag what seems wrong. It changes \
             nothing: only you decide."
        );
        let button = t!("Set up", "verb");
        let button_w = kit::button_width(g, button);
        let inner = r.w - 2.0 * 16.0 - INDENT - button_w - 24.0;
        let h = g.paragraph(words, (0.0, 0.0), inner, SMALL, None);
        let card = rect(r.x, y, r.w, 14.0 + 22.0 + h + 14.0);
        if let Some(ui) = ui {
            g.rrect(card, 12.0, Some(faded(t.text, 0.04)), edge(t));
            let x = card.x + 16.0;
            g.icon("user", rect(x, card.y + 17.0, 16.0, 16.0), t.text);
            let line = rect(x + INDENT, card.y + 14.0, inner, 20.0);
            g.text(title, line, NAME, t.text, Align::Left);
            let at = (x + INDENT, card.y + 36.0);
            g.paragraph(words, at, inner, SMALL, Some(t.text_secondary));
            let text = rect(line.x, line.y, inner, 22.0 + h);
            ui.add(Widget::new(
                ABOUT_AI,
                Role::Text,
                text,
                format!("{title}. {words}"),
            ));
            let at = rect(
                card.x + card.w - 16.0 - button_w,
                parts::snap(g, card.y + (card.h - 28.0) / 2.0),
                button_w,
                28.0,
            );
            kit::button(g, ui, YOUR_AI, at, button, Look::Plain, true, t);
            if let Some(w) = ui.widgets.last_mut() {
                w.name = t!("Set up your AI").into();
            }
        }
        card.y + card.h - r.y
    }
}
