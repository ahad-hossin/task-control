//! Side panel "Virtual memory": the page file, how full it is, and where and how large it is.
//!
//! Widget IDs and actions from `0xB000_0000`, requests with owner 11: see `screens.rs`.
//!
//! Nothing is written without a question that shows the old setting and the new one. The old one
//! goes into our settings first; if that fails, nothing is written.

use std::mem::take;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_RETURN};

use crate::lang;
use crate::recorder::{lock, Reply, Shared};
use crate::system::pagefile::{self, from_gb, gb, Drive, Kept, Set, Size, State, KEPT};
use crate::ui::dialog::Dialog;
use crate::ui::fmt;
use crate::ui::gfx::{Align, Gfx, Rect};
use crate::ui::kit::{self, edge, faded, rect, Look};
use crate::ui::parts::{self, NAME, SMALL, TEXT};
use crate::ui::screens::{Cmd, Screen, Title, TitleIcon};
use crate::ui::theme::Theme;
use crate::ui::widgets::{Event, Menu, MenuItem, Role, TextBox, Ui, Widget};

const OWNER: u8 = 11;
const IDS: u32 = (OWNER as u32) << 28;
const AUTOMATIC: u32 = IDS + 1;
const BY_HAND: u32 = IDS + 2;
const SAVE: u32 = IDS + 3;
const UNDO: u32 = IDS + 4;
const RETRY: u32 = IDS + 5;
/// What is only text.
const ABOUT: u32 = IDS + 0x10;
const DUE: u32 = IDS + 0x11;
const NOW: u32 = IDS + 0x12;
const HEAD: u32 = IDS + 0x13;
const UNKNOWN: u32 = IDS + 0x14;
const NOTE: u32 = IDS + 0x15;
const HINT: u32 = IDS + 0x20;
const FILE: u32 = IDS + 0x40;
/// 16 for each drive, by its letter.
const DRIVES: u32 = IDS + 0x1000;
const KIND: u32 = 0;
const FROM: u32 = 1;
const TO: u32 = 2;
const WRONG: u32 = 3;
const TOLD: u32 = 4;
/// The three choices of its menu.
const PICK: u32 = 8;

const WHAT: &str = n!(
    "A page file is space on a drive that Windows uses as extra memory when the real memory is full."
);
const SIZES: &str = n!("Enter both sizes in GB.");

/// In the order of the menu.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    None,
    Windows,
    Own,
}

const KINDS: [(Kind, &str, &str); 3] = [
    (Kind::None, n!("None"), n!("No page file here")),
    (
        Kind::Windows,
        n!("Windows chooses"),
        n!("Windows chooses the size"),
    ),
    (Kind::Own, n!("Own size"), n!("Own size")),
];

/// The word in the box.
fn short(kind: &(Kind, &'static str, &'static str)) -> &'static str {
    match kind.0 {
        Kind::None => t!("None", "page file"),
        _ => lang::get(kind.1),
    }
}

/// What is chosen for a drive.
struct Pick {
    letter: char,
    kind: Kind,
    from: TextBox,
    to: TextBox,
}

impl Pick {
    fn size(&self) -> Result<Option<Size>, ()> {
        Ok(match self.kind {
            Kind::None => None,
            Kind::Windows => Some(Size::Windows),
            Kind::Own => Some(Size::Own {
                min: from_gb(&self.from.text).ok_or(())?,
                max: from_gb(&self.to.text).ok_or(())?,
            }),
        })
    }

    fn id(&self) -> u32 {
        DRIVES + 16 * (self.letter as u32 - 'A' as u32)
    }
}

/// Request, what is kept of the old setting, and the answer.
type Saving = (u64, Kept, Receiver<Result<(), String>>);
type Write = fn(&[u16], &[u16]) -> Result<(), String>;

pub fn open(shared: &Arc<Shared>) -> Option<Box<dyn Screen>> {
    let mut p = PageFile::new(shared);
    p.look();
    Some(Box::new(p))
}

struct PageFile {
    shared: Arc<Shared>,
    state: Option<Result<State, String>>,
    looking: Option<(u64, Receiver<Result<State, String>>)>,
    /// `None`: what is set is not known here, and nothing is chosen yet.
    automatic: Option<bool>,
    picks: Vec<Pick>,
    /// The choices are those of the user and stay when everything is read again.
    touched: bool,
    /// What is written once the question is answered with yes.
    asked: Option<Vec<u16>>,
    saving: Option<Saving>,
    write: Write,
    note: Option<String>,
    focus: Option<u32>,
    menu: Option<u32>,
    height: f32,
    commands: Vec<Cmd>,
}

impl PageFile {
    fn new(shared: &Arc<Shared>) -> PageFile {
        PageFile {
            shared: shared.clone(),
            state: None,
            looking: None,
            automatic: None,
            picks: Vec::new(),
            touched: false,
            asked: None,
            saving: None,
            write: pagefile::change,
            note: None,
            focus: None,
            menu: None,
            height: 0.0,
            commands: Vec::new(),
        }
    }

    fn look(&mut self) {
        let (id, (tx, rx)) = (Shared::new_id(OWNER), channel());
        self.shared.work(id, move || {
            let _ = tx.send(pagefile::look());
            Reply::Done
        });
        self.looking = Some((id, rx));
    }

    fn known(&self) -> Option<&State> {
        self.state.as_ref()?.as_ref().ok()
    }

    fn kept(&self) -> Option<Kept> {
        Kept::parse(lock(&self.shared.settings).get(KEPT)?)
    }

    fn take_state(&mut self, state: Result<State, String>) {
        if let Ok(s) = &state {
            if !self.touched {
                self.automatic = match s.set {
                    Set::Automatic => Some(true),
                    Set::Own(_) => Some(false),
                    Set::Other(_) => None,
                };
                self.picks = picks(s);
            }
        }
        self.state = Some(state);
    }

    /// What is chosen. `None`: nothing yet, or a size is missing.
    fn wanted(&self) -> Option<Set> {
        if self.automatic? {
            return Some(Set::Automatic);
        }
        let mut own = Vec::new();
        for p in &self.picks {
            own.extend(p.size().ok()?.map(|size| (p.letter, size)));
        }
        Some(Set::Own(own))
    }

    /// What is wrong with the choice for a drive.
    fn wrong(&self, p: &Pick) -> Option<String> {
        match p.size() {
            Err(()) => Some(lang::get(SIZES).into()),
            Ok(None) => None,
            Ok(Some(size)) => self.known()?.check(p.letter, size).err(),
        }
    }

    /// What "Save" would write, if there is anything to save and nothing is wrong.
    fn ready(&self) -> Option<Set> {
        let state = self.known()?;
        let set = self.wanted().filter(|s| *s != state.set)?;
        (self.saving.is_none() && state.check_all(&set).is_ok()).then_some(set)
    }

    /// The question before anything is written.
    fn ask(&mut self, new: Vec<u16>, title: &str, yes: &str) {
        let Some(state) = self.known() else { return };
        let (old, set) = (state.set.words().join("\n"), Set::parse(&new));
        let dialog = Dialog {
            owner: OWNER,
            tag: 0,
            title: title.into(),
            text: tf!(
                "Set now\n{old}\tAfter a restart\n{new}",
                old = old,
                new = set.words().join("\n")
            ),
            check: None,
            buttons: vec![(t!("Cancel").into(), Look::Plain), (yes.into(), Look::Main)],
        };
        self.asked = Some(new);
        self.commands.push(Cmd::Ask(dialog));
    }

    fn save(&mut self) {
        if let Some(new) = self.ready().and_then(|s| s.raw()) {
            self.note = None;
            self.ask(new, t!("Change the virtual memory?"), t!("Save"));
        }
    }

    fn undo(&mut self) {
        let kept = self
            .known()
            .and_then(|s| self.kept().filter(|k| k.can_undo(s)));
        if let Some(kept) = kept.filter(|_| self.saving.is_none()) {
            self.note = None;
            self.ask(
                kept.before,
                t!("Go back to the setting before?"),
                t!("Go back"),
            );
        }
    }

    /// Keeps the old value, and only then writes the new one.
    fn store(&mut self, new: Vec<u16>) {
        let Some(state) = self.known() else { return };
        let old = state.raw.clone();
        let kept = Kept::new(self.kept().as_ref(), state, &new);
        let (write, keep, (tx, rx)) = (self.write, kept.text(), channel());
        let id = self.shared.ask_db(
            OWNER,
            Box::new(move |db| {
                let last = db.get_setting(KEPT)?.unwrap_or_default();
                db.set_setting(KEPT, &keep)?;
                let done = write(&old, &new);
                if done.is_err() {
                    db.set_setting(KEPT, &last)?;
                }
                let _ = tx.send(done);
                Ok(Reply::Done)
            }),
        );
        match id {
            Some(id) => self.saving = Some((id, kept, rx)),
            None => self.note = Some(lang::get(NOT_KEPT).into()),
        }
    }

    fn pick_at(&mut self, id: u32) -> Option<(&mut Pick, u32)> {
        let at = id.checked_sub(DRIVES)?;
        let pick = self
            .picks
            .iter_mut()
            .find(|p| (p.id() - DRIVES) / 16 == at / 16);
        Some((pick?, at % 16))
    }

    /// The box with the focus.
    fn text(&mut self) -> Option<&mut TextBox> {
        let (pick, part) = self.pick_at(self.focus?)?;
        match part {
            FROM => Some(&mut pick.from),
            TO => Some(&mut pick.to),
            _ => None,
        }
    }

    fn act(&mut self, a: u32) -> bool {
        match a {
            RETRY => {
                self.state = None;
                self.look();
            }
            AUTOMATIC | BY_HAND => {
                (self.automatic, self.touched) = (Some(a == AUTOMATIC), true);
                self.note = None;
            }
            SAVE => self.save(),
            UNDO => self.undo(),
            _ => {
                let Some((pick, part)) = self.pick_at(a) else {
                    return false;
                };
                match KINDS.get(part.wrapping_sub(PICK) as usize) {
                    Some(kind) => {
                        pick.kind = kind.0;
                        (self.touched, self.note) = (true, None);
                    }
                    None if part == KIND => self.menu = Some(a),
                    None => return false,
                }
            }
        }
        true
    }
}

const NOT_KEPT: &str = n!(
    "The old setting could not be kept, so nothing was changed. The history file of Task Control \
     cannot be written now."
);

/// The choices as they are set, for every drive that is there or set.
fn picks(s: &State) -> Vec<Pick> {
    let set = match &s.set {
        Set::Own(all) => all.clone(),
        // By hand begins with what Windows does now.
        _ => {
            let used = s.files.iter().flatten().filter_map(|f| f.drive());
            used.map(|d| (d, Size::Windows)).collect()
        }
    };
    let mut letters: Vec<char> = s.drives.iter().map(|d| d.letter).collect();
    letters.extend(set.iter().map(|s| s.0));
    letters.sort();
    letters.dedup();
    let one = |letter: char| {
        let size = set.iter().find(|s| s.0 == letter).map(|s| s.1);
        let kind = match size {
            None => Kind::None,
            Some(Size::Windows) => Kind::Windows,
            Some(Size::Own { .. }) => Kind::Own,
        };
        let (min, max) = match size {
            Some(Size::Own { min, max }) => (min, max),
            // Something that fits, to begin with: up to 4 GB, and up to as much as the memory.
            _ => {
                let room = s.room(letter).unwrap_or(0).min(s.most());
                let whole = |mb: u64| if mb >= 1024 { mb / 1024 * 1024 } else { mb };
                (whole(room.min(4096)), whole(room.min(s.memory.max(4096))))
            }
        };
        Pick {
            letter,
            kind,
            from: TextBox::numbers(gb(min)),
            to: TextBox::numbers(gb(max)),
        }
    };
    letters.into_iter().map(one).collect()
}

/// "SSD, 15 GB free", or why it cannot be used.
fn about(d: Option<&Drive>) -> String {
    let Some(d) = d else {
        return t!("This drive is not there now.").into();
    };
    if let Some(why) = &d.refused {
        return why.clone();
    }
    let kind = d.ssd.map(|ssd| if ssd { "SSD" } else { t!("Hard disk") });
    let free = d.free.map(|f| tf!("{size} free", size = fmt::bytes(f)));
    let all: Vec<String> = kind.map(String::from).into_iter().chain(free).collect();
    all.join(", ")
}

fn name(letter: char, d: Option<&Drive>) -> String {
    let label = d.map_or("", |d| &d.label);
    format!("{letter}: {label}").trim_end().into()
}

/// Draws a paragraph with its widget and returns its height.
fn say(g: &mut Gfx, ui: &mut Ui, id: u32, at: Rect, text: &str, strong: bool, t: &Theme) -> f32 {
    let ink = if strong { t.text } else { t.text_secondary };
    let h = g.paragraph(text, (at.x, at.y), at.w, SMALL, Some(ink));
    ui.add(Widget::new(id, Role::Text, rect(at.x, at.y, at.w, h), text));
    h
}

/// One of two choices: a circle, its name, and a line on what it means. Returns its height.
fn radio(
    g: &mut Gfx,
    ui: &mut Ui,
    (id, x, y, w): (u32, f32, f32, f32),
    (label, mark, text): (&str, &str, &str),
    on: bool,
    t: &Theme,
) -> f32 {
    let text_h = g.paragraph(text, (0.0, 0.0), w - 28.0, SMALL, None);
    let r = rect(x, y, w, 28.0 + text_h + 8.0);
    parts::ground(g, ui, id, r, false, t);
    let at = rect(x + 0.75, y + 5.75, 16.5, 16.5);
    if on {
        g.rrect(at, 8.25, Some(t.accent), None);
        g.rrect(
            rect(x + 5.5, y + 10.5, 7.0, 7.0),
            3.5,
            Some(t.on_accent),
            None,
        );
    } else {
        g.rrect(at, 8.25, None, Some((t.text_secondary, 1.5)));
    }
    let label_w = g.text_width(label, NAME).ceil() + 1.0;
    let at = rect(x + 28.0, y, label_w, 28.0);
    g.text(label, at, NAME, t.text, Align::Left);
    if !mark.is_empty() {
        parts::mark(g, (at.x + label_w + 8.0, y + 14.0), mark, t);
    }
    let at = (x + 28.0, y + 28.0);
    g.paragraph(text, at, w - 28.0, SMALL, Some(t.text_secondary));
    let said = [mark, text].into_iter().filter(|s| !s.is_empty());
    ui.add(Widget {
        action: id,
        selected: on,
        value: said.collect::<Vec<_>>().join(". "),
        ..Widget::new(id, Role::Switch, parts::row(r), label)
    });
    r.h
}

impl PageFile {
    fn draw_due(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, s: &State, t: &Theme) -> f32 {
        let ours = self.kept().is_some_and(|k| k.due(s));
        let (title, text) = match () {
            _ if ours => (
                t!("Counts after a restart"),
                t!("Choose Restart in the Start menu. Shut down may not be enough."),
            ),
            _ if s.temporary => (
                t!("Windows uses a temporary page file"),
                t!("It could not make the one that is set. Choose another drive or size."),
            ),
            _ if s.differs() => (
                t!("What is set is not in use yet"),
                t!("It counts after a restart. If you see this after one, Windows could not make the page file."),
            ),
            _ => return 0.0,
        };
        let w = r.w - 56.0;
        let text_h = g.paragraph(text, (0.0, 0.0), w, SMALL, None);
        let button = if ours { 40.0 } else { 0.0 };
        let card = rect(r.x, r.y, r.w, 12.0 + 20.0 + text_h + button + 12.0);
        g.rrect(card, 8.0, Some(t.unsigned), edge(t));
        let icon = if ours { "restart" } else { "danger_triangle" };
        g.icon(
            icon,
            rect(r.x + 12.0, r.y + 12.0, 20.0, 20.0),
            t.on_unsigned,
        );
        let x = r.x + 44.0;
        let at = rect(x, r.y + 12.0, w, 20.0);
        g.text(title, at, NAME, t.on_unsigned, Align::Left);
        g.paragraph(text, (x, r.y + 32.0), w, SMALL, Some(t.on_unsigned));
        let at = rect(r.x, r.y, r.w, 32.0 + text_h);
        ui.add(Widget::new(DUE, Role::Text, at, format!("{title}. {text}")));
        if ours {
            let text = t!("As it was before");
            let at = rect(
                x,
                r.y + 32.0 + text_h + 12.0,
                kit::button_width(g, text),
                28.0,
            );
            let free = self.saving.is_none();
            kit::button(g, ui, UNDO, at, text, Look::Plain, free, t);
        }
        card.h + 20.0
    }

    fn draw_now(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, s: &State, t: &Theme) -> f32 {
        let (x, w, mut y) = (r.x, r.w, r.y);
        kit::heading(g, ui, NOW, rect(x, y, w, 20.0), t!("In use now"), t);
        y += 28.0;
        let none = match &s.files {
            None => t!("Windows does not say what is in use."),
            Some(files) if files.is_empty() => t!("No page file."),
            _ => "",
        };
        if !none.is_empty() {
            y += say(g, ui, FILE, rect(x, y, w, 0.0), none, true, t) + 12.0;
        }
        for (i, f) in s.files.iter().flatten().enumerate() {
            let place = match f.drive() {
                Some(d) => name(d, s.drive(d)),
                None => f.path.clone(),
            };
            let value = tf!(
                "{used} of {size}",
                used = fmt::bytes(f.used),
                size = fmt::bytes(f.size)
            );
            let value_w = g.text_width(&value, TEXT).ceil() + 1.0;
            let at = rect(x, y, w - value_w - 12.0, 20.0);
            g.text(&place, at, NAME, t.text, Align::Left);
            let at = rect(x + w - value_w, y, value_w, 20.0);
            g.text(&value, at, TEXT, t.text, Align::Right);
            let bar = rect(x, y + 26.0, w, 4.0);
            g.rrect(bar, 2.0, Some(faded(t.text, 0.10)), edge(t));
            let part = f.used as f32 / f.size.max(1) as f32;
            if f.used > 0 {
                let full = rect(bar.x, bar.y, (w * part.min(1.0)).max(4.0), 4.0);
                g.rrect(full, 2.0, Some(t.accent), None);
            }
            let peak = tf!(
                "At most {size} since Windows started",
                size = fmt::bytes(f.peak)
            );
            let at = rect(x, y + 34.0, w, 18.0);
            g.text(&peak, at, SMALL, t.text_secondary, Align::Left);
            let said = format!("{place}: {value}. {peak}");
            let all = rect(x, y, w, 52.0);
            ui.add(Widget::new(FILE + i as u32, Role::Text, all, said));
            y += 64.0;
        }
        y + 8.0 - r.y
    }

    fn draw_drive(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, p: &Pick, s: &State, t: &Theme) -> f32 {
        let drive = s.drive(p.letter);
        let (title, more) = (name(p.letter, drive), about(drive));
        let usable = drive.is_some_and(|d| d.refused.is_none());
        // One that is set can be taken away, also when it could not be set.
        let set = matches!(&s.set, Set::Own(all) if all.iter().any(|a| a.0 == p.letter));
        let choice = usable || set;
        let id = p.id();
        let widths = KINDS.iter().map(|k| kit::choice_width(g, short(k)));
        let most = widths.fold(0.0, f32::max);
        let w = if choice { r.w - most - 12.0 } else { r.w };
        let ink = if choice { t.text } else { t.text_secondary };
        g.text(&title, rect(r.x, r.y, w, 20.0), NAME, ink, Align::Left);
        let more_h = g.paragraph(&more, (r.x, r.y + 20.0), w, SMALL, Some(t.text_secondary));
        let said = format!("{title}. {more}");
        let at = rect(r.x, r.y, w, 20.0 + more_h);
        ui.add(Widget::new(id + TOLD, Role::Text, at, said));
        let mut y = r.y + 20.0 + more_h;
        if choice {
            let label = short(&KINDS[p.kind as usize]);
            let at = rect(r.x + r.w - most, r.y + 4.0, most, 28.0);
            let said = tf!(
                "Page file on {drive}: {label}",
                drive = p.letter,
                label = label
            );
            kit::choice(g, ui, id + KIND, at, label, said, t);
        }
        if choice && p.kind == Kind::Own {
            y += 8.0;
            let mut x = r.x;
            let parts = [
                (t!("From"), FROM, &p.from),
                (t!("to", "size range"), TO, &p.to),
            ];
            for (word, part, text) in parts {
                let word_w = g.text_width(word, SMALL).ceil() + 9.0;
                let at = rect(x, y, word_w, 32.0);
                g.text(word, at, SMALL, t.text_secondary, Align::Left);
                x += word_w;
                let at = rect(x, y, 80.0, 32.0);
                let focused = ui.focus == Some(id + part);
                let line = match focused && !ui.keyboard {
                    true => (t.focus, 1.0),
                    false => edge(t).unwrap_or((faded(t.text, 0.25), 1.0)),
                };
                g.rrect(at, 8.0, Some(t.search), Some(line));
                let inner = rect(at.x + 10.0, at.y, at.w - 18.0, at.h);
                text.draw(g, inner, "GB", focused, t);
                let said = match part == FROM {
                    true => tf!("Smallest size on {drive}: in GB", drive = p.letter),
                    false => tf!("Largest size on {drive}: in GB", drive = p.letter),
                };
                ui.add(Widget {
                    value: text.text.clone(),
                    ..Widget::new(id + part, Role::Edit, at, said)
                });
                x += 88.0;
            }
            g.text(
                "GB",
                rect(x, y, 40.0, 32.0),
                SMALL,
                t.text_secondary,
                Align::Left,
            );
            y += 32.0;
        }
        if let Some(why) = self.wrong(p).filter(|_| choice) {
            let icon = rect(r.x, y + 9.0, 16.0, 16.0);
            g.icon("danger_triangle", icon, t.text);
            let at = rect(r.x + 24.0, y + 8.0, r.w - 24.0, 0.0);
            y += 8.0 + say(g, ui, id + WRONG, at, &why, true, t);
        }
        y + 16.0 - r.y
    }
}

impl Screen for PageFile {
    fn draw(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        let (x, w) = (r.x, r.w);
        let mut y = r.y + 16.0;
        y += say(g, ui, ABOUT, rect(x, y, w, 0.0), lang::get(WHAT), false, t) + 20.0;
        let s = match &self.state {
            Some(Ok(s)) => s,
            other => {
                let (text, button) = match other {
                    Some(Err(why)) => (
                        (t!("This cannot be read now"), why.as_str()),
                        Some((RETRY, t!("Try again"))),
                    ),
                    _ => ((t!("Reading\u{2026}"), ""), None),
                };
                parts::say(g, ui, UNKNOWN, rect(x, y, w, 200.0), text, button, t);
                self.height = y + 200.0 - r.y;
                return;
            }
        };
        y += self.draw_due(g, ui, rect(x, y, w, 0.0), s, t);
        y += self.draw_now(g, ui, rect(x, y, w, 0.0), s, t);

        kit::heading(g, ui, HEAD, rect(x, y, w, 20.0), t!("Drive and size"), t);
        y += 28.0;
        if let Set::Other(_) = s.set {
            let text = tf!(
                "Task Control does not know this setting and leaves it alone until you choose something else:\n{words}",
                words = s.set.words().join("\n")
            );
            y += say(g, ui, UNKNOWN, rect(x, y, w, 0.0), &text, true, t) + 12.0;
        }
        let (own, auto) = (self.automatic == Some(false), self.automatic == Some(true));
        let words = (
            t!("Windows decides"),
            t!("Recommended"),
            t!("It chooses the drive and lets the page file grow when it has to."),
        );
        y += radio(g, ui, (AUTOMATIC, x, y, w), words, auto, t) + 4.0;
        let words = (
            t!("By hand"),
            "",
            t!("You choose the drives and the sizes."),
        );
        y += radio(g, ui, (BY_HAND, x, y, w), words, own, t) + 12.0;
        if own {
            for p in &self.picks {
                let at = rect(x + 28.0, y, w - 28.0, 0.0);
                y += self.draw_drive(g, ui, at, p, s, t);
            }
        }

        let hints = self.wanted().map_or(Vec::new(), |set| s.hints(&set));
        for (i, hint) in hints.iter().enumerate() {
            g.icon(
                "info_circle",
                rect(x, y + 1.0, 16.0, 16.0),
                t.text_secondary,
            );
            let at = rect(x + 28.0, y, w - 28.0, 0.0);
            y += say(g, ui, HINT + i as u32, at, hint, false, t) + 12.0;
        }

        y += 8.0;
        let text = if self.saving.is_some() {
            t!("Saving\u{2026}")
        } else {
            t!("Save")
        };
        let save_w = kit::button_width(g, text).max(88.0);
        let ready = self.ready().is_some();
        let at = rect(x, y, save_w, 32.0);
        kit::button(g, ui, SAVE, at, text, Look::Main, ready, t);
        if self.kept().is_some_and(|k| k.can_undo(s) && !k.due(s)) {
            let text = t!("As it was before");
            let at = rect(x + save_w + 8.0, y, kit::button_width(g, text), 32.0);
            let free = self.saving.is_none();
            kit::button(g, ui, UNDO, at, text, Look::Plain, free, t);
        }
        y += 32.0;
        if let Some(note) = &self.note {
            y += 12.0 + say(g, ui, NOTE, rect(x, y + 12.0, w, 0.0), note, true, t);
        }
        self.height = y + 24.0 - r.y;

        let menu = self.menu.take();
        let pick = menu.and_then(|id| self.picks.iter().find(|p| p.id() + KIND == id));
        if let Some(pick) = pick {
            let owner = pick.id() + KIND;
            let Some(anchor) = ui.get(owner).map(|w| w.rect) else {
                return;
            };
            let item = |(i, k): (usize, &(Kind, &'static str, &'static str))| {
                MenuItem::new(lang::get(k.2), pick.id() + PICK + i as u32).checked(k.0 == pick.kind)
            };
            // A drive that is gone or refused can only be left out.
            let usable = s.drive(pick.letter).is_some_and(|d| d.refused.is_none());
            let all = if usable { 3 } else { 1 };
            ui.open_menu(Menu {
                owner,
                anchor,
                items: KINDS.iter().take(all).enumerate().map(item).collect(),
            });
        }
    }

    fn on_event(&mut self, ev: &Event) -> bool {
        match *ev {
            Event::Focus(id) => {
                self.focus = id;
                false
            }
            Event::Action(a) => self.act(a),
            Event::Answer { button, .. } => {
                let new = self.asked.take();
                if let Some(new) = new.filter(|_| button == 1) {
                    self.store(new);
                }
                true
            }
            Event::Tick => {
                let files = lock(&self.shared.live).details.page_files.clone();
                match &mut self.state {
                    Some(Ok(s)) if files.is_some() && s.files != files => s.files = files,
                    _ => return false,
                }
                true
            }
            Event::Key { vk, .. } if VIRTUAL_KEY(vk) == VK_RETURN && self.text().is_some() => {
                self.save();
                true
            }
            Event::Key { .. } | Event::Char(_) => {
                let Some(text) = self.text() else {
                    return false;
                };
                let before = text.text.clone();
                let used = text.on_event(ev);
                if text.text != before {
                    (self.touched, self.note) = (true, None);
                }
                used
            }
            _ => false,
        }
    }

    fn on_reply(&mut self, id: u64, _: Reply) -> bool {
        if let Some((_, rx)) = self.looking.take_if(|l| l.0 == id) {
            let state = rx.try_recv();
            self.take_state(state.unwrap_or_else(|_| Err(t!("Windows did not answer.").into())));
            return true;
        }
        if let Some((_, kept, rx)) = self.saving.take_if(|s| s.0 == id) {
            match rx.try_recv() {
                Ok(Ok(())) => {
                    lock(&self.shared.settings).insert(KEPT.into(), kept.text());
                    self.touched = false;
                    if let Some(Ok(s)) = &mut self.state {
                        (s.set, s.raw) = (Set::parse(&kept.after), kept.after);
                    }
                }
                Ok(Err(why)) => self.note = Some(why),
                Err(_) => self.note = Some(lang::get(NOT_KEPT).into()),
            }
            self.look();
            return true;
        }
        false
    }

    fn commands(&mut self) -> Vec<Cmd> {
        take(&mut self.commands)
    }

    fn title(&self) -> Title {
        Title {
            icon: TitleIcon::Icon("ssd_round"),
            text: t!("Virtual memory").into(),
        }
    }

    fn height(&self) -> f32 {
        self.height
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::sync::mpsc::Receiver;

    use super::*;
    use crate::db::{self, Db};
    use crate::recorder::WriterMsg;
    use crate::system::pagefile::tests::{raw, state};
    use crate::ui::gallery::{desk, frame, themes, DEFAULT, SMALLEST};
    use crate::ui::monitor::tests::contrast;
    use crate::ui::screens::Page;

    const NOW: &str = r"h:\pagefile.sys 5120 61440";

    thread_local! {
        static WRITTEN: RefCell<Vec<(Vec<u16>, Vec<u16>)>> = const { RefCell::new(Vec::new()) };
    }

    fn note(old: &[u16], new: &[u16]) -> Result<(), String> {
        WRITTEN.with_borrow_mut(|w| w.push((old.to_vec(), new.to_vec())));
        Ok(())
    }

    /// Like the PC of the user.
    fn pc(lines: &str) -> State {
        let mut s = state(lines, &[('H', 5120)]);
        s.files.as_mut().unwrap()[0].used = 141 << 20;
        s.files.as_mut().unwrap()[0].peak = 160 << 20;
        s.drives[1].label = "Films".into();
        s.drives[2].label = "980 1tb".into();
        (s.drives[2].ssd, s.drives[2].free) = (Some(true), Some(546 << 30));
        s
    }

    fn panel(shared: &Arc<Shared>, state: State) -> PageFile {
        let mut p = PageFile::new(shared);
        p.write = note;
        p.take_state(Ok(state));
        p
    }

    fn act(p: &mut PageFile, a: u32) {
        assert!(p.on_event(&Event::Action(a)));
    }

    fn id(letter: char) -> u32 {
        DRIVES + 16 * (letter as u32 - 'A' as u32)
    }

    fn question(p: &mut PageFile) -> Option<Dialog> {
        p.commands().into_iter().find_map(|c| match c {
            Cmd::Ask(d) => Some(d),
            _ => None,
        })
    }

    fn answer(p: &mut PageFile, button: u8) {
        p.on_event(&Event::Answer {
            tag: 0,
            button,
            checked: false,
        });
    }

    fn run(p: &mut PageFile, rx: &Receiver<WriterMsg>, db: &mut Db) {
        let Ok(WriterMsg::Db(job, id)) = rx.try_recv() else {
            panic!("nothing was asked");
        };
        let reply = job(db).unwrap_or(Reply::Failed);
        assert!(p.on_reply(id, reply));
        // This looked at the real PC, only to read.
        p.looking = None;
    }

    #[test]
    fn saves_only_after_a_yes_and_goes_back() {
        let dir = std::env::temp_dir().join(format!("taskcontrol-page-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut db = db::open(&dir).unwrap().0.unwrap();
        let shared = Shared::new(None);
        let (tx, rx) = channel();
        let _ = shared.writer.set(tx);
        let mut p = panel(&shared, pc(NOW));
        assert!(p.ready().is_none(), "nothing is changed yet");
        act(&mut p, SAVE);
        assert!(question(&mut p).is_none());

        act(&mut p, AUTOMATIC);
        act(&mut p, SAVE);
        let text = question(&mut p).unwrap().text;
        assert_eq!(
            text,
            "Set now\nH: 5 to 60 GB\tAfter a restart\nWindows decides"
        );
        answer(&mut p, 0);
        assert!(rx.try_recv().is_err() && p.saving.is_none());
        act(&mut p, SAVE);
        answer(&mut p, 1);
        assert!(p.ready().is_none(), "saved twice");
        run(&mut p, &rx, &mut db);
        let auto = raw(r"?:\pagefile.sys");
        WRITTEN.with_borrow(|w| assert_eq!(*w, [(raw(NOW), auto.clone())]));
        let kept = p.kept().unwrap();
        assert_eq!(db.get_setting(KEPT).unwrap(), Some(kept.text()));
        assert!(kept.due(p.known().unwrap()));

        // Back to what it was: nothing is left to do.
        p.commands();
        act(&mut p, UNDO);
        assert!(question(&mut p).unwrap().text.ends_with("H: 5 to 60 GB"));
        answer(&mut p, 1);
        run(&mut p, &rx, &mut db);
        WRITTEN.with_borrow(|w| assert_eq!(w[1], (auto, raw(NOW))));
        assert!(!p.kept().unwrap().due(p.known().unwrap()));

        // What Windows refuses leaves the kept value as it was, and the choice too.
        let before = db.get_setting(KEPT).unwrap();
        p.write = |_, _| Err("Refused.".into());
        act(&mut p, AUTOMATIC);
        act(&mut p, SAVE);
        answer(&mut p, 1);
        run(&mut p, &rx, &mut db);
        assert_eq!(p.note.as_deref(), Some("Refused."));
        assert_eq!(db.get_setting(KEPT).unwrap(), before);
        assert_eq!(p.wanted(), Some(Set::Automatic));

        // The old value cannot be kept: the job never ran.
        act(&mut p, SAVE);
        answer(&mut p, 1);
        let Ok(WriterMsg::Db(job, id)) = rx.try_recv() else {
            panic!("nothing was asked");
        };
        drop(job);
        assert!(p.on_reply(id, Reply::Failed));
        assert_eq!(p.note.as_deref(), Some(NOT_KEPT));
        WRITTEN.with_borrow(|w| assert_eq!(w.len(), 2));
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sizes_are_typed_and_checked() {
        let mut p = panel(&Shared::new(None), pc(NOW));
        let set = |p: &PageFile| p.ready().and_then(|s| s.raw());
        act(&mut p, id('H') + PICK);
        assert_eq!(set(&p), Some(Vec::new()), "no page file at all");
        act(&mut p, id('C') + PICK + 1);
        assert_eq!(set(&p), Some(raw(r"c:\pagefile.sys 0 0")));
        act(&mut p, id('C') + PICK + 2);
        p.on_event(&Event::Focus(Some(id('C') + TO)));
        for text in ["0,5", "14.5", "", "."] {
            p.text().unwrap().clear();
            text.chars().for_each(|c| _ = p.on_event(&Event::Char(c)));
            let pick = p.picks.iter().find(|p| p.letter == 'C').unwrap();
            assert!(p.wrong(pick).is_some() && set(&p).is_none(), "{text}");
        }
        p.text().unwrap().clear();
        "8,5".chars().for_each(|c| _ = p.on_event(&Event::Char(c)));
        assert_eq!(set(&p), Some(raw(r"c:\pagefile.sys 4096 8704")));
        let enter = Event::Key {
            vk: VK_RETURN.0,
            ctrl: false,
            shift: false,
        };
        assert!(p.on_event(&enter) && question(&mut p).is_some());
    }

    #[test]
    fn an_unknown_setting_waits_for_a_choice() {
        let mut p = panel(&Shared::new(None), pc(r"d:\old\swap.sys 1 2"));
        assert_eq!((p.automatic, p.ready()), (None, None));
        act(&mut p, BY_HAND);
        // It begins with what is in use.
        assert_eq!(p.ready(), Some(Set::Own(vec![('H', Size::Windows)])));
        act(&mut p, SAVE);
        assert!(question(&mut p)
            .unwrap()
            .text
            .contains(r"d:\old\swap.sys 1 2"));
    }

    #[test]
    fn everything_is_named_and_has_its_own_place() {
        let shared = Shared::new(None);
        let [(_, t), _] = themes();
        let mut gone = pc("c:\\pagefile.sys 1 2\0x:\\pagefile.sys 0 0");
        gone.drives[1].refused = Some("Not possible: it can be unplugged.".into());
        gone.files = None;
        for s in [pc(NOW), pc(""), pc(r"d:\old\swap.sys 1 2"), gone] {
            for hand in [false, true] {
                let mut p = panel(&shared, s.clone());
                if hand {
                    act(&mut p, BY_HAND);
                }
                let mut g = Gfx::offscreen(400, 1400, 96.0).expect("gfx");
                let mut ui = Ui::default();
                let r = rect(16.0, 60.0, 368.0, 1300.0);
                g.begin(t.panel);
                p.draw(&mut g, &mut ui, r, &t);
                assert!(!g.end(), "lost target");
                assert!(ui
                    .get(SAVE)
                    .is_some_and(|w| w.rect.y + w.rect.h <= r.y + p.height()));
                for (i, a) in ui.widgets.iter().enumerate() {
                    assert!(!a.name.is_empty() && crate::ui::screens::owner(a.id) == Some(OWNER));
                    assert!(!a.focusable() || a.rect.h >= 28.0, "{a:?}");
                    for b in &ui.widgets[i + 1..] {
                        assert_ne!(a.id, b.id);
                        let (a, b) = (a.rect, b.rect);
                        let apart = a.x + a.w <= b.x + 0.01
                            || b.x + b.w <= a.x + 0.01
                            || a.y + a.h <= b.y + 0.01
                            || b.y + b.h <= a.y + 0.01;
                        assert!(apart, "{a:?} over {b:?}");
                    }
                }
            }
        }
        // One that is gone can still be taken away.
        let mut p = panel(&shared, pc("c:\\pagefile.sys 1 2\0x:\\pagefile.sys 0 0"));
        act(&mut p, id('X') + PICK);
        assert!(p.ready().is_some());
    }

    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn pagefile_visual() {
        let kept = |s: &State, before: &str| {
            let old = State {
                raw: raw(before),
                ..s.clone()
            };
            Kept::new(None, &old, &s.raw).text()
        };
        let mut all = themes().to_vec();
        all.push(("contrast", contrast()));
        for (theme, t) in all {
            let shared = desk(true);
            let mut page = crate::ui::monitor::Monitor::new(shared.clone());
            crate::ui::monitor::tests::open(&mut page, crate::model::Measure::Mem);
            let mut shot = |name: &str, p: PageFile, size, zoom| {
                let mut p: Box<dyn Screen> = Box::new(p);
                let name = format!("pagefile-{name}-{theme}");
                frame(
                    &name,
                    Page::Monitor,
                    &mut page,
                    Some(&mut p),
                    size,
                    zoom,
                    &t,
                );
            };
            shot("now", panel(&shared, pc(NOW)), DEFAULT, 100);
            shot("now-small", panel(&shared, pc(NOW)), SMALLEST, 150);
            // As far down as it can be scrolled there.
            shot(
                "now-tall",
                panel(&shared, pc(NOW)),
                (SMALLEST.0, 1100.0),
                100,
            );
            let mut p = panel(&shared, pc(NOW));
            p.act(id('C') + KIND);
            shot("menu", p, DEFAULT, 100);
            shot("loading", PageFile::new(&shared), DEFAULT, 100);
            let mut p = PageFile::new(&shared);
            p.take_state(Err("Windows did not answer: Access is denied.".into()));
            shot("failed", p, DEFAULT, 100);

            let s = pc(r"?:\pagefile.sys");
            lock(&shared.settings).insert(KEPT.into(), kept(&s, NOW));
            shot("due", panel(&shared, s.clone()), DEFAULT, 100);
            shot("due-small", panel(&shared, s), SMALLEST, 150);
            lock(&shared.settings).clear();

            let mut s = pc(r"d:\old folder\swap.sys 16 32");
            s.files = Some(Vec::new());
            shot("unknown", panel(&shared, s), DEFAULT, 100);

            let mut s = pc("c:\\pagefile.sys 1024 8192\0d:\\pagefile.sys 0 0");
            s.temporary = true;
            s.drives[2].label = "A label as long as Windows allows".into();
            s.drives[2].refused = Some("Not possible: it can be unplugged.".into());
            let mut p = panel(&shared, s);
            p.picks[0].to = TextBox::numbers("40");
            p.note = Some("Windows did not allow it. Nothing was changed.".into());
            shot("wrong", p, DEFAULT, 100);

            let mut p = panel(
                &shared,
                pc("c:\\pagefile.sys 1024 8192\0h:\\pagefile.sys 0 0"),
            );
            p.act(AUTOMATIC);
            p.act(SAVE);
            let dialog = question(&mut p).unwrap();
            let mut g = Gfx::offscreen(640, 400, 96.0).expect("gfx");
            g.begin(t.bg_bottom);
            dialog.draw(&mut g, &mut Ui::default(), (640.0, 400.0), false, &t);
            assert!(!g.end(), "lost target");
            let path = crate::ui::gfx::testutil::out_dir();
            g.save_bmp(&path.join(format!("gallery-pagefile-dialog-{theme}.bmp")));

            let mut p = panel(&shared, pc(NOW));
            p.picks[2].kind = Kind::None;
            shot("none", p, DEFAULT, 100);

            let app = crate::ui::gallery::APPS
                .iter()
                .position(|a| a.0 == "Memory Compression");
            let mut p = crate::ui::details::open(&shared, app.unwrap() as u32 + 1);
            let name = format!("pagefile-compressed-{theme}");
            frame(
                &name,
                Page::Monitor,
                &mut page,
                p.as_mut(),
                DEFAULT,
                100,
                &t,
            );
        }
    }
}
