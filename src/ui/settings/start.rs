//! The start page: search, what is worth doing first, the topics, and what stands apart.

use super::find::Topic;
use super::{
    Control, Row, Settings, CLEAR_FIND, FIND, NOTHING, RESULT, STEP, STEPS, STEPS_CLOSE, STEP_DO,
    TEXT, TOPIC,
};
use crate::ui::dialog::Look;
use crate::ui::gfx::{Align, Font, Gfx, Rect};
use crate::ui::kit::{self, edge, faded, font, lit, rect};
use crate::ui::parts::{self, INDENT, NAME, SMALL};
use crate::ui::theme::Theme;
use crate::ui::widgets::{Role, Ui, Widget};
use crate::ui::{choices, graph, strip, window};

const GAP: f32 = 8.0;
const TILE_H: f32 = 116.0;
/// Of a result and of "Your AI".
const LINE_H: f32 = 52.0;
const TOPIC_NAME: Font = font(15, 600);

impl Settings {
    /// Returns how high it is.
    pub(super) fn draw_start(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let mut y = r.y + 12.0;
        let at = rect(r.x, y, r.w, 36.0);
        let words = (
            "magnifier",
            t!("Search, for example \"dark\""),
            t!("Search settings"),
        );
        parts::field(g, ui, FIND, at, &self.find, words, CLEAR_FIND, t);
        if edge(t).is_none() {
            // On a panel its ground alone is not seen.
            g.rrect(at, 18.0, None, Some((faded(t.text, 0.16), 1.0)));
        }
        self.places.push((FIND, at));
        y += at.h + 12.0;

        self.results = self.found(&self.find.text, t);
        if !self.find.text.trim().is_empty() {
            return self.draw_results(g, ui, rect(r.x, y, r.w, r.h), t) - r.y;
        }

        y = self.draw_offer(g, ui, (rect(r.x, y, r.w, 0.0), r.x), false, t);
        y = self.draw_steps(g, ui, rect(r.x, y, r.w, 0.0), t);
        let w = (r.w - GAP) / 2.0;
        // All are as high as the one with the longest text.
        let mut high = TILE_H;
        for topic in Topic::ALL {
            let (text, alarm) = self.summary(topic, t);
            let room = w - 28.0 - if alarm { 20.0 } else { 0.0 };
            let text_h = g.paragraph(&text, (0.0, 0.0), room, font(12, 400), None);
            let name_h = parts::lines_h(g, topic.name(), w - 28.0, TOPIC_NAME, 20.0);
            high = high.max(53.0 + name_h + text_h + 9.0);
        }
        for (i, topic) in Topic::ALL.into_iter().enumerate() {
            let (col, line) = ((i % 2) as f32, (i / 2) as f32);
            let at = rect(r.x + col * (w + GAP), y + line * (high + GAP), w, high);
            self.draw_tile(g, ui, at, topic, t);
        }
        y += 3.0 * (high + GAP) + 8.0;

        // A side topic, and what is no setting.
        let (icon, title, text) = self.words(Row::Ai, t);
        let at = rect(r.x, y, r.w, LINE_H);
        let id = Row::Ai.id(0);
        self.draw_line(g, ui, at, id, (icon, title, &text), t);
        self.mark(g, ui, Row::Ai, at, r.y, t);
        y += LINE_H + 8.0;
        y = self.draw_foot(g, ui, rect(r.x, y, r.w, 28.0), r.y, t);
        self.draw_support(g, ui, rect(r.x, y + 8.0, r.w, 0.0), r.y, t) - r.y
    }

    /// The last card, larger and in the accent color. Returns where it ends.
    fn draw_support(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, top: f32, t: &Theme) -> f32 {
        const LEFT: f32 = 76.0;
        const BIG: Font = font(18, 600);
        let (icon, title, text) = self.words(Row::Support, t);
        // Why the click did nothing.
        let note = self.notes.iter().find(|n| n.0 == Row::Support);
        let text = note.map_or(text, |n| n.1.clone());
        let (x, w, small) = (r.x + LEFT, r.w - LEFT - 44.0, font(12, 400));
        let head = parts::lines_h(g, title, w, BIG, 24.0);
        let words = head + 2.0 + g.paragraph(&text, (0.0, 0.0), w, small, None);
        let r = rect(r.x, r.y, r.w, (words + 28.0).max(76.0));
        let id = Row::Support.id(0);
        g.rrect(r, 12.0, Some(t.card), edge(t));
        let line = (faded(t.accent, 0.45), 1.0);
        g.rrect(r, 12.0, Some(faded(t.accent, 0.10)), edge(t).or(Some(line)));
        if let Some(fill) = lit(ui, id, t) {
            g.rrect(r, 12.0, Some(fill), None);
        }
        let mid = r.y + r.h / 2.0;
        let badge = rect(r.x + 14.0, mid - 24.0, 48.0, 48.0);
        g.rrect(badge, 14.0, Some(faded(t.accent, 0.18)), None);
        g.icon(icon, rect(badge.x + 10.0, mid - 14.0, 28.0, 28.0), t.accent);
        let y = mid - words / 2.0;
        parts::lines(g, title, rect(x, y, w, head), BIG, t.text);
        g.paragraph(&text, (x, y + head + 2.0), w, small, Some(t.text_secondary));
        let at = rect(r.x + r.w - 30.0, mid - 7.0, 14.0, 14.0);
        g.icon("alt_arrow_right", at, t.text_secondary);
        ui.add(Widget {
            action: id,
            value: text,
            ..Widget::new(id, Role::Button, r, title)
        });
        self.places.push((id, r));
        self.mark(g, ui, Row::Support, r, top, t);
        r.y + r.h + 12.0
    }

    fn draw_tile(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, topic: Topic, t: &Theme) {
        let id = TOPIC + topic as u32;
        let (text, alarm) = self.summary(topic, t);
        g.rrect(r, 12.0, Some(t.card), edge(t));
        if let Some(fill) = lit(ui, id, t) {
            g.rrect(r, 12.0, Some(fill), None);
        }
        // Under the pointer an arrow comes in: there is more behind it.
        let heat = ui.heat(id).min(1.0);
        self.draw_badge(g, rect(r.x + 14.0, r.y + 12.0, 34.0, 34.0), topic, heat, t);
        if heat > 0.0 {
            let x = r.x + r.w - 34.0 + 4.0 * heat;
            let ink = faded(t.text_secondary, heat);
            g.icon("alt_arrow_right", rect(x, r.y + 21.0, 16.0, 16.0), ink);
        }
        let (x, w) = (r.x + 14.0, r.w - 28.0);
        let name_h = parts::lines_h(g, topic.name(), w, TOPIC_NAME, 20.0);
        let at = rect(x, r.y + 52.0, w, name_h);
        parts::lines(g, topic.name(), at, TOPIC_NAME, t.text);
        let mut at = (x, r.y + 53.0 + name_h);
        let mut room = w;
        if alarm {
            g.icon("danger_triangle", rect(x, at.1 + 1.0, 14.0, 14.0), t.text);
            at.0 += 20.0;
            room -= 20.0;
        }
        let ink = if alarm { t.text } else { t.text_secondary };
        g.paragraph(&text, at, room, font(12, 400), Some(ink));
        ui.add(Widget {
            action: id,
            value: text.replace('\n', ". "),
            ..Widget::new(id, Role::Button, r, topic.name())
        });
        self.places.push((id, r));
    }

    /// The sign of a topic. Two of them show how it is: the look, and how warm the CPU is.
    fn draw_badge(&self, g: &mut Gfx, r: Rect, topic: Topic, heat: f32, t: &Theme) {
        if topic == Topic::Look && edge(t).is_none() {
            let wide = rect(r.x, r.y + 1.0, 48.0, 32.0);
            choices::preview(g, wide, t, heat);
            g.rrect(wide, 6.0, None, Some((faded(t.text, 0.2), 1.0)));
            return;
        }
        g.rrect(r, 10.0, Some(faded(t.text, 0.07)), None);
        let warm = self.warm()[0].filter(|_| topic == Topic::Heat);
        let ink = warm.map_or(t.text, |v| {
            graph::heat(v as f64, strip::LIMITS[0].1 * 10.0, t)
        });
        g.icon(topic.icon(t), rect(r.x + 7.0, r.y + 7.0, 20.0, 20.0), ink);
    }

    /// A row with an icon, a name and a line of text, which leads somewhere.
    fn draw_line(
        &mut self,
        g: &mut Gfx,
        ui: &mut Ui,
        r: Rect,
        id: u32,
        (icon, title, text): (&str, &str, &str),
        t: &Theme,
    ) {
        parts::ground(g, ui, id, r, false, t);
        let mid = r.y + r.h / 2.0;
        g.icon(icon, rect(r.x, mid - 10.0, 20.0, 20.0), t.text);
        let (x, w) = (r.x + INDENT, (r.w - INDENT - 24.0).max(0.0));
        g.text(
            title,
            rect(x, mid - 19.0, w, 20.0),
            NAME,
            t.text,
            Align::Left,
        );
        let at = rect(x, mid + 1.0, w, 18.0);
        g.text(text, at, font(12, 400), t.text_secondary, Align::Left);
        let at = rect(r.x + r.w - 16.0, mid - 7.0, 14.0, 14.0);
        g.icon("alt_arrow_right", at, t.text_secondary);
        ui.add(Widget {
            action: id,
            value: text.into(),
            ..Widget::new(id, Role::Button, r, title)
        });
        self.places.push((id, r));
    }

    /// Returns where it ends.
    fn draw_results(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let mut y = r.y;
        for row in self.results.clone() {
            let (icon, title, _) = self.words(row, t);
            let place = row.topic().map_or(t!("Settings"), Topic::name);
            let at = rect(r.x, y, r.w, LINE_H);
            self.draw_line(g, ui, at, RESULT + row as u32, (icon, title, place), t);
            y += LINE_H;
        }
        if self.results.is_empty() {
            let words = (
                t!("Nothing found"),
                t!("Try another word, such as color, price or delete."),
            );
            parts::say(
                g,
                ui,
                NOTHING,
                rect(r.x, y + 24.0, r.w, 120.0),
                words,
                None,
                t,
            );
            y += 160.0;
        }
        y + 12.0
    }

    /// What is worth doing first, until it is done or put away. Returns where it ends.
    fn draw_steps(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let steps = self.steps();
        if steps.is_empty() {
            return r.y;
        }
        const PAD: f32 = 14.0;
        let (x, w) = (r.x + PAD, r.w - 2.0 * PAD);
        // Measured first, as the ground lies under it.
        let small = font(12, 400);
        let mut lines = Vec::new();
        for (row, title, why) in steps {
            let control = self.control(row);
            let (label, ready) = match (&control, row) {
                (Control::Word(word), _) => (*word, false),
                (Control::Switch { enabled: false, .. }, _) => (t!("Working on it\u{2026}"), false),
                (_, Row::Start) => (t!("Install"), true),
                (_, Row::CpuTemp) => (t!("Turn on"), true),
                _ => (t!("Replace"), true),
            };
            let note = self.notes.iter().find(|n| n.0 == row).map(|n| n.1.clone());
            let why = note.unwrap_or(why.into());
            let button = match ready {
                true => kit::button_width(g, label),
                false => g.text_width(label, SMALL).ceil() + 1.0,
            };
            let room = w - INDENT - button - 12.0;
            let head = parts::lines_h(g, title, room, NAME, 20.0);
            let high = head + g.paragraph(&why, (0.0, 0.0), room, small, None);
            lines.push((row, title, why, label, ready, button, room, (head, high)));
        }
        let all: f32 = lines.iter().map(|l| l.7 .1 + 12.0).sum();
        let card = rect(r.x, r.y, r.w, 40.0 + all + 2.0);
        // One card at a time stands out.
        let update = self.offer().is_some_and(|o| o.card);
        let line = (!update).then_some((faded(t.accent, 0.45), 1.0));
        g.rrect(card, 12.0, Some(t.card), edge(t).or(line));
        let head = rect(x, r.y + 10.0, w - 32.0, 20.0);
        g.text(
            t!("Worth doing first"),
            head,
            parts::HEADING,
            t.text,
            Align::Left,
        );
        ui.add(Widget::new(
            STEPS,
            Role::Text,
            head,
            t!("Worth doing first"),
        ));
        let at = rect(r.x + r.w - 36.0, r.y + 6.0, 28.0, 28.0);
        kit::icon_button(
            g,
            ui,
            STEPS_CLOSE,
            at,
            ("close", 14.0),
            t!("Put this away"),
            t,
        );
        self.places.push((STEPS_CLOSE, at));
        let mut y = r.y + 40.0;
        for (n, line) in lines.into_iter().enumerate() {
            let (row, title, why, label, ready, button, room, (head, high)) = line;
            let icon = self.words(row, t).0;
            g.icon(icon, rect(x, y + 1.0, 20.0, 20.0), t.text);
            let at = rect(x + INDENT, y, room, head);
            parts::lines(g, title, at, NAME, t.text);
            let ink = Some(t.text_secondary);
            g.paragraph(&why, (at.x, y + head), room, small, ink);
            let words = rect(at.x, y, room, high);
            let id = STEP + row as u32;
            let said = format!("{title}. {why}");
            ui.add(Widget::new(id, Role::Text, words, said));
            let at = rect(x + w - button, y + (high - 28.0) / 2.0, button, 28.0);
            let id = STEP_DO + row as u32;
            if ready {
                // One after the other, and an update before them.
                let look = if n == 0 && !update {
                    Look::Main
                } else {
                    Look::Plain
                };
                kit::button(g, ui, id, at, label, look, true, t);
                if let Some(w) = ui.widgets.last_mut() {
                    w.name = title.into();
                    w.action = row.id(0);
                }
                self.places.push((id, at));
            } else {
                g.text(label, at, SMALL, t.text_secondary, Align::Left);
                ui.add(Widget::new(id, Role::Text, at, label));
            }
            y += high + 12.0;
        }
        card.y + card.h + 12.0
    }

    /// "About" and "Exit", quiet and always at the same place. Returns where it ends.
    fn draw_foot(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, top: f32, t: &Theme) -> f32 {
        for (row, action) in [(Row::About, window::ABOUT), (Row::Exit, window::EXIT)] {
            let (_, title, _) = self.words(row, t);
            let w = parts::plain_width(g, title);
            let x = match row {
                Row::About => r.x - 8.0,
                _ => r.x + r.w - w + 8.0,
            };
            let at = rect(x, r.y, w, r.h);
            let id = row.id(0);
            parts::plain(g, ui, id, at, title, None, title, t);
            if let Some(w) = ui.widgets.last_mut() {
                w.action = action;
            }
            self.places.push((id, at));
            self.mark(g, ui, row, at, top, t);
        }
        let small = font(12, 400);
        let version = self.words(Row::About, t).2;
        let w = g.text_width(&version, small).ceil() + 1.0;
        let at = rect(r.x, r.y + r.h, w, 18.0);
        g.text(&version, at, small, t.text_secondary, Align::Left);
        ui.add(Widget::new(Row::About.id(TEXT), Role::Text, at, version));
        let text = self.words(Row::Exit, t).2;
        // Beside it, or below it where that is too long.
        let at = match g.text_width(&text, small).ceil() < r.w - w - 12.0 {
            true => rect(r.x + w + 12.0, at.y, r.w - w - 12.0, 18.0),
            false => rect(r.x, at.y + 18.0, r.w, 18.0),
        };
        g.text(&text, at, small, t.text_secondary, Align::Right);
        ui.add(Widget::new(Row::Exit.id(TEXT), Role::Text, at, text));
        at.y + at.h + 12.0
    }
}
