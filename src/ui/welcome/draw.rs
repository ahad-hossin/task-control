//! The card of the setup. It has the same size on every step, so that what leads on stays under
//! the pointer.

use super::work::{State, Task, NOT_INSTALLED};
use super::{
    Welcome, AGAIN, ALERTS, BACK, INSTALL, KEEP, LATER, LINE, LOOK, NEXT, READY, REPLACE, SKIP,
    STEPS, TEMP, TEXTS, UPDATES,
};
use crate::lang;
use crate::ui::choices;
use crate::ui::gfx::{Align, Font, Gfx, Rect};
use crate::ui::kit::{self, edge, faded, font, rect, Look};
use crate::ui::parts::{self, INDENT, NAME, SMALL, TEXT};
use crate::ui::settings::WAY as ASIDE;
use crate::ui::theme::{Color, Theme};
use crate::ui::widgets::{high_contrast_theme, popup, Role, Ui, Widget};

const SIZE: (f32, f32) = (560.0, 586.0);
const PAD: f32 = 28.0;
const TITLE: Font = font(22, 600);

// What is only read.
const STEP_OF: u32 = TEXTS;
const HEAD: u32 = TEXTS + 1;
const SAYS: u32 = TEXTS + 2;
const THEMES: u32 = TEXTS + 0x10;
const ACCENTS: u32 = TEXTS + 0x20;
const THEME_TITLE: u32 = TEXTS + 3;
const ACCENT_TITLE: u32 = TEXTS + 4;
const HIDDEN: u32 = TEXTS + 5;
const FOOT: u32 = TEXTS + 8;
/// Icon, name and explanation of a line of the last step.
type Words = (&'static str, String, String);

fn words(task: &Task) -> Words {
    let (icon, name, text): (_, String, String) = match task {
        Task::Notify(true) => (
            "bell",
            t!("Show alerts as Windows notifications").into(),
            String::new(),
        ),
        Task::Notify(false) => (
            "bell",
            t!("Show alerts only in Task Control").into(),
            String::new(),
        ),
        Task::Keep(long) => match choices::split_keep(long) {
            (n, _) if n.is_empty() => ("calendar", t!("Keep all history").into(), String::new()),
            (n, unit) => (
                "calendar",
                tf!(
                    "Delete history older than {long} for good",
                    long = choices::span(&n, unit)
                ),
                String::new(),
            ),
        },
        Task::Updates(true) => (
            "refresh",
            t!("Tell me about new versions").into(),
            t!("Asks GitHub once a day. GitHub sees your internet address, nothing else.").into(),
        ),
        Task::Updates(false) => (
            "refresh",
            t!("Do not look for new versions").into(),
            String::new(),
        ),
        Task::Temp(true) => (
            "temperature",
            t!("Read the CPU temperature").into(),
            t!("Installs a small driver, PawnIO by namazso, signed by Microsoft.").into(),
        ),
        Task::Temp(false) => (
            "temperature",
            t!("Stop reading the CPU temperature").into(),
            t!("Removes the driver PawnIO, unless another program has installed it.").into(),
        ),
        Task::Replace(true) => (
            "speedometer_middle",
            t!("Replace Windows Task Manager").into(),
            t!("Also from the taskbar and with Ctrl+Shift+Esc. Some antivirus programs report this.").into(),
        ),
        Task::Replace(false) => (
            "speedometer_middle",
            t!("Use Windows Task Manager again").into(),
            t!("Ctrl+Shift+Esc then opens it, as before.").into(),
        ),
        Task::Install => (
            "power",
            t!("Install Task Control").into(),
            t!("Starts with Windows from then on. This window closes and opens again.").into(),
        ),
    };
    (icon, name, text)
}

/// Where a choice is found later.
fn later(task: &Task) -> &'static str {
    match task {
        Task::Notify(_) => t!("Later: at the end of the page Alerts."),
        Task::Keep(_) => t!("Later: Settings, History."),
        Task::Temp(_) => t!("Later: Settings, Temperature."),
        Task::Replace(_) | Task::Install | Task::Updates(_) => {
            t!("Later: Settings, Start and shortcuts.")
        }
    }
}

impl Welcome {
    /// Draws the card in the middle of `area`, over what is there. True: it has scrolled to what has
    /// the focus, and has to be drawn once more.
    pub fn draw(&mut self, g: &mut Gfx, ui: &mut Ui, area: Rect, t: &Theme) -> bool {
        let y = self.scroll.y;
        let (w, h) = (SIZE.0.min(area.w - 24.0), SIZE.1.min(area.h - 24.0));
        let card = rect(
            (area.x + (area.w - w) / 2.0).round(),
            (area.y + (area.h - h) * 0.45).round(),
            w,
            h,
        );
        popup(g, card, 16.0, t);
        if let Some(id) = self.focus.take() {
            ui.focus = Some(id);
        }
        let (title, says) = self.head();
        let head = tf!(
            "Step {step} of {steps}",
            step = self.step + 1,
            steps = STEPS
        );
        ui.dialog = format!("{head}. {title}. {says}");
        self.draw_way(g, ui, card, &head, t);

        let part = self.turn.value();
        let (x, w) = (card.x + PAD, card.w - 2.0 * PAD);
        let foot = card.y + card.h - 32.0 - 22.0;
        // What moves in stays on the card.
        g.push_clip(rect(card.x + 1.0, card.y, card.w - 2.0, card.h));
        g.aside((self.side * ASIDE * part, 0.0), 1.0 - part, |g| {
            let at = rect(x, card.y + 66.0, w, 30.0);
            g.text(&title, at, TITLE, t.text, Align::Left);
            ui.add(Widget::new(HEAD, Role::Text, at, title.clone()));
            let y = at.y + 34.0;
            let high = g.paragraph(&says, (x, y), w, TEXT, Some(t.text_secondary));
            let at = rect(x, y, w, high.max(1.0));
            ui.add(Widget::new(SAYS, Role::Text, at, says.clone()));
            let top = y + high + 16.0;
            self.draw_body(g, ui, rect(x, top, w, (foot - 12.0 - top).max(0.0)), t);
        });
        g.pop_clip();
        self.draw_foot(g, ui, rect(x, foot, w, 32.0), t);
        self.scroll.y != y
    }

    /// The question of a step, and what helps to answer it.
    fn head(&self) -> (String, String) {
        let (title, says) = match self.step {
            LOOK => (
                if self.again {
                    t!("Set up Task Control")
                } else {
                    t!("Welcome to Task Control")
                },
                if self.installed && !self.again {
                    t!("It is installed and starts when you sign in. First, choose how it looks.")
                } else {
                    t!("It shows which apps use your PC, now and earlier. First, choose how it looks.")
                },
            ),
            _ => return self.end_head(),
        };
        (title.into(), says.into())
    }

    fn end_head(&self) -> (String, String) {
        let Some(run) = &self.run else {
            let says = match self.again && self.tasks().is_empty() {
                true => t!("Everything stays as it is."),
                false => t!("Nothing is installed or replaced until you click Start. Switch off what you do not want."),
            };
            return (t!("Ready").into(), says.into());
        };
        let lines = run.lines();
        let failed = lines.iter().filter(|l| matches!(l.1, State::Failed(_)));
        let (title, says) = match failed.count() {
            _ if run.working() => {
                let says = t!("This takes a few seconds.").to_string();
                (t!("Working on it"), says)
            }
            0 => (
                t!("All set"),
                t!("You can change all of it in Settings.").to_string(),
            ),
            1 => (
                t!("One thing did not work"),
                t!("Everything else is done, and Task Control works without it.").into(),
            ),
            n => (
                t!("Some things did not work"),
                tf!(
                    "{n} of {all}. Task Control works without them.",
                    n = n,
                    all = lines.len()
                ),
            ),
        };
        (title.into(), says)
    }

    /// How far the user is, and the way out.
    fn draw_way(&self, g: &mut Gfx, ui: &mut Ui, card: Rect, head: &str, t: &Theme) {
        const GAP: f32 = 6.0;
        let (x, w) = (card.x + PAD, card.w - 2.0 * PAD);
        let one = (w - GAP * (STEPS - 1) as f32) / STEPS as f32;
        for i in 0..STEPS {
            let at = rect(x + i as f32 * (one + GAP), card.y + 20.0, one, 4.0);
            let part = ui.eased(
                STEP_OF + 0x800 + i as u32,
                f32::from(u8::from(i <= self.step)),
            );
            g.rrect(at, 2.0, Some(faded(t.text, 0.12)), edge(t));
            if part > 0.0 {
                g.rrect(at, 2.0, Some(faded(t.accent, part)), None);
            }
        }
        let at = rect(x, card.y + 32.0, 120.0, 28.0);
        g.text(head, at, font(12, 400), t.text_secondary, Align::Left);
        ui.add(Widget::new(STEP_OF, Role::Text, at, head));
        if self.run.is_none() {
            let text = if self.again {
                t!("Close")
            } else {
                t!("Skip setup")
            };
            let wide = parts::plain_width(g, text);
            let at = rect(x + w - wide + 8.0, card.y + 32.0, wide, 28.0);
            parts::plain(g, ui, SKIP, at, text, None, text, t);
        }
    }

    fn draw_foot(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        let working = self.working();
        let main = match &self.run {
            Some(_) => t!("Done"),
            None if self.step < READY => t!("Next"),
            None if self.again && self.tasks().is_empty() => t!("Done"),
            None => t!("Start", "verb"),
        };
        if self.step > LOOK && self.run.is_none() {
            let w = kit::button_width(g, t!("Back")).max(88.0);
            let at = rect(r.x, r.y, w, r.h);
            kit::button(g, ui, BACK, at, t!("Back"), Look::Plain, true, t);
        } else if self.step == LOOK {
            let text = t!("You can change all of this later in Settings.");
            let at = rect(r.x, r.y, r.w - 124.0, r.h);
            g.text(text, at, font(12, 400), t.text_secondary, Align::Left);
            ui.add(Widget::new(FOOT, Role::Text, at, text));
        }
        let at = rect(r.x + r.w - 112.0, r.y, 112.0, r.h);
        kit::button(g, ui, NEXT, at, main, Look::Main, !working, t);
    }

    /// The middle of the card, which scrolls where a small screen has no room for all of it.
    fn draw_body(&mut self, g: &mut Gfx, ui: &mut Ui, view: Rect, t: &Theme) {
        let from = ui.widgets.len();
        let y = self.scroll.y;
        let at = rect(view.x, view.y - y, view.w, view.h);
        // Rings and shadows reach a little further.
        g.push_clip(rect(
            view.x - 8.0,
            view.y - 6.0,
            view.w + 16.0,
            view.h + 12.0,
        ));
        let end = match self.step {
            LOOK => self.draw_look(g, ui, at, t),
            _ => self.draw_list(g, ui, at, t),
        };
        g.pop_clip();
        let high = (end - at.y).floor();
        self.scroll.set(view, high);
        if self.scroll.most() > 0.0 {
            let body = ui.widgets[from..].iter();
            let focus = ui.focus.filter(|_| ui.keyboard);
            if let Some(w) = body.into_iter().find(|w| Some(w.id) == focus) {
                let top = w.rect.y - at.y;
                self.scroll.reveal(top - 8.0, top + w.rect.h + 8.0);
                self.scroll.set(view, high);
            }
            ui.cut(from, view);
            self.scroll.draw(g, ui, TEXTS + 0xF00, t);
        }
    }

    // --- The steps. Each draws from `r.y` down and returns where it ends. ---

    fn draw_look(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let at = rect(r.x, r.y, r.w, 20.0);
        kit::heading(g, ui, THEME_TITLE, at, t!("Theme"), t);
        let mut y = choices::themes(g, ui, THEMES, rect(r.x, r.y + 26.0, r.w, 0.0), t);
        if high_contrast_theme(t) {
            y = say(
                g,
                ui,
                (
                    HIDDEN,
                    t!("Seen once Windows' contrast theme is switched off."),
                ),
                (r.x, y, r.w),
                (SMALL, t.text_secondary),
            );
        }
        let at = rect(r.x, y + 14.0, r.w, 20.0);
        kit::heading(g, ui, ACCENT_TITLE, at, t!("Accent color"), t);
        choices::accents(g, ui, ACCENTS, rect(r.x, y + 40.0, r.w, 0.0), t)
    }

    /// What "Start" does, each with a switch.
    fn draw_offers(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let want = &self.want;
        let mut all = Vec::new();
        if !self.installed {
            all.push((INSTALL, Task::Install, want.install, true));
        }
        let can = want.install && !self.taken();
        all.push((REPLACE, Task::Replace(true), want.replace && can, can));
        let on = want.updates && want.install;
        all.push((UPDATES, Task::Updates(true), on, want.install));
        if self.readable {
            all.push((TEMP, Task::Temp(true), want.temp, true));
        }
        let long = match want.keep.as_str() {
            "" => self.span(),
            long => long,
        };
        all.push((KEEP, Task::Keep(long.into()), !want.keep.is_empty(), true));
        all.push((ALERTS, Task::Notify(true), want.notify, true));
        let mut y = r.y;
        for (id, task, on, can) in all {
            let (icon, name, text) = words(&task);
            let text = match id {
                REPLACE if self.taken() => {
                    t!("Another program does this already. Switch it off there first.")
                }
                _ if !can => lang::get(NOT_INSTALLED),
                _ => &text,
            };
            let at = rect(r.x, y, r.w, 0.0);
            y = draw_switch(g, ui, at, (id, icon, &name, text), (on, can), t) + 14.0;
        }
        y
    }

    fn draw_list(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let mut y = r.y;
        match &self.run {
            Some(run) => {
                for (i, (task, state)) in run.lines().iter().enumerate() {
                    let at = rect(r.x, y, r.w, 0.0);
                    y = self.draw_line(g, ui, at, i as u32, (task, state), t);
                }
            }
            None => y = self.draw_offers(g, ui, r, t),
        }
        if !self.working() {
            // Only so that it is known; there is nothing to set up for it here.
            y += 8.0;
            g.icon(
                "user",
                rect(r.x + 1.0, y + 1.0, 16.0, 16.0),
                t.text_secondary,
            );
            y = say(
                g,
                ui,
                (
                    FOOT,
                    t!("Your own AI can look at this PC too, if you want: Settings, Your AI."),
                ),
                (r.x + INDENT + 4.0, y, r.w - INDENT - 4.0),
                (SMALL, t.text_secondary),
            );
        }
        y
    }

    fn draw_line(
        &self,
        g: &mut Gfx,
        ui: &mut Ui,
        r: Rect,
        i: u32,
        (task, state): (&Task, &State),
        t: &Theme,
    ) -> f32 {
        let (icon, name, text) = words(task);
        let at = rect(r.x, r.y + 1.0, 20.0, 20.0);
        let faint = matches!(state, State::Waiting);
        match state {
            State::Done => draw_tick(g, rect(at.x + 1.0, at.y, 18.0, 18.0), 1.0, t),
            State::Failed(_) => g.icon("danger_triangle", at, t.text),
            State::Working => {
                // Without motion: a dot in a ring, beside words that say it too.
                let ring = rect(at.x + 1.0, at.y, 18.0, 18.0);
                g.rrect(ring, 9.0, None, Some((t.accent, 2.0)));
                g.rrect(
                    rect(ring.x + 5.0, ring.y + 5.0, 8.0, 8.0),
                    4.0,
                    Some(t.accent),
                    None,
                );
            }
            _ => g.icon(icon, at, t.text_secondary),
        }
        let (x, w) = (r.x + INDENT + 4.0, r.w - INDENT - 4.0);
        let ink = if faint { t.text_secondary } else { t.text };
        let band = rect(x, r.y, w, 20.0);
        g.text(&name, band, NAME, ink, Align::Left);
        let (text, ink) = match state {
            State::Failed(why) => (why.clone(), t.text),
            State::Later => (later(task).into(), t.text_secondary),
            State::Working if *task == Task::Install => (
                t!("This window closes and opens again.").into(),
                t.text_secondary,
            ),
            State::Working => (t!("Working on it\u{2026}").into(), t.text_secondary),
            State::Done => (String::new(), t.text_secondary),
            State::Waiting => (text, t.text_secondary),
        };
        let mut y = band.y + 20.0;
        y += g.paragraph(&text, (x, y), w, SMALL, Some(ink));
        let said = match state {
            State::Done => t!("Done", "state").into(),
            State::Waiting => t!("Waits").into(),
            State::Working => tf!("Working on it. {text}", text = text),
            _ => text.clone(),
        };
        ui.add(Widget {
            value: said,
            ..Widget::new(
                LINE + i,
                Role::Text,
                rect(x, band.y, w, y - band.y),
                name.clone(),
            )
        });
        if matches!(state, State::Failed(_)) && !self.working() {
            let mut x = x;
            y += 6.0;
            // What only waits for the installation has nothing to try by itself.
            let alone = !matches!(task, Task::Replace(_)) || self.installed;
            if alone {
                let w = kit::button_width(g, t!("Try again"));
                let at = rect(x, y, w, 28.0);
                kit::button(g, ui, AGAIN + i, at, t!("Try again"), Look::Plain, true, t);
                name_last(ui, tf!("Try again: {name}", name = name));
                x += w + 8.0;
            }
            let w = parts::plain_width(g, t!("Later in Settings"));
            let at = rect(if alone { x } else { x - 8.0 }, y, w, 28.0);
            parts::plain(g, ui, LATER + i, at, t!("Later in Settings"), None, "", t);
            name_last(ui, tf!("Later in Settings: {name}", name = name));
            y += 28.0;
        }
        y + 12.0
    }
}

fn name_last(ui: &mut Ui, name: String) {
    if let Some(w) = ui.widgets.last_mut() {
        w.name = name;
    }
}

/// A filled dot with a tick, or an empty ring.
fn draw_tick(g: &mut Gfx, r: Rect, part: f32, t: &Theme) {
    let half = r.w / 2.0;
    g.rrect(
        r,
        half,
        None,
        Some((faded(t.text_secondary, 1.0 - part), 1.5)),
    );
    if part > 0.0 {
        g.rrect(r, half, Some(faded(t.accent, part)), None);
        let at = rect(r.x + 3.0, r.y + 3.0, r.w - 6.0, r.h - 6.0);
        g.icon("check", at, faded(t.on_accent, part));
    }
}

/// A paragraph with its widget. Returns where it ends.
fn say(
    g: &mut Gfx,
    ui: &mut Ui,
    (id, text): (u32, &str),
    (x, y, w): (f32, f32, f32),
    (font, ink): (Font, Color),
) -> f32 {
    let h = g.paragraph(text, (x, y), w, font, Some(ink));
    ui.add(Widget::new(id, Role::Text, rect(x, y, w, h), text));
    y + h
}

/// A row with a switch and what is said about it.
fn draw_switch(
    g: &mut Gfx,
    ui: &mut Ui,
    r: Rect,
    (id, icon, name, text): (u32, &str, &str, &str),
    (on, can): (bool, bool),
    t: &Theme,
) -> f32 {
    let ink = if can { t.text } else { t.text_secondary };
    g.icon(
        icon,
        rect(
            r.x,
            r.y + if text.is_empty() { 4.0 } else { 10.0 },
            20.0,
            20.0,
        ),
        ink,
    );
    let (x, w) = (r.x + INDENT, r.w - INDENT - 56.0);
    // In the middle of the switch where it stands alone.
    let top = if text.is_empty() { r.y + 4.0 } else { r.y };
    g.text(name, rect(x, top, w, 20.0), NAME, ink, Align::Left);
    let below = match text {
        "" => 0.0,
        _ => g.paragraph(text, (x, r.y + 20.0), w, SMALL, Some(t.text_secondary)),
    };
    let high = (20.0 + below).max(28.0);
    kit::switch(g, ui, id, rect(r.x, r.y, r.w, high), name, on, can, t);
    if let Some(w) = ui.widgets.last_mut() {
        w.value = text.into();
    }
    r.y + high
}
