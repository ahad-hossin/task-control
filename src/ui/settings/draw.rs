//! The topics: what can be seen is chosen by seeing it.

use super::{
    Control, Field, Row, Settings, AGAIN, APPLY, BAR, CHOOSE, EXAMPLE, FIELDS, HEADING, LANGUAGES,
    LIGHT, LIMITS, MORE, NOTE, NOW, REPAIR, SHORTCUT, SLIDE, STANDARD, TAB_NAMES, TEXT, TITLE,
    UNITS, WARN,
};
use crate::db;
use crate::lang;
use crate::model::S_CPU_TEMP;
use crate::place::{self, Trouble};
use crate::recorder::{lock, DEV_DISK, DEV_GPU};
use crate::ui::dialog::Look;
use crate::ui::gfx::{Align, Gfx, Rect};
use crate::ui::kit::{self, edge, faded, font, lit, mix, rect};
use crate::ui::parts::{self, INDENT, NAME, SMALL, TEXT as BODY};
use crate::ui::theme::{Color, Theme};
use crate::ui::widgets::{rule, Role, Ui, Widget};
use crate::ui::{choices, fmt, graph, keys, monitor, power, strip};

/// Half of the knob on a scale, which stays inside it.
const KNOB: f32 = 9.0;

/// The limit at `x` on the scale `r`, in °C.
pub(super) fn limit_at(r: Rect, x: f32) -> u32 {
    let (low, high) = (*LIMITS.start() as f32, *LIMITS.end() as f32);
    let part = (x - r.x - KNOB) / (r.w - 2.0 * KNOB).max(1.0);
    (low + part.clamp(0.0, 1.0) * (high - low)).round() as u32
}

/// The other way round, for 0.1 °C. What is off the scale is at its end.
fn limit_x(r: Rect, v: f64) -> f32 {
    let (low, high) = (*LIMITS.start() as f64 * 10.0, *LIMITS.end() as f64 * 10.0);
    let part = ((v - low) / (high - low)).clamp(0.0, 1.0) as f32;
    r.x + KNOB + part * (r.w - 2.0 * KNOB)
}

/// What stands above a row that begins something new.
fn heading(row: Row) -> Option<&'static str> {
    match row {
        Row::Theme => Some(t!("Theme")),
        Row::Accent => Some(t!("Accent color")),
        Row::Tabs => Some(t!("Tabs on Monitor")),
        Row::Language => Some(t!("Language")),
        Row::Limits => Some(t!("Warn when it gets too hot")),
        Row::Supply => Some(t!("For a better estimate")),
        _ => None,
    }
}

impl Settings {
    /// Draws the start page or the topic from `r.y` down. Returns how high it is.
    pub(super) fn page(
        &mut self,
        g: &mut Gfx,
        ui: &mut Ui,
        r: Rect,
        topic: bool,
        t: &Theme,
    ) -> f32 {
        if !topic {
            return self.draw_start(g, ui, r, t);
        }
        let mut y = r.y + 8.0;
        for &row in self.seen.rows() {
            if !self.there(row) {
                continue;
            }
            // What is rare or cannot be undone stands apart.
            if matches!(row, Row::Clear | Row::Original | Row::TempUnit) {
                y += 12.0;
                g.line((r.x, y + 0.5), (r.x + r.w, y + 0.5), rule(t), 1.0, false);
                y += 8.0;
            }
            if let Some(text) = heading(row) {
                y += if y > r.y + 8.0 { 20.0 } else { 4.0 };
                kit::heading(g, ui, row.id(HEADING), rect(r.x, y, r.w, 20.0), text, t);
                y += 28.0;
            }
            let at = rect(r.x, y, r.w, 0.0);
            let end = match row {
                Row::Theme => self.draw_themes(g, ui, at, t),
                Row::Accent => choices::accents(g, ui, row.id(MORE), at, t),
                Row::Tabs => self.draw_tabs(g, ui, at, t),
                Row::Language => self.draw_languages(g, ui, at, t),
                Row::Limits => self.draw_limits(g, ui, at, t),
                Row::Shortcuts => self.draw_shortcuts(g, ui, at, t),
                _ => self.draw_row(g, ui, at, row, t),
            };
            let end = end.round();
            self.mark(g, ui, row, rect(r.x, y, r.w, end - y), r.y, t);
            y = end;
        }
        y + 16.0 - r.y
    }

    /// False for what has nothing to do now.
    pub(super) fn there(&self, row: Row) -> bool {
        match row {
            // Without dumps only what was just said about them stays.
            Row::Dumps => self.dumps.0 > 0 || self.notes.iter().any(|n| n.0 == row),
            Row::Updates => self.update.is_some(),
            Row::Keep | Row::Clear => self.shared.data_dir.is_some() && place::shown().is_none(),
            _ => true,
        }
    }

    /// Keeps where a row is on the page that begins at `top`, and lights it up if it was looked
    /// for.
    pub(super) fn mark(
        &mut self,
        g: &mut Gfx,
        ui: &mut Ui,
        row: Row,
        r: Rect,
        top: f32,
        t: &Theme,
    ) {
        self.spots.push((row, r.y - top, r.h));
        let on = self.lit.is_some_and(|l| l.0 == row);
        let part = ui.eased(LIGHT + row as u32, f32::from(u8::from(on)));
        if part > 0.01 {
            let at = rect(r.x - 8.0, r.y - 2.0, r.w + 16.0, r.h + 4.0);
            let line = (
                faded(t.accent, part),
                if edge(t).is_some() { 2.0 } else { 1.0 },
            );
            g.rrect(at, 10.0, Some(faded(t.accent, 0.12 * part)), Some(line));
        }
    }

    // --- Look ---

    fn draw_themes(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let y = choices::themes(g, ui, Row::Theme.id(MORE), r, t);
        self.draw_words(g, ui, Row::Theme, (r.x, y, r.w), t)
    }

    fn draw_languages(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let names = LANGUAGES.map(|(_, name)| lang::get(name));
        let said = names.map(|name| tf!("Language: {name}", name = name));
        let all = std::array::from_fn(|i| (names[i], said[i].as_str()));
        let w = (r.w / 4.0).floor();
        choices::segments::<4>(
            g,
            ui,
            Row::Language.id(MORE),
            (all, self.language(), w, 4.0 * w),
            (r.x + 4.0 * w, r.y),
            t,
        );
        self.draw_words(g, ui, Row::Language, (r.x, r.y + 36.0, r.w), t)
    }

    /// The tabs as Monitor has them, with what they say now.
    fn draw_tabs(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        const GAP: f32 = 8.0;
        const H: f32 = 52.0;
        let sys = lock(&self.shared.live).ring.back().map(|r| r.sys.clone());
        let hidden = self.setting("tabs_hidden");
        let widest = TAB_NAMES.iter().fold(0.0f32, |w, (_, name)| {
            w.max(g.text_width(lang::get(name), font(12, 400)).ceil())
        });
        let width = |n: usize| (r.w - (n - 1) as f32 * GAP) / n as f32;
        // Four beside each other, or as many as have room for the longest name.
        let n = [4, 3].into_iter().find(|n| widest <= width(*n) - 32.0);
        let n = n.unwrap_or(2);
        let w = width(n);
        // In the order of the tabs. Each is known by its measure, not by its place.
        for (i, (measure, _)) in monitor::TABS.into_iter().enumerate() {
            let (key, name) = TAB_NAMES[measure as usize];
            let name = lang::get(name);
            let id = Row::Tabs.id(MORE + measure as u32);
            let (col, line) = ((i % n) as f32, (i / n) as f32);
            let at = rect(r.x + col * (w + GAP), r.y + line * (H + GAP), w, H);
            let on = !hidden.split(',').any(|h| h == key);
            let part = ui.eased(id, f32::from(u8::from(on))).clamp(0.0, 1.0);
            let line = edge(t).unwrap_or((faded(t.text, 0.18 * (1.0 - part)), 1.0));
            g.rrect(at, 8.0, Some(faded(t.card, part)), Some(line));
            if let Some(fill) = lit(ui, id, t) {
                g.rrect(at, 8.0, Some(fill), None);
            }
            let ink = mix(faded(t.text_secondary, 0.75), t.text, part);
            let words = rect(at.x + 10.0, at.y + 8.0, w - 32.0, 16.0);
            g.text(name, words, font(12, 400), ink, Align::Left);
            let value = sys.as_ref().and_then(|s| monitor::tab_value(measure, s));
            let value = value.filter(|_| on);
            let value = value.unwrap_or(if on { "\u{2013}" } else { t!("Hidden") }.into());
            let words = rect(at.x + 10.0, at.y + 26.0, w - 16.0, 18.0);
            g.text(
                &value,
                words,
                font(13, if on { 500 } else { 400 }),
                ink,
                Align::Left,
            );
            // On or off, in the corner.
            let mark = rect(at.x + w - 22.0, at.y + 8.0, 14.0, 14.0);
            let ring = Some((faded(t.text_secondary, 1.0 - part), 1.2));
            g.rrect(mark, 7.0, None, ring);
            if part > 0.0 {
                g.rrect(mark, 7.0, Some(faded(t.accent, part)), None);
                let at = rect(mark.x + 2.0, mark.y + 2.0, 10.0, 10.0);
                g.icon("check", at, faded(t.on_accent, part));
            }
            ui.add(Widget {
                action: id,
                selected: on,
                ..Widget::new(
                    id,
                    Role::Switch,
                    at,
                    tf!("Show the tab {name}", name = name),
                )
            });
        }
        let rows = monitor::TABS.len().div_ceil(n) as f32;
        let y = r.y + rows * (H + GAP);
        self.draw_words(g, ui, Row::Tabs, (r.x, y, r.w), t)
    }

    // --- Temperature ---

    /// What is measured now, in 0.1 °C: CPU, GPU and the hottest disk.
    pub(super) fn warm(&self) -> [Option<u64>; 3] {
        let all = power::temps(&self.shared);
        let live = lock(&self.shared.live);
        let cpu = live.ring.back().and_then(|r| r.sys.v[S_CPU_TEMP]);
        let most = |kind| {
            let mine = live.details.devices.iter().filter(|d| d.kind == kind);
            let of = mine.filter_map(|d| all.iter().find(|a| a.0 == d.id));
            of.map(|a| a.1).max()
        };
        [cpu, most(DEV_GPU), most(DEV_DISK)]
    }

    fn draw_limits(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let warm = self.warm();
        let no_gpu = {
            let live = lock(&self.shared.live);
            let all = &live.details.devices;
            !all.is_empty() && !all.iter().any(|d| d.kind == DEV_GPU)
        };
        let mut y = r.y;
        self.scales = Default::default();
        for (i, name) in ["CPU", "GPU", t!("Disks")].into_iter().enumerate() {
            let limit = self.limit(i);
            // Without a graphics card there is nothing to warn of.
            if i == 1 && no_gpu && limit.is_none() {
                continue;
            }
            self.draw_limit(g, ui, rect(r.x, y, r.w, 76.0), (i, name, limit, warm[i]), t);
            y += 80.0;
        }
        self.draw_words(g, ui, Row::Limits, (r.x, y, r.w), t)
    }

    fn draw_limit(
        &mut self,
        g: &mut Gfx,
        ui: &mut Ui,
        r: Rect,
        (i, name, limit, now): (usize, &str, Option<u32>, Option<u64>),
        t: &Theme,
    ) {
        let part = |p: u32| Row::Limits.id(p + i as u32);
        let hot = strip::LIMITS[i].1 * 10.0;
        // Name, limit and switch.
        let band = rect(r.x, r.y, r.w, 28.0);
        g.text(name, band, NAME, t.text, Align::Left);
        let text = limit.map_or(t!("No warning").into(), |v| fmt::temp(u64::from(v) * 10));
        let (font_, ink) = match limit {
            Some(v) => (font(16, 600), graph::heat(f64::from(v) * 10.0, hot, t)),
            None => (SMALL, t.text_secondary),
        };
        let at = rect(r.x + 60.0, r.y, r.w - 60.0 - 52.0, 28.0);
        g.text_right(&text, at, font_, ink);
        let said = match i {
            0 => t!("Warn when the CPU gets too hot"),
            1 => t!("Warn when the GPU gets too hot"),
            _ => t!("Warn when a disk gets too hot"),
        };
        kit::switch(g, ui, part(WARN), band, said, limit.is_some(), true, t);

        // The scale, from cool to hot in the colors that the graphs have.
        let scale = rect(r.x, r.y + 30.0, r.w, 26.0);
        self.scales[i] = scale;
        let line = rect(r.x, scale.y + 10.0, r.w, 6.0);
        let px = 1.0 / g.scale();
        let strong = ui.eased(part(SLIDE), f32::from(u8::from(limit.is_some())));
        let strong = 0.4 + 0.6 * strong.clamp(0.0, 1.0);
        let color = |x: f32| {
            let v = 400.0 + f64::from((x - r.x) / r.w) * 800.0;
            faded(graph::heat(v, hot, t), strong)
        };
        if edge(t).is_some() {
            g.rrect(line, 3.0, None, edge(t));
        } else {
            // Round at the ends, and in between in steps that nobody sees.
            const STEPS: usize = 48;
            let (from, to) = (
                parts::snap(g, line.x + 3.0),
                parts::snap(g, line.x + r.w - 3.0),
            );
            for (x, end) in [(line.x, from), (to, line.x + line.w)] {
                g.push_clip(rect(x, line.y - px, end - x, line.h + 2.0 * px));
                g.rrect(line, 3.0, Some(color(x)), None);
                g.pop_clip();
            }
            let mut x = from;
            for n in 1..=STEPS {
                let end = parts::snap(g, from + (to - from) * n as f32 / STEPS as f32);
                g.rrect(rect(x, line.y, end - x, line.h), 0.0, Some(color(x)), None);
                x = end;
            }
        }
        // What is measured now.
        let said = match now {
            Some(v) => tf!("{temp} now", temp = fmt::temp(v)),
            None => t!("Not measured now").into(),
        };
        let x = now.map_or(r.x, |v| limit_x(scale, v as f64));
        if now.is_some() {
            g.line(
                (x, line.y - 4.0),
                (x, line.y + line.h + 4.0),
                t.text,
                2.0,
                false,
            );
        }
        let small = font(12, 400);
        let w = g.text_width(&said, small).ceil() + 1.0;
        let left = (x - w / 2.0).clamp(r.x, (r.x + r.w - w).max(r.x));
        let at = rect(left, scale.y + scale.h, w, 16.0);
        g.text(&said, at, small, t.text_secondary, Align::Left);
        let said = format!("{name}: {said}");
        ui.add(Widget::new(part(NOW), Role::Text, at, said));
        // Where the warning begins. The knob takes the color it stands on.
        if let Some(v) = limit {
            let heat = ui.heat(part(SLIDE)).min(2.0);
            let half = KNOB - 1.0 + heat / 2.0;
            let v = f64::from(v) * 10.0;
            let (x, mid) = (limit_x(scale, v), line.y + line.h / 2.0);
            let knob = rect(x - half, mid - half, 2.0 * half, 2.0 * half);
            let fill = if t.dark { t.text } else { Color(0xFFFF_FFFF) };
            let ring = edge(t).unwrap_or((graph::heat(v, hot, t), 3.0));
            g.rrect(knob, half, Some(fill), Some(ring));
        }
        ui.add(Widget {
            value: text,
            ..Widget::new(
                part(SLIDE),
                Role::Slider,
                scale,
                match i {
                    0 => t!("Warn when the CPU is hotter than"),
                    1 => t!("Warn when the GPU is hotter than"),
                    _ => t!("Warn when a disk is hotter than"),
                },
            )
        });
    }

    /// The two units side by side, with the right end at `end`.
    fn draw_units(&self, g: &mut Gfx, ui: &mut Ui, end: f32, y: f32, t: &Theme) -> f32 {
        let chosen = usize::from(self.setting("temp_unit") == "f");
        let all = UNITS.map(|(_, name, sign)| (sign, lang::get(name)));
        choices::segments(
            g,
            ui,
            Row::TempUnit.id(MORE),
            (all, chosen, 52.0, f32::MAX),
            (end, y),
            t,
        )
    }

    // --- Power and cost ---

    /// What the price means, with what this PC has used where that is known.
    pub(super) fn example(&self) -> (String, String) {
        choices::example(self.price().as_ref(), self.hour)
    }

    // --- Shortcuts ---

    fn draw_shortcuts(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let row = Row::Shortcuts;
        let (icon, title, _) = self.words(row, t);
        g.icon(icon, rect(r.x, r.y + 10.0, 20.0, 20.0), t.text);
        let r = rect(r.x + INDENT, r.y + 6.0, r.w - INDENT, 28.0);
        g.text(title, r, NAME, t.text, Align::Left);
        ui.add(Widget::new(row.id(TITLE), Role::Text, r, title));
        let mut y = r.y + 28.0;
        for (i, (_, name, _)) in SHORTCUT.iter().enumerate() {
            let name = lang::get(name);
            let at = rect(r.x, y, r.w, 36.0);
            g.text(name, at, BODY, t.text, Align::Left);
            let id = Row::Shortcuts.id(MORE + i as u32);
            let (waits, chord) = (self.waits == Some(i), self.chord(i));
            let text = match chord {
                _ if waits => t!("Press the new keys\u{2026}").into(),
                Some(chord) => keys::show(chord),
                None => t!("None", "shortcut").into(),
            };
            match chord.filter(|_| !waits) {
                Some(chord) => draw_keys(g, ui, id, at, &text, chord.mods.count_ones(), t),
                None => {
                    let look = if waits { Look::Main } else { Look::Plain };
                    let label = if waits { &text } else { t!("Choose keys") };
                    let w = kit::button_width(g, label);
                    let at = rect(r.x + r.w - w, y + 4.0, w, 28.0);
                    kit::button(g, ui, id, at, label, look, true, t);
                }
            }
            if let Some(w) = ui.widgets.last_mut() {
                w.name = format!("{name}, {text}");
            }
            y += 38.0;
        }
        self.draw_words(g, ui, row, (r.x, y + 2.0, r.w), t) + 6.0
    }

    // --- Rows ---

    /// The text of a row and what was last said about it, from `y` down. Returns where it ends.
    fn draw_words(
        &self,
        g: &mut Gfx,
        ui: &mut Ui,
        row: Row,
        (x, y, w): (f32, f32, f32),
        t: &Theme,
    ) -> f32 {
        let text = self.words(row, t).2;
        let note = self.notes.iter().find(|n| n.0 == row).map(|n| n.1.clone());
        let mut y = y;
        for (part, text, weight, ink) in [
            (TEXT, text, 400, t.text_secondary),
            (NOTE, note.unwrap_or_default(), 500, t.text),
        ] {
            // That of the updates stands above the buttons it is about.
            if text.is_empty() || (row, part) == (Row::Updates, NOTE) {
                continue;
            }
            let h = g.paragraph(&text, (x, y), w, font(13, weight), Some(ink));
            let at = rect(x, y, w, h);
            ui.add(Widget::new(row.id(part), Role::Text, at, text));
            y += h + 4.0;
        }
        y
    }

    /// Draws a row from `at.y` down and returns where it ends.
    fn draw_row(&mut self, g: &mut Gfx, ui: &mut Ui, at: Rect, row: Row, t: &Theme) -> f32 {
        let (x, w, end) = (at.x, at.w, at.x + at.w);
        let (icon, title, _) = self.words(row, t);
        // Where all is well, how much there is and where says it best.
        let well = row == Row::History && place::shown().is_none() && !self.history_summary().1;
        let title = match well {
            true => self.history_summary().0,
            false => title.into(),
        };
        let control = self.control(row);
        let band = rect(x, at.y + 6.0, w, 28.0);
        g.icon(icon, rect(x, band.y + 4.0, 20.0, 20.0), t.text);
        let id = row.id(0);
        let mut left = end;
        match control {
            Control::None => {}
            Control::Word(word) => {
                left -= g.text_width(word, SMALL).ceil() + 1.0;
                let r = rect(left, band.y, end - left, band.h);
                g.text(word, r, SMALL, t.text_secondary, Align::Left);
                ui.add(Widget::new(id, Role::Text, r, word));
            }
            Control::Switch { on, enabled } => {
                left -= 40.0;
                kit::switch(g, ui, id, band, &title, on, enabled, t);
            }
            Control::Choice(text) => {
                left -= kit::choice_width(g, text);
                let r = rect(left, band.y, end - left, band.h);
                kit::choice(g, ui, id, r, text, format!("{title}, {text}"), t);
                self.menu_at = r;
            }
            Control::Button { text, name, look } => {
                left -= kit::button_width(g, text);
                let r = rect(left, band.y, end - left, band.h);
                kit::button(g, ui, id, r, text, look, true, t);
                if let Some(w) = ui.widgets.last_mut() {
                    w.name = name.into();
                }
            }
        }
        if row == Row::TempUnit {
            left = self.draw_units(g, ui, end, band.y, t);
        }
        let from = ui.widgets.len();
        if row == Row::Keep {
            left = choices::draw_spans(g, ui, row.id(MORE), self.kept().1, (end, band.y), t) - 8.0;
            // The field, which is placed next, comes first with Tab.
            ui.widgets[from..].reverse();
        }
        for f in FIELDS.iter().filter(|f| f.row == row).rev() {
            left = self.draw_field(g, ui, f, left, band.y, t) - 8.0;
        }
        // Placed from the right, but Tab goes from the left.
        ui.widgets[from..].reverse();
        let head = (left - 8.0 - x - INDENT).max(0.0);
        let head = rect(x + INDENT, band.y, head, band.h);
        parts::lines(g, &title, head, NAME, t.text);
        if !matches!(control, Control::Switch { .. }) {
            ui.add(Widget::new(row.id(TITLE), Role::Text, head, title));
        }

        // Everything else stands below the title, not below the icon.
        let (x, w) = (x + INDENT, (w - INDENT).max(0.0));
        let boxed = FIELDS.iter().any(|f| f.row == row);
        let y = band.y + band.h + if boxed { 3.0 } else { 0.0 };
        let mut y = self.draw_words(g, ui, row, (x, y, w), t);
        match row {
            Row::History => y = self.draw_place(g, ui, rect(x, y, w, 0.0), t),
            Row::Updates => y = self.draw_offer(g, ui, (rect(at.x, y, at.w, 0.0), x), true, t),
            Row::Keep if self.trimming.is_some() => {
                let at = rect(x, y + 6.0, w, 28.0);
                g.text(
                    t!("Deleting\u{2026}"),
                    at,
                    SMALL,
                    t.text_secondary,
                    Align::Left,
                );
                ui.add(Widget::new(row.id(APPLY), Role::Text, at, t!("Deleting")));
                y = at.y + at.h;
            }
            Row::Keep if self.keep_waits() => {
                let at = rect(x, y + 6.0, kit::button_width(g, t!("Apply")), 28.0);
                kit::button(g, ui, row.id(APPLY), at, t!("Apply"), Look::Main, true, t);
                y = at.y + at.h;
            }
            Row::Price => {
                let at = rect(at.x, y + 10.0, at.w, 0.0);
                y = choices::draw_example(g, ui, EXAMPLE, at, self.example(), t);
            }
            _ => {}
        }
        y + 6.0
    }

    /// What `Row::History` has below its text. Returns where it ends.
    fn draw_place(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let id = |part| Row::History.id(part);
        if let Some(m) = place::shown() {
            let part = m.done as f32 / m.total.max(1) as f32;
            let bar = rect(r.x, r.y + 4.0, r.w, 4.0);
            g.rrect(bar, 2.0, Some(t.nav_pill), edge(t));
            let done = rect(bar.x, bar.y, (bar.w * part.min(1.0)).max(4.0), bar.h);
            g.rrect(done, 2.0, Some(t.accent), None);
            ui.add(Widget {
                value: format!("{:.0} %", part * 100.0),
                ..Widget::new(id(BAR), Role::Text, bar, t!("Copied"))
            });
            return bar.y + bar.h + 8.0;
        }
        let place = self.place();
        let choose = (CHOOSE, t!("Choose another folder\u{2026}"));
        let (first, second) = match place.trouble {
            None => return r.y,
            // Nothing can be done with this one.
            Some(Trouble::NotOurs(_)) if !place.given => (choose, (AGAIN, t!("Try again"))),
            Some(Trouble::Rights) => ((REPAIR, t!("Repair\u{2026}")), choose),
            Some(_) => ((AGAIN, t!("Try again")), choose),
        };
        let second = (second.0 != CHOOSE || !place.given).then_some(second);
        let standard = (STANDARD, t!("Use the standard folder\u{2026}"));
        let standard = (!place.may_make()).then_some(standard);
        let (mut x, mut y) = (r.x, r.y + 4.0);
        for (part, text) in [Some(first), second, standard].into_iter().flatten() {
            let look = if part == first.0 {
                Look::Main
            } else {
                Look::Plain
            };
            let w = kit::button_width(g, text);
            if x > r.x && x + w > r.x + r.w {
                (x, y) = (r.x, y + 34.0);
            }
            let at = rect(x, y, w, 28.0);
            kit::button(g, ui, id(part), at, text, look, self.placing.is_none(), t);
            x += w + 8.0;
        }
        y + 36.0
    }

    /// A box and its unit, which end at `end`. Returns where they begin.
    fn draw_field(
        &mut self,
        g: &mut Gfx,
        ui: &mut Ui,
        f: &'static Field,
        end: f32,
        y: f32,
        t: &Theme,
    ) -> f32 {
        let unit = g.text_width(f.unit, SMALL).ceil();
        let unit = if unit > 0.0 { unit + 7.0 } else { 0.0 };
        let at = rect(end - unit + 6.0, y, unit, 28.0);
        g.text(f.unit, at, SMALL, t.text_secondary, Align::Left);
        let w = 68.0;
        let r = rect(end - unit - w, y, w, 28.0);
        // What counts while it is empty.
        let hint: &str = match f.key {
            "currency" if !self.sign.is_empty() => &self.sign,
            db::KEEP => t!("All", "kept"),
            _ => lang::get(f.hint),
        };
        let name = lang::get(f.name);
        let id = f.row.id(f.part);
        match &self.edit {
            Some((mine, text)) if mine.key == f.key => {
                choices::field(g, ui, id, r, (name, hint), text, true, t)
            }
            _ => choices::field(g, ui, id, r, (name, hint), &self.box_for(f), false, t),
        }
        r.x
    }
}

/// A shortcut as the keys it is, at the right end of `r`: one button. `mods` of them are held.
fn draw_keys(g: &mut Gfx, ui: &mut Ui, id: u32, r: Rect, text: &str, mods: u32, t: &Theme) {
    let caps: Vec<&str> = text.splitn(mods as usize + 1, '+').collect();
    let label = font(12, 600);
    let wide = |g: &mut Gfx, cap: &str| (g.text_width(cap, label).ceil() + 18.0).max(28.0);
    let widths: Vec<f32> = caps.iter().map(|c| wide(g, c)).collect();
    let all = widths.iter().sum::<f32>() + 4.0 * (caps.len() - 1) as f32 + 12.0;
    let at = rect(r.x + r.w - all + 6.0, r.y + 1.0, all, 34.0);
    if let Some(fill) = lit(ui, id, t) {
        g.rrect(at, 10.0, Some(fill), None);
    }
    // They go down under the finger.
    let down = 2.0 * (ui.heat(id) - 1.0).clamp(0.0, 1.0);
    let mut x = at.x + 6.0;
    for (cap, w) in caps.iter().zip(widths) {
        let key = rect(x, at.y + 4.0 + down, w, 24.0);
        let base = rect(x, at.y + 6.0, w, 24.0);
        g.rrect(base, 6.0, Some(mix(t.nav_pill, t.text, 0.18)), None);
        g.rrect(key, 6.0, Some(t.nav_pill), edge(t));
        g.text(cap, key, label, t.text, Align::Center);
        x += w + 4.0;
    }
    ui.add(Widget {
        action: id,
        ..Widget::new(id, Role::Button, at, text)
    });
}
