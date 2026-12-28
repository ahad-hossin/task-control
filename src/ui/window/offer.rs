//! The strip above the page that offers a new version, installs it at one click, and says once that it
//! is there. It is built like the one about an overload in `overload.rs`, which goes first.

use super::*;
use crate::ui::parts::{lines, lines_h, MARGIN, SMALL};
use crate::ui::settings::{in_short, in_words, Offer, AWAY, COPY, GO, LOOK, WHAT};

/// Its widgets: this, plus the number of the button among those of Settings.
const UP: u32 = WINDOW_IDS + 0x70;
const HEAD: u32 = UP + 0xD;
const WORDS: u32 = UP + 0xE;
const LOADED: u32 = UP + 0xF;
/// Height without a second line of text, as that of `overload.rs`.
const H: f32 = 60.0;
/// The same with only a title.
const SLIM: f32 = 44.0;

pub(super) const fn id(part: u32) -> u32 {
    UP + (part - LOOK)
}

/// The button with this action, if it is one of these.
fn part(action: u32) -> Option<u32> {
    [LOOK, GO, COPY, WHAT, AWAY]
        .into_iter()
        .find(|part| id(*part) == action)
}

#[derive(Default)]
pub(super) struct State {
    /// What there is to see of updates, read only when it can have changed.
    pub shown: Option<Shown>,
    /// Why the last click did nothing.
    note: String,
    copied: bool,
    /// This version has just come by an update, and this is new in it. Until it is closed.
    arrived: Option<Vec<String>>,
    /// How much of the page the strip takes, as last drawn.
    pub top: f32,
}

impl State {
    fn loads(&self) -> bool {
        matches!(self.shown, Some(Shown::Downloading(_)))
    }

    pub fn is_new(&self) -> bool {
        self.shown.as_ref().is_some_and(Shown::is_new)
    }

    fn strip(&self) -> Option<Offer> {
        let shown = self
            .shown
            .as_ref()
            .filter(|_| self.is_new() || self.loads());
        if let Some(shown) = shown {
            return in_short(shown, &self.note);
        }
        let new = self.arrived.as_ref()?;
        let mut o = Offer {
            title: tf!(
                "Task Control is now version {version}.",
                version = Version::ours()
            ),
            buttons: vec![(WHAT, t!("What is new")), (AWAY, t!("Close"))],
            ..Offer::default()
        };
        o.buttons.retain(|b| b.0 != WHAT || !new.is_empty());
        Some(o)
    }

    fn label(&self, part: u32, label: &'static str) -> &'static str {
        match part {
            COPY if self.copied => t!("Copied"),
            _ => label,
        }
    }
}

impl Window {
    /// Checks a signature, so not for every frame.
    pub(super) fn read_update(&mut self) {
        let new = update::shown(&self.shared);
        let arrived = update::arrived(&self.shared);
        if new == self.update.shown && arrived.is_none() {
            return;
        }
        self.dirty = true;
        let loaded = self.update.loads();
        self.update.shown = new;
        self.update.arrived = arrived.or(self.update.arrived.take());
        // The keyboard goes on where it was: at the button that has gone with the download, or else
        // in the page.
        let focus = self.ui.focus.and_then(part);
        if loaded && !self.update.loads() && focus == Some(AWAY) {
            self.ui.focus = Some(id(GO));
        }
        self.restore |= focus.is_some();
    }

    /// Only the progress, which comes without `WM_SETTINGS`.
    pub(super) fn read_progress(&mut self) {
        if self.update.loads() {
            self.read_update();
        }
    }

    /// A click on a button of the strip, or on that of the About card. False: it is none of these.
    pub(super) fn act_update(&mut self, action: u32) -> bool {
        let Some(part) = part(action) else {
            return false;
        };
        self.update.note.clear();
        self.update.copied = false;
        match part {
            LOOK => update::check(&self.shared),
            GO => match update::start(&self.shared) {
                Ok(()) if self.ui.focus == Some(id(GO)) => self.ui.focus = Some(id(AWAY)),
                Ok(()) => {}
                Err(why) => self.update.note = why,
            },
            COPY => {
                self.update.copied = actions::copy(update::BASE);
                if !self.update.copied {
                    self.update.note =
                        t!("It was not copied: another program is using the clipboard. Try again.")
                            .into();
                }
            }
            WHAT => {
                // shortcut: what does not fit into the window is cut off. Our own lists are short.
                let new = self.update.arrived.iter().flatten();
                let new: Vec<_> = new.map(|line| format!("\u{2022} {line}")).collect();
                self.ask_user(Dialog {
                    owner: OWN,
                    tag: 0,
                    title: t!("What is new").into(),
                    text: new.join("\n"),
                    check: None,
                    buttons: vec![(t!("Close").into(), Look::Plain)],
                });
            }
            _ if self.update.loads() => update::cancel(&self.shared),
            _ if self.update.is_new() => update::later(&self.shared),
            _ => {
                self.update.arrived = None;
                self.restore = true;
            }
        }
        self.read_update();
        true
    }

    /// Area of the page: what the strip leaves of the screen.
    pub(super) fn below_strip(&self, size: (f32, f32)) -> Rect {
        let r = content(size);
        rect(
            r.x,
            r.y + self.update.top,
            r.w,
            (r.h - self.update.top).max(0.0),
        )
    }

    /// Draws the strip at the top of the screen `r` and notes how much of it that takes.
    pub(super) fn draw_offer(&mut self, g: &mut Gfx, r: Rect, t: &Theme) {
        self.update.top = 0.0;
        // Monitor has a strip of its own then, and one is enough.
        let overload = self.page == Page::Monitor && self.shared.steady.cause().is_some();
        let Some(o) = self.update.strip().filter(|_| !overload) else {
            return;
        };
        let ui = &mut self.ui;
        let big = font(14, 600);
        let w = r.w - 2.0 * MARGIN;
        let mut room = w - 32.0;
        for (part, label) in &o.buttons {
            // It stays as wide when it says that it is copied.
            room -= kit::button_width(g, self.update.label(*part, label)) + 8.0;
        }
        let head_h = lines_h(g, &o.title, room, big, 20.0);
        let text_h = match o.text.as_str() {
            "" => 0.0,
            text => g.paragraph(text, (0.0, 0.0), room, SMALL, None).max(18.0),
        };
        let bar_h = o.part.map_or(0.0, |_| 8.0);
        let high = head_h + text_h + bar_h;
        let least = if o.text.is_empty() { SLIM } else { H };
        let row = rect(r.x + MARGIN, r.y + 8.0, w, (high + 14.0).max(least));
        let line = edge(t).unwrap_or((faded(t.accent, 0.45), 1.0));
        g.rrect(row, 8.0, Some(t.card), Some(line));

        let (x, mut y) = (row.x + 16.0, (row.y + (row.h - high) / 2.0).round());
        let at = rect(x, y, room, head_h);
        lines(g, &o.title, at, big, t.text);
        ui.add(Widget::new(HEAD, Role::Text, at, o.title.as_str()));
        y += head_h;
        if text_h > 0.0 {
            let at = rect(x, y, room, text_h);
            g.paragraph(&o.text, (x, y), room, SMALL, Some(t.text_secondary));
            ui.add(Widget::new(WORDS, Role::Text, at, o.text.as_str()));
            y += text_h;
        }
        if let Some(part) = o.part {
            draw_progress(g, ui, LOADED, rect(x, y + 4.0, room, 4.0), part, t);
        }
        let mut right = row.x + row.w - 16.0;
        let main = o.buttons.first().map(|b| b.0);
        let mut places = Vec::new();
        for (part, label) in o.buttons.iter().rev() {
            let label = self.update.label(*part, label);
            let wide = kit::button_width(g, label);
            right -= wide;
            places.push((
                *part,
                label,
                rect(right, row.y + (row.h - 28.0) / 2.0, wide, 28.0),
            ));
            right -= 8.0;
        }
        // In the order of the Tab key.
        for (part, label, at) in places.into_iter().rev() {
            let look = match Some(part) == main && [GO, COPY].contains(&part) {
                true => Look::Main,
                false => Look::Plain,
            };
            kit::button(g, ui, id(part), at, label, look, true, t);
        }
        self.update.top = row.h + 8.0;
    }
}

fn draw_progress(g: &mut Gfx, ui: &mut Ui, id: u32, bar: Rect, part: f32, t: &Theme) {
    g.rrect(bar, 2.0, Some(t.nav_pill), edge(t));
    let done = rect(bar.x, bar.y, (bar.w * part).max(4.0), bar.h);
    g.rrect(done, 2.0, Some(t.accent), None);
    ui.add(Widget {
        value: format!("{:.0} %", part * 100.0),
        ..Widget::new(id, Role::Text, bar, t!("Downloaded"))
    });
}

/// What the About card says of updates, below the version.
pub(super) struct InAbout<'a> {
    state: &'a State,
    said: String,
    part: Option<f32>,
    /// Part and label.
    button: Option<(u32, &'static str)>,
}

impl State {
    /// `None`: updates are not mentioned.
    pub fn in_about(&self, shared: &Shared) -> Option<InAbout<'_>> {
        let shown = self.shown.as_ref()?;
        let o = in_short(shown, &self.note);
        Some(InAbout {
            state: self,
            said: in_words(shared, shown, &self.note),
            part: o.as_ref().and_then(|o| o.part),
            button: o.and_then(|o| o.buttons.first().copied()),
        })
    }
}

impl InAbout<'_> {
    /// "Cancel" is not where "Update now" was, or the second click of two would stop it.
    fn beside_text(&self) -> bool {
        self.part.is_some()
    }

    fn text_w(&self, g: &mut Gfx, w: f32) -> f32 {
        match self.button.filter(|_| self.beside_text()) {
            Some((_, label)) => w - kit::button_width(g, label) - 12.0,
            None => w,
        }
    }

    /// Two lines at least, so that the card seldom changes under the pointer.
    pub fn height(&self, g: &mut Gfx, w: f32) -> f32 {
        let w = self.text_w(g, w);
        let text = g.paragraph(&self.said, (0.0, 0.0), w, font(12, 400), None);
        (text + self.part.map_or(0.0, |_| 12.0)).max(32.0) + 8.0
    }

    /// Below the line `version` of the card.
    pub fn draw(&self, g: &mut Gfx, ui: &mut Ui, version: Rect, t: &Theme) {
        let (x, y) = (version.x, version.y + version.h + 6.0);
        let w = self.text_w(g, version.w);
        let small = font(12, 400);
        let h = g.paragraph(&self.said, (x, y), w, small, Some(t.text_secondary));
        let at = rect(x, y, w, h);
        ui.add(Widget::new(UPDATE_TEXT, Role::Text, at, self.said.as_str()));
        if let Some(part) = self.part {
            draw_progress(g, ui, UPDATE_LOADED, rect(x, y + h + 6.0, w, 4.0), part, t);
        }
        let Some((part, label)) = self.button else {
            return;
        };
        let label = self.state.label(part, label);
        let wide = kit::button_width(g, label);
        let top = match self.beside_text() {
            true => y,
            false => version.y - 3.0,
        };
        let at = rect(version.x + version.w - wide, top, wide, 28.0);
        let look = match part {
            GO => Look::Main,
            _ => Look::Plain,
        };
        let can = self.state.shown != Some(Shown::Looking);
        kit::button(g, ui, CHECK, at, label, look, can, t);
        if let Some(w) = ui.widgets.last_mut() {
            w.action = id(part);
        }
    }
}
