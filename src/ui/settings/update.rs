//! A newer version of this program: the row that looks for one, and the card that offers it.

use super::{updates, Row, Settings, Shown, FIND, MORE, NOTE};
use crate::lang;
use crate::recorder::Shared;
use crate::ui::dialog::Look;
use crate::ui::gfx::{Gfx, Rect};
use crate::ui::kit::{self, edge, faded, font, rect};
use crate::ui::parts::{self, SMALL};
use crate::ui::screens::Cmd;
use crate::ui::theme::Theme;
use crate::ui::widgets::{Menu, MenuItem, Role, Ui, Widget};
use crate::ui::{actions, cost, fmt};
use crate::update::{Version, BASE};

/// What the row can be set to.
pub(super) const OFF: &str = n!("Off");
pub(super) const DAILY: &str = n!("Once a day");

// What `Row::Updates` has besides what every row has.
pub(super) const SET_OFF: u32 = MORE;
pub(super) const SET_DAILY: u32 = MORE + 1;
pub(super) const HEAD: u32 = MORE + 2;
pub(super) const WORDS: u32 = MORE + 3;
pub(super) const LOADED: u32 = MORE + 4;
pub(super) const SAID: u32 = NOTE;
/// "Check now".
pub const LOOK: u32 = MORE + 5;
/// "Update now", which does all the rest.
pub const GO: u32 = MORE + 6;
pub const COPY: u32 = MORE + 7;
pub const WHAT: u32 = MORE + 8;
/// Puts the card away, or stops the download.
pub const AWAY: u32 = MORE + 9;
pub(super) const LINES: u32 = MORE + 10;

const COPY_IT: &str = n!("Copy address");

/// A version and what can be done about it.
#[derive(Default)]
pub struct Offer {
    /// A card. Otherwise the row says it, with only the buttons below.
    pub card: bool,
    pub title: String,
    pub text: String,
    /// How much of it is here.
    pub part: Option<f32>,
    /// Part and label. The first is the main one.
    pub buttons: Vec<(u32, &'static str)>,
    /// What is new in it.
    pub new: Vec<String>,
}

impl Offer {
    pub(super) fn of(shown: &Shown) -> Option<Offer> {
        let mut o = Offer {
            card: true,
            ..Offer::default()
        };
        let look = (LOOK, t!("Check now"));
        let (news, away) = match shown {
            Shown::Ready { news, later } => {
                o.card = !later;
                o.title = tf!("Version {version} is ready", version = news.version);
                o.text = t!("Task Control restarts once, your history stays.").into();
                o.buttons = vec![(GO, t!("Update now"))];
                (news, !later)
            }
            Shown::ByHand { news, later } => {
                o.card = !later;
                o.title = tf!(
                    "Version {version} has to be installed by hand",
                    version = news.version
                );
                o.text = tf!(
                    "It cannot continue your history by itself. Get it here:\n{address}",
                    address = BASE
                );
                o.buttons = vec![(COPY, lang::get(COPY_IT))];
                (news, !later)
            }
            Shown::Failed {
                why,
                news: Some(news),
            } => {
                o.title = tf!(
                    "Version {version} was not installed",
                    version = news.version
                );
                o.text = why.clone();
                o.buttons = vec![(GO, t!("Try again"))];
                if why.contains(BASE) {
                    o.buttons.insert(0, (COPY, lang::get(COPY_IT)));
                }
                (news, true)
            }
            // A look, which the row speaks of.
            Shown::Failed { why, .. } => {
                o.card = false;
                if why.contains(BASE) {
                    o.buttons.push((COPY, lang::get(COPY_IT)));
                }
                o.buttons.push(look);
                return Some(o);
            }
            Shown::Off | Shown::Looking | Shown::NothingNew => {
                o.card = false;
                o.buttons.push(look);
                return Some(o);
            }
            Shown::NotInstalled => return None,
            Shown::Downloading(p) if p.last => {
                o.title = t!("Installing the new version").into();
                o.text = t!("Task Control closes in a moment and opens again.").into();
                return Some(o);
            }
            Shown::Downloading(p) => {
                o.title = t!("Downloading the new version").into();
                o.text = tf!(
                    "{done} of {total}",
                    done = fmt::bytes(p.done),
                    total = fmt::bytes(p.total)
                );
                o.part = Some((p.done as f32 / p.total.max(1) as f32).min(1.0));
                o.buttons = vec![(AWAY, t!("Cancel"))];
                return Some(o);
            }
        };
        if !news.new.is_empty() {
            o.buttons.push((WHAT, t!("What is new")));
            o.new.clone_from(&news.new);
        }
        o.buttons.push(match away {
            true => (AWAY, t!("Later")),
            false => look,
        });
        Some(o)
    }
}

/// What was found, or what is being done, in a sentence or two.
fn said(shared: &Shared, shown: &Shown) -> String {
    let looked = || {
        let at = updates::looked(shared);
        at.map_or(String::new(), |at| when(at, cost::unix_now()))
    };
    match shown {
        Shown::NotInstalled => t!("Install Task Control to get updates.").into(),
        Shown::Off => t!("Off. Only \"Check now\" asks GitHub.").into(),
        Shown::Looking => t!("Looking for a new version\u{2026}").into(),
        Shown::NothingNew => {
            let newest = tf!(
                "Task Control {version} is the newest.",
                version = Version::ours()
            );
            format!("{newest} {}", looked()).trim_end().to_string()
        }
        Shown::Failed { why, news: None } => why.clone(),
        _ => match Offer::of(shown) {
            Some(o) if !o.card => format!("{}. {}", o.title, o.text),
            _ => looked(),
        },
    }
}

/// For outside Settings, where only what has to be done has room. `note`: why the click on "Update
/// now" or "Copy address" did nothing.
pub fn in_short(shown: &Shown, note: &str) -> Option<Offer> {
    let mut o = Offer::of(shown)?;
    o.buttons.retain(|b| b.0 != WHAT);
    if !note.is_empty() {
        o.text = note.into();
        if let Some(go) = o.buttons.iter_mut().find(|b| b.0 == GO) {
            go.1 = t!("Try again");
        }
    }
    Some(o)
}

/// What the About card says.
pub fn in_words(shared: &Shared, shown: &Shown, note: &str) -> String {
    match (shown, in_short(shown, note)) {
        // Before the click that does it.
        (Shown::Off, _) => t!("GitHub sees your internet address, nothing else.").into(),
        (_, Some(o)) if !o.title.is_empty() => format!("{}. {}", o.title, o.text),
        _ => said(shared, shown),
    }
}

/// "Looked today, 14:02."
pub(super) fn when(at: i64, now: i64) -> String {
    let clock = fmt::axis_time(at, 86_400);
    let today = fmt::day_start(now).unwrap_or(now);
    let yesterday = fmt::day_start(today - 1).unwrap_or(today);
    if at >= today {
        tf!("Looked today, {clock}.", clock = clock)
    } else if at >= yesterday {
        tf!("Looked yesterday, {clock}.", clock = clock)
    } else {
        tf!("Looked on {date}.", date = fmt::axis_time(at, 30 * 86_400))
    }
}

impl Settings {
    /// Checks a signature, so not for every frame. True when something has changed.
    pub(super) fn read_update(&mut self) -> bool {
        let new = updates::shown(&self.shared);
        if new == self.update {
            return false;
        }
        // "Cancel" goes when the download ends.
        let loads = |s: &Option<Shown>| matches!(s, Some(Shown::Downloading(_)));
        if loads(&self.update) && !loads(&new) && self.focused == Some(Row::Updates.id(AWAY)) {
            self.focus = Some(Row::Updates.id(GO));
        }
        // "Check now" goes when there is something to click instead.
        if self.focused == Some(Row::Updates.id(LOOK)) {
            let buttons = new.as_ref().and_then(Offer::of).map(|o| o.buttons);
            let to = buttons.filter(|all| all.iter().all(|b| b.0 != LOOK));
            self.focus = to.and_then(|all| Some(Row::Updates.id(all.first()?.0)));
        }
        self.update = new;
        true
    }

    pub(super) fn offer(&self) -> Option<Offer> {
        self.update.as_ref().and_then(Offer::of)
    }

    /// The gray text of the row.
    pub(super) fn update_text(&self) -> String {
        let Some(shown) = &self.update else {
            return String::new();
        };
        let said = said(&self.shared, shown);
        if *shown == Shown::NotInstalled {
            return said;
        }
        let sees = t!("GitHub sees your internet address, nothing else.");
        match said.is_empty() {
            true => sees.into(),
            false => format!("{said}\n{sees}"),
        }
    }

    pub(super) fn act_update(&mut self, part: u32) {
        let row = Row::Updates;
        let on = updates::is_on(&self.shared);
        self.copied = false;
        match part {
            0 if self.update == Some(Shown::NotInstalled) => return self.act(Row::Start.id(0)),
            0 => {
                let item = |name, part| MenuItem::new(name, row.id(part));
                self.out.push(Cmd::Menu(Menu {
                    owner: row.id(0),
                    anchor: self.menu_at,
                    items: vec![
                        item(lang::get(OFF), SET_OFF).checked(!on),
                        item(lang::get(DAILY), SET_DAILY).checked(on),
                    ],
                }));
            }
            // Not again, which would look again.
            SET_OFF | SET_DAILY if on != (part == SET_DAILY) => {
                updates::switch(&self.shared, !on);
            }
            LOOK => updates::check(&self.shared),
            GO => match updates::start(&self.shared) {
                Ok(()) => self.focus = Some(row.id(AWAY)),
                Err(why) => self.note(row, why),
            },
            COPY => {
                self.copied = actions::copy(BASE);
                if !self.copied {
                    let why =
                        t!("It was not copied: another program is using the clipboard. Try again.");
                    self.note(row, why);
                }
            }
            WHAT => self.whats_new = !self.whats_new,
            AWAY if matches!(self.update, Some(Shown::Downloading(_))) => {
                updates::cancel(&self.shared);
            }
            AWAY => {
                updates::later(&self.shared);
                // The button goes, and on the start page all of it.
                let next = self.topic.map_or(FIND, |_| row.id(0));
                self.focus = Some(next);
            }
            _ => {}
        }
        self.read_update();
    }

    /// Draws the card from `r.y` down, or in the topic only its buttons, from `x` on. Returns where
    /// the next thing begins.
    pub(super) fn draw_offer(
        &mut self,
        g: &mut Gfx,
        ui: &mut Ui,
        (r, x): (Rect, f32),
        topic: bool,
        t: &Theme,
    ) -> f32 {
        const PAD: f32 = 14.0;
        let Some(o) = self.offer().filter(|o| o.card || topic) else {
            return r.y;
        };
        let id = |part| Row::Updates.id(part);
        let (top, x, w) = if o.card {
            let top = r.y + if topic { 6.0 } else { 0.0 };
            (top, r.x + PAD, r.w - 2.0 * PAD)
        } else {
            (r.y, x, r.x + r.w - x)
        };
        let note = self.notes.iter().find(|n| n.0 == Row::Updates);
        let note = note.map_or("", |n| &n.1);
        let bold = font(13, 500);
        let new = if self.whats_new { &o.new[..] } else { &[] };

        // Placed first, as the ground lies under it.
        let mut y = top;
        let (mut words, mut bar, mut said) = (Rect::default(), Rect::default(), Rect::default());
        if o.card {
            y += 34.0;
            words = rect(x, y, w, g.paragraph(&o.text, (x, y), w, SMALL, None));
            y += words.h + 4.0;
        }
        if o.part.is_some() {
            bar = rect(x, y + 4.0, w, 4.0);
            y += 12.0;
        }
        if !note.is_empty() {
            said = rect(x, y, w, g.paragraph(note, (x, y), w, bold, None));
            y += said.h + 4.0;
        }
        let mut buttons = Vec::new();
        let mut left = x;
        for (i, &(_, label)) in o.buttons.iter().enumerate() {
            // It stays as wide when it says that it is copied.
            let wide = kit::button_width(g, label);
            if i == 0 {
                y += 6.0;
            } else if left + wide > x + w {
                (left, y) = (x, y + 36.0);
            }
            buttons.push(rect(left, y, wide, 28.0));
            left += wide + 8.0;
        }
        if !buttons.is_empty() {
            y += 28.0 + 4.0;
        }
        let mut lines = Vec::new();
        if !new.is_empty() {
            y += 8.0;
            for line in new {
                let h = g.paragraph(line, (x + PAD, y), w - PAD, SMALL, None);
                lines.push(rect(x + PAD, y, w - PAD, h));
                y += h + 6.0;
            }
        }
        if o.card {
            y += 8.0;
            let line = edge(t).unwrap_or((faded(t.accent, 0.45), 1.0));
            let card = rect(r.x, top, r.w, y - top);
            g.rrect(card, 12.0, Some(t.card), Some(line));
            let at = rect(x, top + 11.0, w, 20.0);
            parts::lines(g, &o.title, at, font(15, 600), t.text);
            ui.add(Widget::new(id(HEAD), Role::Text, at, o.title.as_str()));
            g.paragraph(&o.text, (x, words.y), w, SMALL, Some(t.text_secondary));
            ui.add(Widget::new(id(WORDS), Role::Text, words, o.text.as_str()));
        }
        if let Some(part) = o.part {
            g.rrect(bar, 2.0, Some(t.nav_pill), edge(t));
            let done = rect(bar.x, bar.y, (bar.w * part).max(4.0), bar.h);
            g.rrect(done, 2.0, Some(t.accent), None);
            ui.add(Widget {
                value: format!("{:.0} %", part * 100.0),
                ..Widget::new(id(LOADED), Role::Text, bar, t!("Downloaded"))
            });
        }
        if !note.is_empty() {
            g.paragraph(note, (x, said.y), w, bold, Some(t.text));
            ui.add(Widget::new(id(SAID), Role::Text, said, note));
        }
        for (i, (&(part, label), at)) in o.buttons.iter().zip(buttons).enumerate() {
            let look = match i {
                0 if o.part.is_none() && part != LOOK => Look::Main,
                _ => Look::Plain,
            };
            let label = match part {
                COPY if self.copied => t!("Copied"),
                _ => label,
            };
            // It stays in its place while it looks.
            let can = part != LOOK || self.update != Some(Shown::Looking);
            kit::button(g, ui, id(part), at, label, look, can, t);
            if let Some(w) = ui.widgets.last_mut().filter(|_| part == WHAT) {
                w.expanded = Some(self.whats_new); // `add` takes it for that of a menu
            }
            self.places.push((id(part), at));
        }
        if let (Some(first), Some(last)) = (lines.first(), lines.last()) {
            for (line, at) in new.iter().zip(&lines) {
                let dot = rect(x + 2.0, at.y + 7.0, 4.0, 4.0);
                g.rrect(dot, 2.0, Some(t.text_secondary), None);
                g.paragraph(line, (at.x, at.y), at.w, SMALL, Some(t.text));
            }
            let all = rect(x, first.y, w, last.y + last.h - first.y);
            ui.add(Widget::new(id(LINES), Role::Text, all, new.join("\n")));
        }
        y + if topic { 0.0 } else { 12.0 }
    }
}
