//! The card of the setup. It has the same size on every step, so that what leads on stays under
//! the pointer.

use super::work::{State, Task};
use super::{
    Welcome, AGAIN, ALERTS, BACK, CANCEL, COST, CURRENCY, FOLDER, INSTALL, KEEP, KEEPS, LATER,
    LINE, LOOK, NEXT, PRICE, READY, REPLACE, SKIP, SPAN, STEPS, TEMP, TEXTS, TRY, UPDATES, WATCH,
    WAY,
};
use crate::place;
use crate::ui::cost::Price;
use crate::ui::gfx::{Align, Font, Gfx, Rect};
use crate::ui::kit::{self, edge, faded, font, lit, rect, Look};
use crate::ui::parts::{self, INDENT, NAME, SMALL, TEXT};
use crate::ui::settings::WAY as ASIDE;
use crate::ui::theme::{Color, Theme};
use crate::ui::widgets::{high_contrast_theme, popup, Role, Ui, Widget};
use crate::ui::{choices, fmt};

const SIZE: (f32, f32) = (560.0, 586.0);
const PAD: f32 = 28.0;
const TITLE: Font = font(22, 600);
const NOTE: Font = font(13, 500);
const CARD_NAME: Font = font(16, 600);
/// Room for the mark of a card where it has a line of its own.
const TAG_LINE: f32 = 26.0;

// What is only read.
const STEP_OF: u32 = TEXTS;
const HEAD: u32 = TEXTS + 1;
const SAYS: u32 = TEXTS + 2;
const THEMES: u32 = TEXTS + 0x10;
const ACCENTS: u32 = TEXTS + 0x20;
const THEME_TITLE: u32 = TEXTS + 3;
const ACCENT_TITLE: u32 = TEXTS + 4;
const PLACE: u32 = TEXTS + 5;
const PROBLEM: u32 = TEXTS + 6;
const EXAMPLE: u32 = TEXTS + 7;
const FOOT: u32 = TEXTS + 8;
const BAR: u32 = TEXTS + 9;
/// Of a switch: what it says below its name.
const ABOUT: u32 = TEXTS + 0x100;

/// Icon, name and explanation of a line of the last step.
type Words = (&'static str, String, String);

fn words(task: &Task, sign: &str) -> Words {
    let (icon, name, text): (_, String, String) = match task {
        Task::Price(price, currency) => {
            let name = match Price::new(price, currency, || sign.into()) {
                Some(p) => tf!("Count with {price} per kWh", price = p.exact()),
                None => t!("Show no cost, only kWh").into(),
            };
            ("dollar_minimalistic", name, String::new())
        }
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
        Task::Folder(plan) => {
            let to = plan.to.display();
            let (name, text) = match (plan.there, plan.begin) {
                (true, _) => (
                    t!("Use the history that is there"),
                    tf!("In {to}. The one of now stays where it is.", to = to),
                ),
                (_, true) => (
                    t!("Begin a history in another folder"),
                    tf!("In {to}.", to = to),
                ),
                _ => {
                    let size = fmt::bytes(plan.bytes);
                    let text = match plan.dumps {
                        true => tf!(
                            "To {to}, {size}, with the memory dumps.",
                            to = to,
                            size = size
                        ),
                        false => tf!("To {to}, {size}.", to = to, size = size),
                    };
                    (t!("Move the history"), text)
                }
            };
            ("database", name.into(), text)
        }
        Task::Temp(true) => (
            "temperature",
            t!("Read the CPU temperature").into(),
            t!("Installs the driver PawnIO.").into(),
        ),
        Task::Temp(false) => (
            "temperature",
            t!("Stop reading the CPU temperature").into(),
            t!("Removes the driver PawnIO, unless another program has installed it.").into(),
        ),
        Task::Replace(true) => (
            "speedometer_middle",
            t!("Replace Windows Task Manager").into(),
            t!("Also from the taskbar and with Ctrl+Shift+Esc.").into(),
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
        Task::Price(..) => t!("Later: Settings, Power and cost."),
        Task::Notify(_) => t!("Later: at the end of the page Alerts."),
        Task::Folder(_) | Task::Keep(_) => t!("Later: Settings, History."),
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
        self.focused = ui.focus;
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
                t!("It shows which apps use your PC, now and earlier. First, choose how it looks."),
            ),
            WAY => (
                t!("How do you want to use it?"),
                t!("Nothing is changed on this PC until you click Start on the last step."),
            ),
            WATCH => (
                t!("What should it watch?"),
                t!("Processor, memory, disks, network and graphics card are always recorded."),
            ),
            COST => (
                t!("What does your electricity cost?"),
                t!("Then you see what your PC costs. Leave it empty if you do not know it."),
            ),
            _ => return self.end_head(),
        };
        (title.into(), says.into())
    }

    fn end_head(&self) -> (String, String) {
        let Some(run) = &self.run else {
            let says = match self.tasks()[..] {
                [] if self.again => t!("Everything stays as it is."),
                [] => t!("Nothing is installed or changed on this PC. Recording has begun."),
                _ => t!("None of this happens until you click Start."),
            };
            return (t!("Ready").into(), says.into());
        };
        let lines = run.lines();
        let failed = lines.iter().filter(|l| matches!(l.1, State::Failed(_)));
        let (title, says) = match failed.count() {
            _ if run.working() => {
                let long =
                    |l: &(Task, State)| matches!(l.0, Task::Folder(_)) && l.1 == State::Working;
                let says = match lines.iter().any(long) {
                    true => t!("Moving a large history can take some minutes.").into(),
                    false => t!("This takes a few seconds.").into(),
                };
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
            WAY => self.draw_use(g, ui, at, t),
            WATCH => self.draw_watch(g, ui, at, t),
            COST => self.draw_cost(g, ui, at, t),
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
                    PLACE,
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

    fn draw_use(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        const GAP: f32 = 12.0;
        const HIGH: f32 = 142.0;
        let mut y = r.y;
        if self.installed {
            let (x, w) = (r.x + 16.0 + INDENT, r.w - 32.0 - INDENT);
            let (name, text) = (
                t!("Task Control is installed"),
                t!("To remove it, open Installed apps in the Settings of Windows."),
            );
            let below = parts::lines_h(g, text, w, SMALL, 20.0);
            let card = rect(r.x, y, r.w, 44.0 + below);
            g.rrect(card, 12.0, Some(t.card), edge(t));
            g.icon("check", rect(r.x + 16.0, y + 22.0, 20.0, 20.0), t.accent);
            let at = rect(x, y + 12.0, w, 20.0);
            g.text(name, at, NAME, t.text, Align::Left);
            let at = rect(x, y + 32.0, w, below);
            parts::lines(g, text, at, SMALL, t.text_secondary);
            let said = format!("{name}. {text}");
            ui.add(Widget::new(INSTALL, Role::Text, card, said));
            y += card.h + 14.0;
        } else {
            let w = (r.w - GAP) / 2.0;
            let install = self.want.install;
            let cards = [
                (
                    INSTALL,
                    t!("Install it"),
                    [
                        t!("Starts with Windows"),
                        t!("Records from the start"),
                        t!("Is in the Start menu"),
                    ],
                    install,
                ),
                (
                    TRY,
                    t!("Just try it"),
                    [
                        t!("Installs nothing"),
                        t!("Records until you exit it"),
                        t!("Can be installed later"),
                    ],
                    !install,
                ),
            ];
            // "Recommended" stands beside the name, or on a line of its own where it is too long.
            let name_w = g.text_width(cards[0].1, CARD_NAME).ceil();
            let tag_w = parts::mark_width(g, t!("Recommended"));
            let below = name_w + tag_w + 10.0 > w - 56.0;
            let high = HIGH + if below { TAG_LINE } else { 0.0 };
            for (i, (id, name, lines, on)) in cards.into_iter().enumerate() {
                let at = rect(r.x + i as f32 * (w + GAP), y, w, high);
                let good = id == INSTALL;
                self.draw_card(g, ui, at, (id, name, &lines), (on, good, below), t);
            }
            y += high + 14.0;
        }

        let can = self.want.install && !self.taken();
        let text = match () {
            _ if self.taken() => {
                t!("Another program does this already. Switch it off there first.")
            }
            _ if !self.want.install => t!("Choose \"Install it\" above to use this."),
            _ => t!("In the taskbar menu too. Some antivirus programs report this."),
        };
        let name = t!("Replace Windows Task Manager");
        let on = self.want.replace && can;
        let at = rect(r.x, y, r.w, 0.0);
        y = draw_switch(
            g,
            ui,
            at,
            (REPLACE, "speedometer_middle", name, text),
            (on, can),
            t,
        ) + 14.0;
        if self.want.install {
            let name = t!("Tell me about new versions");
            let text =
                t!("Asks GitHub once a day. GitHub sees your internet address, nothing else.");
            let at = rect(r.x, y, r.w, 0.0);
            let words = (UPDATES, "refresh", name, text);
            y = draw_switch(g, ui, at, words, (self.want.updates, true), t) + 14.0;
        }
        let y = self.draw_place(g, ui, rect(r.x, y, r.w, 40.0), t) + 14.0;
        self.draw_keep(g, ui, rect(r.x, y, r.w, 40.0), t)
    }

    /// The number in the box can be used, or there is none.
    fn keep_fits(&self) -> bool {
        choices::check(KEEPS, &self.keep.text).is_ok()
    }

    /// How long history is kept.
    fn draw_keep(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let from = ui.widgets.len();
        let end = (r.x + r.w, r.y + 6.0);
        let left = choices::draw_spans(g, ui, SPAN, self.unit, end, t) - 8.0;
        ui.widgets[from..].reverse();
        let field = rect(left - 60.0, end.1, 60.0, 28.0);
        let name = (t!("Days or months that are kept"), t!("All", "kept"));
        let on = ui.focus == Some(KEEP);
        choices::field(g, ui, KEEP, field, name, &self.keep, on, t);
        // Placed from the right, but Tab goes from the left.
        ui.widgets[from..].reverse();
        g.icon("calendar", rect(r.x, r.y + 10.0, 20.0, 20.0), t.text);
        let (x, w) = (r.x + INDENT, field.x - r.x - INDENT - 12.0);
        let (name, text) = (
            t!("Delete history older than"),
            t!("Empty: all of it is kept."),
        );
        g.text(name, rect(x, r.y, w, 20.0), NAME, t.text, Align::Left);
        let below = rect(x, r.y + 20.0, w, 20.0);
        g.text(text, below, SMALL, t.text_secondary, Align::Left);
        let all = rect(x, r.y, w, 40.0);
        let said = format!("{name}. {text}");
        ui.add(Widget::new(ABOUT + KEEP % 0x100, Role::Text, all, said));
        match self.note.as_ref().filter(|_| !self.keep_fits()) {
            Some(why) => {
                let at = (x, r.y + 42.0, r.w - INDENT);
                say(g, ui, (PROBLEM, why), at, (NOTE, t.text))
            }
            None => r.y + r.h,
        }
    }

    /// One of two ways, as something to pick up.
    fn draw_card(
        &self,
        g: &mut Gfx,
        ui: &mut Ui,
        r: Rect,
        (id, name, lines): (u32, &str, &[&str]),
        (on, good, below): (bool, bool, bool),
        t: &Theme,
    ) {
        g.rrect(r, 12.0, Some(t.card), edge(t));
        if let Some(fill) = lit(ui, id, t) {
            g.rrect(r, 12.0, Some(fill), None);
        }
        let part = ui.eased(id, f32::from(u8::from(on))).clamp(0.0, 1.0);
        let line = faded(t.text, 0.16 * (1.0 - part));
        g.rrect(r, 12.0, None, Some((line, 1.0)));
        g.rrect(r, 12.0, None, Some((faded(t.accent, part), 2.0)));
        let x = r.x + 16.0;
        let at = rect(x, r.y + 14.0, r.w - 56.0, 22.0);
        g.text(name, at, CARD_NAME, t.text, Align::Left);
        let mark = rect(r.x + r.w - 32.0, r.y + 16.0, 18.0, 18.0);
        draw_tick(g, mark, part, t);
        if good {
            let place = match below {
                true => (x, at.y + 11.0 + TAG_LINE),
                false => (x + g.text_width(name, CARD_NAME).ceil() + 10.0, at.y + 11.0),
            };
            parts::mark(g, place, t!("Recommended"), t);
        }
        let mut y = r.y + 46.0 + if below { TAG_LINE } else { 0.0 };
        for line in lines {
            let at = rect(r.x + 16.0, y, r.w - 32.0, 20.0);
            parts::lines(g, line, at, TEXT, t.text_secondary);
            y += 27.0;
        }
        let mut value = lines.join(". ");
        if good {
            value = format!("{value}. {}", t!("Recommended"));
        }
        ui.add(Widget {
            action: id,
            selected: on,
            value,
            ..Widget::new(id, Role::Radio, r, name)
        });
    }

    /// Where the history is or will be, and what may be wrong with another place.
    fn draw_place(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let place = choices::place(&self.shared);
        let dir = match &self.want.folder {
            Some(plan) => plan.to.display().to_string(),
            None => place.dir.display().to_string(),
        };
        let name = match &self.want.folder {
            Some(plan) if plan.there => t!("There is a history here already. It is used then."),
            Some(_) => t!("Your history will be kept in"),
            None if self.shared.data_dir.is_none() => t!("Your history is not recorded now"),
            None => t!("Your history is kept in"),
        };
        let mut wide = 0.0;
        // As in Settings: where something is wrong with the folder, there is more to say about it.
        if !place.given && place.trouble.is_none() && self.shared.data_dir.is_some() {
            let (text, ready) = match self.choosing {
                Some(_) => (t!("Choosing\u{2026}"), false),
                None => (t!("Change\u{2026}"), true),
            };
            wide = kit::button_width(g, text);
            let at = rect(r.x + r.w - wide, r.y + 6.0, wide, 28.0);
            kit::button(g, ui, FOLDER, at, text, Look::Plain, ready, t);
            if let Some(w) = ui.widgets.last_mut() {
                w.name = t!("Change the folder of the history").into();
            }
        }
        g.icon("database", rect(r.x, r.y + 10.0, 20.0, 20.0), t.text);
        let (x, w) = (r.x + INDENT, r.w - INDENT - wide - 12.0);
        let at = rect(x, r.y, w, 20.0);
        g.text(name, at, NAME, t.text, Align::Left);
        let below = rect(x, r.y + 20.0, w, 20.0);
        g.text(&dir, below, SMALL, t.text_secondary, Align::Left);
        let all = rect(x, r.y, w, 40.0);
        ui.add(Widget::new(PLACE, Role::Text, all, format!("{name} {dir}")));
        match self.note.as_ref().filter(|_| self.keep_fits()) {
            Some(why) => say(
                g,
                ui,
                (PROBLEM, why),
                (x, r.y + 42.0, r.w - INDENT),
                (NOTE, t.text),
            ),
            None => r.y + r.h,
        }
    }

    fn draw_watch(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let temp = match self.readable {
            true => (
                self.want.temp,
                t!("Windows does not tell programs this, so it needs a small driver: PawnIO by namazso, signed by Microsoft. It comes with Task Control, and switching this off removes it."),
                t!("Recommended for temperatures. The rest works without it."),
            ),
            false => (
                false,
                t!("Task Control cannot read the temperature of this processor yet. Those of disks and graphics card are shown."),
                "",
            ),
        };
        let mut y = r.y;
        for (id, icon, name, (on, text, more), can) in [
            (TEMP, "temperature", t!("CPU temperature"), temp, self.readable),
            (
                ALERTS,
                "bell",
                t!("Windows notifications for alerts"),
                (
                    self.want.notify,
                    t!("When an app crashes, hangs or uses far more than usual. At most one in 10 minutes."),
                    t!("Without them, alerts still wait for you in Task Control."),
                ),
                true,
            ),
        ] {
            let (x, w) = (r.x + 16.0, r.w - 32.0);
            // Measured first, as the ground lies under it.
            let wide = w - INDENT - 56.0;
            let high = g.paragraph(text, (0.0, 0.0), wide, SMALL, None)
                + g.paragraph(more, (0.0, 0.0), wide, NOTE, None);
            let gap = if more.is_empty() { 0.0 } else { 6.0 };
            let card = rect(r.x, y, r.w, 14.0 + 24.0 + high + gap + 14.0);
            g.rrect(card, 12.0, Some(t.card), edge(t));
            if let Some(fill) = lit(ui, id, t).filter(|_| can) {
                g.rrect(card, 12.0, Some(fill), None);
            }
            g.icon(icon, rect(x, y + 15.0, 20.0, 20.0), t.text);
            let band = rect(x + INDENT, y + 14.0, wide, 22.0);
            g.text(name, band, font(15, 600), t.text, Align::Left);
            let mut at = band.y + 24.0;
            at += g.paragraph(text, (band.x, at), wide, SMALL, Some(t.text_secondary)) + gap;
            g.paragraph(more, (band.x, at), wide, NOTE, Some(t.text));
            // All of the card can be clicked, and the switch is at the height of its name.
            kit::switch(g, ui, id, rect(x, band.y, w, 22.0), name, on, can, t);
            if let Some(w) = ui.widgets.last_mut() {
                w.rect = card;
                w.value = format!("{text} {more}");
            }
            y += card.h + 12.0;
        }
        y - 12.0
    }

    fn draw_cost(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let row = rect(r.x, r.y + 4.0, r.w, 40.0);
        g.icon(
            "dollar_minimalistic",
            rect(r.x, row.y + 10.0, 20.0, 20.0),
            t.text,
        );
        let at = rect(r.x + INDENT, row.y, 240.0, 20.0);
        g.text(t!("Price for one kWh"), at, NAME, t.text, Align::Left);
        let at = rect(at.x, row.y + 20.0, 240.0, 20.0);
        let from = t!("It is on your electricity bill.");
        g.text(from, at, SMALL, t.text_secondary, Align::Left);
        ui.add(Widget::new(ABOUT + PRICE % 0x100, Role::Text, at, from));
        let sign = rect(r.x + r.w - 72.0, row.y + 2.0, 72.0, 36.0);
        let price = rect(sign.x - 8.0 - 104.0, sign.y, 104.0, 36.0);
        let has = |id| ui.focus == Some(id);
        let (on_price, on_sign) = (has(PRICE), has(CURRENCY));
        let name = (t!("Price for one kWh"), t!("None"));
        choices::field(g, ui, PRICE, price, name, &self.price, on_price, t);
        let name = (t!("Currency"), self.sign.as_str());
        choices::field(g, ui, CURRENCY, sign, name, &self.currency, on_sign, t);
        let mut y = row.y + row.h + 8.0;
        if let Some(why) = &self.note {
            let at = (r.x + INDENT, y, r.w - INDENT);
            y = say(g, ui, (PROBLEM, why), at, (NOTE, t.text));
        }
        let price = self.typed_price();
        let words = choices::example(price.as_ref(), self.used());
        let at = rect(r.x, y + 12.0, r.w, 0.0);
        choices::draw_example(g, ui, EXAMPLE, at, words, t)
    }

    fn draw_list(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let lines = match &self.run {
            Some(run) => run.lines(),
            None => {
                let all = self.tasks().into_iter();
                all.map(|t| (t, State::Waiting)).collect()
            }
        };
        let mut y = r.y;
        for (i, (task, state)) in lines.iter().enumerate() {
            y = self.draw_line(g, ui, rect(r.x, y, r.w, 0.0), i as u32, (task, state), t);
        }
        if !self.working() {
            // Only so that it is known; there is nothing to set up for it here.
            y += if lines.is_empty() { 0.0 } else { 8.0 };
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
        let (icon, name, text) = words(task, &self.sign);
        let planned = self.run.is_none();
        let at = rect(r.x, r.y + 1.0, 20.0, 20.0);
        let faint = matches!(state, State::Waiting) && !planned;
        match state {
            // A tick would look as if it was done already.
            _ if planned => g.icon(icon, at, t.accent),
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
        let moving = place::shown().filter(|_| matches!(task, Task::Folder(_)));
        let (text, ink) = match state {
            State::Failed(why) => (why.clone(), t.text),
            State::Later => (later(task).into(), t.text_secondary),
            State::Working => match moving {
                Some(m) => (
                    tf!(
                        "{done} of {total}",
                        done = fmt::bytes(m.done),
                        total = fmt::bytes(m.total)
                    ),
                    t.text_secondary,
                ),
                None if *task == Task::Install => (
                    t!("This window closes and opens again.").into(),
                    t.text_secondary,
                ),
                None => (t!("Working on it\u{2026}").into(), t.text_secondary),
            },
            State::Done => (String::new(), t.text_secondary),
            State::Waiting => (text, t.text_secondary),
        };
        let mut y = band.y + 20.0;
        y += g.paragraph(&text, (x, y), w, SMALL, Some(ink));
        let said = match state {
            _ if planned => text.clone(),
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
        if let Some(m) = moving.filter(|_| *state == State::Working) {
            let part = (m.done as f32 / m.total.max(1) as f32).min(1.0);
            let bar = rect(x, y + 4.0, w, 4.0);
            g.rrect(bar, 2.0, Some(t.nav_pill), edge(t));
            let done = rect(bar.x, bar.y, (bar.w * part).max(4.0), bar.h);
            g.rrect(done, 2.0, Some(t.accent), None);
            ui.add(Widget {
                value: format!("{:.0} %", part * 100.0),
                ..Widget::new(BAR, Role::Text, bar, t!("Copied"))
            });
            y += 10.0;
            if !m.last {
                let at = rect(x, y + 6.0, kit::button_width(g, t!("Cancel")), 28.0);
                kit::button(g, ui, CANCEL, at, t!("Cancel"), Look::Plain, true, t);
                name_last(ui, t!("Cancel the move of the history").into());
                y += 34.0;
            }
        }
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
    g.icon(icon, rect(r.x, r.y + 10.0, 20.0, 20.0), ink);
    let (x, w) = (r.x + INDENT, r.w - INDENT - 56.0);
    g.text(name, rect(x, r.y, w, 20.0), NAME, ink, Align::Left);
    let below = rect(x, r.y + 20.0, w, parts::lines_h(g, text, w, SMALL, 20.0));
    parts::lines(g, text, below, SMALL, t.text_secondary);
    let high = 20.0 + below.h;
    kit::switch(g, ui, id, rect(r.x, r.y, r.w, high), name, on, can, t);
    if let Some(w) = ui.widgets.last_mut() {
        w.value = text.into();
    }
    r.y + high
}
