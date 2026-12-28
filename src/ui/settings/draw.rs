//! The topics: what can be seen is chosen by seeing it.

use super::{
    Control, Field, Row, Settings, AGAIN, BAR, CHOOSE, EXAMPLE, FIELDS, HEADING, LIGHT, LIMITS,
    MORE, NOTE, NOW, REPAIR, SHORTCUT, SLIDE, STANDARD, TAB_NAMES, TEXT, TITLE, UNITS, WARN,
};
use crate::model::{Measure, S_CPU_TEMP};
use crate::place::{self, Trouble};
use crate::recorder::{lock, DEV_DISK, DEV_GPU};
use crate::ui::dialog::Look;
use crate::ui::gfx::{Align, Gfx, Rect};
use crate::ui::kit::{self, edge, faded, font, lit, mix, rect};
use crate::ui::parts::{self, INDENT, NAME, SMALL, TEXT as BODY};
use crate::ui::theme::{self, Color, Mode, Theme};
use crate::ui::widgets::{rule, Role, Ui, Widget};
use crate::ui::{fmt, graph, keys, monitor, power, strip, window};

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
        Row::Theme => Some("Theme"),
        Row::Accent => Some("Accent color"),
        Row::Tabs => Some("Tabs on Monitor"),
        Row::Limits => Some("Warn when it gets too hot"),
        Row::Supply => Some("For a better estimate"),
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
                Row::Accent => self.draw_accents(g, ui, at, t),
                Row::Tabs => self.draw_tabs(g, ui, at, t),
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
            Row::Clear => self.shared.data_dir.is_some() && place::shown().is_none(),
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
        const GAP: f32 = 12.0;
        let chosen = window::chosen(t).0;
        let w = ((r.w - 2.0 * GAP) / 3.0).floor();
        let h = (w * 0.66).round();
        let of = |mode| {
            theme::resolve(
                mode,
                window::chosen(&theme::resolve(mode, theme::Accent::Teal)).1,
            )
        };
        let (light, dark) = (of(Mode::Light), of(Mode::Dark));
        for (i, (_, name, mode)) in window::MODES.iter().enumerate() {
            let id = Row::Theme.id(MORE + i as u32);
            let at = rect(r.x + i as f32 * (w + GAP), r.y + 3.0, w, h);
            let heat = ui.heat(id).min(1.0);
            match mode {
                Mode::Light => preview(g, at, &light, heat),
                Mode::Dark => preview(g, at, &dark, heat),
                Mode::System => {
                    // By day and by night.
                    let half = (w / 2.0).round();
                    for (x, w, theme) in [(at.x, half, &light), (at.x + half, w - half, &dark)] {
                        g.push_clip(rect(x, at.y, w, at.h));
                        preview(g, at, theme, heat);
                        g.pop_clip();
                    }
                }
            }
            let on = *mode == chosen;
            let line = match on {
                true => (t.accent, 2.0),
                false => (faded(t.text, 0.16 + 0.3 * heat), 1.0),
            };
            let out = if on { 3.0 } else { 0.0 };
            let ring = rect(at.x - out, at.y - out, w + 2.0 * out, h + 2.0 * out);
            g.rrect(ring, 8.0 + out, None, Some(line));
            let name = if *mode == Mode::System {
                "Like Windows"
            } else {
                name
            };
            let ink = if on { t.text } else { t.text_secondary };
            let label = rect(at.x, at.y + h + 7.0, w, 20.0);
            let weight = if on { 600 } else { 400 };
            g.text(name, label, font(13, weight), ink, Align::Center);
            let all = rect(at.x, at.y, w, h + 28.0);
            ui.add(Widget {
                action: window::THEME + i as u32,
                selected: on,
                ..Widget::new(id, Role::Radio, all, format!("Theme: {name}"))
            });
        }
        self.draw_words(g, ui, Row::Theme, (r.x, r.y + h + 34.0, r.w), t)
    }

    fn draw_accents(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let chosen = window::chosen(t).1;
        let shade = if t.dark { Mode::Dark } else { Mode::Light };
        let w = r.w / window::ACCENTS.len() as f32;
        for (i, (_, name, accent)) in window::ACCENTS.iter().enumerate() {
            let id = Row::Accent.id(MORE + i as u32);
            let all = rect(r.x + i as f32 * w, r.y, w, 62.0);
            let of = theme::resolve(shade, *accent);
            let on = *accent == chosen;
            // The dot of the chosen one keeps its distance from the ring.
            let pick = ui.eased(id, f32::from(u8::from(on)));
            let size = 30.0 + 3.0 * ui.heat(id).min(1.0) - 4.0 * pick;
            let mid = (all.x + w / 2.0, all.y + 20.0);
            let dot = rect(mid.0 - size / 2.0, mid.1 - size / 2.0, size, size);
            g.rrect(dot, size / 2.0, Some(of.accent), edge(t));
            if pick > 0.0 {
                let ring = rect(mid.0 - 18.0, mid.1 - 18.0, 36.0, 36.0);
                g.rrect(ring, 18.0, None, Some((faded(of.accent, pick), 2.0)));
                let tick = rect(mid.0 - 8.0, mid.1 - 8.0, 16.0, 16.0);
                g.icon("check", tick, faded(of.on_accent, pick));
            }
            let ink = if on { t.text } else { t.text_secondary };
            let label = rect(all.x, all.y + 42.0, w, 18.0);
            g.text(
                name,
                label,
                font(12, if on { 600 } else { 400 }),
                ink,
                Align::Center,
            );
            ui.add(Widget {
                action: window::ACCENT + i as u32,
                selected: on,
                ..Widget::new(id, Role::Radio, all, format!("Accent color: {name}"))
            });
        }
        r.y + 64.0
    }

    /// The tabs as Monitor has them, with what they say now.
    fn draw_tabs(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        const ALL: [Measure; 8] = [
            Measure::Cpu,
            Measure::Mem,
            Measure::Disk,
            Measure::Gpu,
            Measure::Net,
            Measure::Procs,
            Measure::Temp,
            Measure::Power,
        ];
        const GAP: f32 = 8.0;
        const H: f32 = 52.0;
        let sys = lock(&self.shared.live).ring.back().map(|r| r.sys.clone());
        let hidden = self.setting("tabs_hidden");
        let w = (r.w - 3.0 * GAP) / 4.0;
        for (i, (key, name)) in TAB_NAMES.iter().enumerate() {
            let id = Row::Tabs.id(MORE + i as u32);
            let (col, line) = ((i % 4) as f32, (i / 4) as f32);
            let at = rect(r.x + col * (w + GAP), r.y + line * (H + GAP), w, H);
            let on = !hidden.split(',').any(|h| h == *key);
            let part = ui.eased(id, f32::from(u8::from(on))).clamp(0.0, 1.0);
            let line = edge(t).unwrap_or((faded(t.text, 0.18 * (1.0 - part)), 1.0));
            g.rrect(at, 8.0, Some(faded(t.card, part)), Some(line));
            if let Some(fill) = lit(ui, id, t) {
                g.rrect(at, 8.0, Some(fill), None);
            }
            let ink = mix(faded(t.text_secondary, 0.75), t.text, part);
            let words = rect(at.x + 10.0, at.y + 8.0, w - 32.0, 16.0);
            g.text(name, words, font(12, 400), ink, Align::Left);
            let value = sys.as_ref().and_then(|s| monitor::tab_value(ALL[i], s));
            let value = value.filter(|_| on);
            let value = value.unwrap_or(if on { "\u{2013}" } else { "Hidden" }.into());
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
                ..Widget::new(id, Role::Switch, at, format!("Show the tab {name}"))
            });
        }
        let y = r.y + 2.0 * H + GAP + 8.0;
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
        for (i, name) in ["CPU", "GPU", "Disks"].into_iter().enumerate() {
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
        let what = ["the CPU", "the GPU", "a disk"][i];
        // Name, limit and switch.
        let band = rect(r.x, r.y, r.w, 28.0);
        g.text(name, band, NAME, t.text, Align::Left);
        let text = limit.map_or("No warning".into(), |v| fmt::temp(u64::from(v) * 10));
        let (font_, ink) = match limit {
            Some(v) => (font(16, 600), graph::heat(f64::from(v) * 10.0, hot, t)),
            None => (SMALL, t.text_secondary),
        };
        let at = rect(r.x + 60.0, r.y, r.w - 60.0 - 52.0, 28.0);
        g.text_right(&text, at, font_, ink);
        let said = format!("Warn when {what} gets too hot");
        kit::switch(g, ui, part(WARN), band, &said, limit.is_some(), true, t);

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
            Some(v) => format!("{} now", fmt::temp(v)),
            None => "Not measured now".into(),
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
                format!("Warn when {what} is hotter than"),
            )
        });
    }

    /// The two units side by side, with the right end at `end`.
    fn draw_units(&self, g: &mut Gfx, ui: &mut Ui, end: f32, y: f32, t: &Theme) -> f32 {
        const W: f32 = 52.0;
        let chosen = usize::from(self.setting("temp_unit") == "f");
        let all = rect(end - 2.0 * W, y, 2.0 * W, 28.0);
        g.rrect(all, 14.0, Some(t.period_button), edge(t));
        let at = ui.eased(Row::TempUnit.id(0), chosen as f32);
        let mark = rect(all.x + 2.0 + at * W, y + 2.0, W - 4.0, 24.0);
        g.rrect(mark, 12.0, Some(t.accent), None);
        for (i, (_, name, sign)) in UNITS.iter().enumerate() {
            let id = Row::TempUnit.id(MORE + i as u32);
            let at = rect(all.x + i as f32 * W, y, W, 28.0);
            let on = i == chosen;
            if let Some(fill) = lit(ui, id, t).filter(|_| !on) {
                g.rrect(
                    rect(at.x + 2.0, y + 2.0, W - 4.0, 24.0),
                    12.0,
                    Some(fill),
                    None,
                );
            }
            let ink = if on { t.on_accent } else { t.text };
            g.text(sign, at, font(13, 500), ink, Align::Center);
            ui.add(Widget {
                action: id,
                selected: on,
                ..Widget::new(id, Role::Radio, at, *name)
            });
        }
        all.x
    }

    // --- Power and cost ---

    /// What the price means, with what this PC has used where that is known.
    pub(super) fn example(&self) -> (String, String) {
        let Some(price) = self.price() else {
            return (
                "What does this PC cost?".into(),
                "Enter the price of one kWh, and you see it here.".into(),
            );
        };
        // 100 W for an hour, in 0.1 J.
        const USUAL: u64 = 100 * 3600 * 10;
        let (dj, first) = match self.hour {
            Some((dj, secs)) => {
                let hour = (dj as f64 * 3600.0 / f64::from(secs)) as u64;
                let what = match secs {
                    3000.. => "At this price the last hour cost about",
                    _ => "At this price an hour like now costs about",
                };
                (hour, what)
            }
            None => (USUAL, "A PC that takes 100 W costs about"),
        };
        let hour = match self.hour {
            Some(_) => price.of(dj),
            None => format!("{} an hour", price.of(dj)),
        };
        let month = price.of(dj * 8 * 30);
        (
            format!("{first} {hour}."),
            format!("On for 8 hours a day, that is about {month} a month."),
        )
    }

    fn draw_example(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let (first, second) = self.example();
        let (x, w) = (r.x + 14.0 + INDENT, r.w - 28.0 - INDENT);
        let h1 = g.paragraph(&first, (0.0, 0.0), w, NAME, None);
        let h2 = g.paragraph(&second, (0.0, 0.0), w, SMALL, None);
        let card = rect(r.x, r.y, r.w, h1 + h2 + 30.0);
        g.rrect(card, 12.0, Some(t.card), edge(t));
        g.icon("bolt", rect(r.x + 14.0, r.y + 13.0, 20.0, 20.0), t.accent);
        g.paragraph(&first, (x, r.y + 13.0), w, NAME, Some(t.text));
        g.paragraph(
            &second,
            (x, r.y + 17.0 + h1),
            w,
            SMALL,
            Some(t.text_secondary),
        );
        ui.add(Widget::new(
            EXAMPLE,
            Role::Text,
            card,
            format!("{first} {second}"),
        ));
        card.y + card.h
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
            let at = rect(r.x, y, r.w, 36.0);
            g.text(name, at, BODY, t.text, Align::Left);
            let id = Row::Shortcuts.id(MORE + i as u32);
            let (waits, chord) = (self.waits == Some(i), self.chord(i));
            let text = match chord {
                _ if waits => "Press the new keys\u{2026}".into(),
                Some(chord) => keys::show(chord),
                None => "None".into(),
            };
            match chord.filter(|_| !waits) {
                Some(chord) => draw_keys(g, ui, id, at, &text, chord.mods.count_ones(), t),
                None => {
                    let look = if waits { Look::Main } else { Look::Plain };
                    let label = if waits { &text } else { "Choose keys" };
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
            if text.is_empty() {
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
        for f in FIELDS.iter().filter(|f| f.row == row).rev() {
            left = self.draw_field(g, ui, f, left, band.y, t) - 8.0;
        }
        // Placed from the right, but Tab goes from the left.
        ui.widgets[from..].reverse();
        let head = (left - 8.0 - x - INDENT).max(0.0);
        let head = rect(x + INDENT, band.y, head, band.h);
        g.text(&title, head, NAME, t.text, Align::Left);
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
            Row::Price => y = self.draw_example(g, ui, rect(at.x, y + 10.0, at.w, 0.0), t),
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
                ..Widget::new(id(BAR), Role::Text, bar, "Copied")
            });
            return bar.y + bar.h + 8.0;
        }
        let place = self.place();
        let choose = (CHOOSE, "Choose another folder\u{2026}");
        let (first, second) = match place.trouble {
            None => return r.y,
            // Nothing can be done with this one.
            Some(Trouble::NotOurs(_)) if !place.given => (choose, (AGAIN, "Try again")),
            Some(Trouble::Rights) => ((REPAIR, "Repair\u{2026}"), choose),
            Some(_) => ((AGAIN, "Try again"), choose),
        };
        let second = (second.0 != CHOOSE || !place.given).then_some(second);
        let standard = (STANDARD, "Use the standard folder\u{2026}");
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
        let id = f.row.id(f.part);
        let line = if ui.hot == Some(id) {
            t.text
        } else {
            t.text_secondary
        };
        g.rrect(r, 6.0, Some(t.search), Some((line, 1.0)));
        let inner = rect(r.x + 10.0, r.y, r.w - 18.0, r.h);
        // What counts while it is empty.
        let hint = match f.key {
            "currency" if !self.sign.is_empty() => &self.sign,
            _ => f.hint,
        };
        let shown = match &self.edit {
            Some((mine, text)) if mine.key == f.key => {
                text.draw(g, inner, hint, true, t);
                text.text.clone()
            }
            _ => {
                let text = self.box_for(f);
                // Without a caret, a long text shows its beginning.
                let ink = if text.text.is_empty() {
                    t.text_secondary
                } else {
                    t.text
                };
                let words = if text.text.is_empty() {
                    hint
                } else {
                    &text.text
                };
                g.text(words, inner, BODY, ink, Align::Left);
                text.text
            }
        };
        ui.add(Widget {
            value: shown,
            ..Widget::new(id, Role::Edit, r, f.name)
        });
        r.x
    }
}

/// A small window in the colors of a theme. Under the pointer its graph gets lively.
pub(super) fn preview(g: &mut Gfx, r: Rect, t: &Theme, heat: f32) {
    let at = |x: f32, y: f32, w: f32, h: f32| rect(r.x + x * r.w, r.y + y * r.h, w * r.w, h * r.h);
    g.rrect(r, 8.0, Some(t.bg_top), None);
    g.rrect(at(0.05, 0.08, 0.1, 0.84), 4.0, Some(t.nav), None);
    for (i, y) in [0.15, 0.28, 0.41].into_iter().enumerate() {
        let ink = if i == 0 { t.accent } else { faded(t.text, 0.3) };
        g.rrect(at(0.08, y, 0.04, 0.06), 2.0, Some(ink), None);
    }
    g.rrect(
        at(0.21, 0.12, 0.26, 0.08),
        2.0,
        Some(faded(t.text, 0.85)),
        None,
    );
    g.rrect(
        at(0.52, 0.13, 0.16, 0.05),
        2.0,
        Some(faded(t.text, 0.3)),
        None,
    );
    const LINE: [f32; 9] = [0.2, 0.35, 0.28, 0.62, 0.5, 0.78, 0.55, 0.68, 0.5];
    let (left, low, wide, high) = (0.21, 0.6, 0.72, 0.3);
    let point = |(i, v): (usize, f32)| {
        // Every other point goes up, the rest down.
        let v = v + heat * if i % 2 == 0 { -0.12 } else { 0.16 };
        let x = left + wide * i as f32 / (LINE.len() - 1) as f32;
        (r.x + x * r.w, r.y + (low - v * high) * r.h)
    };
    let line: Vec<(f32, f32)> = LINE.into_iter().enumerate().map(point).collect();
    let mut under = line.clone();
    under.extend([
        (r.x + (left + wide) * r.w, r.y + low * r.h),
        (r.x + left * r.w, r.y + low * r.h),
    ]);
    g.gradient_fill(&under, faded(t.accent, 0.35), faded(t.accent, 0.05));
    g.polyline(&line, t.accent, 1.5);
    for (y, w) in [(0.7, 0.34), (0.81, 0.18)] {
        g.rrect(at(0.21, y, 0.05, 0.06), 2.0, Some(faded(t.text, 0.4)), None);
        g.rrect(
            at(0.29, y + 0.01, 0.22, 0.04),
            1.5,
            Some(faded(t.text, 0.55)),
            None,
        );
        g.rrect(
            at(0.57, y + 0.01, 0.36, 0.04),
            1.5,
            Some(faded(t.text, 0.12)),
            None,
        );
        g.rrect(at(0.57, y + 0.01, w * 0.8, 0.04), 1.5, Some(t.accent), None);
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
