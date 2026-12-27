//! Side panel with the details of an app. A9.
//!
//! Widget IDs and actions from `0x4000_0000`, requests with owner 4: see `screens.rs`.
//!
//! Three sources, none of which waits for another: what `Shared` holds is there at once, the
//! stored facts come from the database, and a `control::Look` at the file and the processes comes
//! from a thread. What is not known is a dash or says so.
//!
//! What a file says of itself is marked as that. Only `Sign` tells who it is from.

use std::collections::BTreeMap;
use std::mem::take;
use std::sync::atomic::Ordering::Acquire;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::OptionalExtension;

use crate::apps::{fold, is_file_path, AppMeta};
use crate::control::{self, guard_of, Guard, Job, Look as FileLook, RuleKind, State};
use crate::db::Db;
use crate::facts::Sign;
use crate::model::*;
use crate::pack;
use crate::recorder::{lock, Reply, Shared};
use crate::ui::actions::Verb;
use crate::ui::apps::{draw_marks, prio_name, state_marks, unix_now, used, Used, ACTIVITIES};
use crate::ui::fmt;
use crate::ui::gfx::{Align, Font, Gfx, Rect};
use crate::ui::kit::{self, edge, font, rect, Look};
use crate::ui::screens::{Cmd, Screen, Title, TitleIcon};
use crate::ui::theme::Theme;
use crate::ui::timebar::{app_text, app_value};
use crate::ui::widgets::{rule, Event, Role, Ui, Widget};

pub fn open(shared: &Arc<Shared>, app: u32) -> Option<Box<dyn Screen>> {
    Some(Box::new(Details::new(shared, app)))
}

const KILL: u32 = 0x4000_0001;
const DISABLE: u32 = KILL + 1;
const BLOCK: u32 = KILL + 2;
const MORE: u32 = KILL + 3;
const FOLDER: u32 = KILL + 4;
const SEE_ALL: u32 = KILL + 5;
/// Plus the `RuleKind`.
const REMOVE: u32 = KILL + 0x10;
const AGAIN: u32 = KILL + 0x20;
/// What is only text, numbered in each card. A card has `CARD` numbers.
const TEXTS: u32 = 0x4100_0000;
const CARD: u32 = 0x1_0000;
/// "End" of a process, plus its ID.
const END: u32 = 0x4800_0000;
const END_MASK: u32 = 0x07FF_FFFF;

/// The database is asked again this long after it gave no answer.
const RETRY: Duration = Duration::from_secs(3);
const DASH: &str = "\u{2013}";
const READING: &str = "Reading";

/// What the database has of the file.
#[derive(Clone, PartialEq, Debug, Default)]
struct Stored {
    version: String,
    country: String,
    sha256: String,
    mtime: Option<i64>,
}

fn stored(db: &mut Db, app: u32) -> rusqlite::Result<Stored> {
    let sql = "SELECT version,country,sha256,file_mtime FROM app WHERE id=?1";
    let row = db.conn().query_row(sql, [app], |r| {
        // A value of another type, in a file that was changed by hand, is not known.
        let text = |i| r.get::<_, Option<String>>(i).ok().flatten();
        let hash = r.get::<_, Option<Vec<u8>>>(2).ok().flatten();
        Ok(Stored {
            version: text(0).unwrap_or_default(),
            country: text(1).unwrap_or_default(),
            sha256: hash
                .unwrap_or_default()
                .iter()
                .map(|b| format!("{b:02X}"))
                .collect(),
            // 0 is stored for a file that could not be read.
            mtime: r.get::<_, Option<i64>>(3).ok().flatten().filter(|t| *t > 0),
        })
    });
    Ok(row.optional()?.unwrap_or_default())
}

/// A lasting rule of this app.
#[derive(Clone, PartialEq, Debug)]
struct Kept {
    kind: RuleKind,
    text: String,
    holds: bool,
    /// Path of the app it was first made for.
    from: Option<String>,
}

struct Details {
    shared: Arc<Shared>,
    app: u32,
    meta: AppMeta,
    changes: u32,
    /// `None` until it was read once.
    rules_gen: Option<u32>,
    state: State,
    rules: Vec<Kept>,
    /// Name and value of each tile.
    usage: Vec<(&'static str, String)>,
    /// GPU and VRAM were above zero in the live ring or since.
    gpu: [bool; 2],
    activity: [i64; 4],
    /// Running processes.
    procs: Vec<ProcKey>,

    look: Option<Box<FileLook>>,
    /// Request ID of a look, and whether the processes have changed since it was sent.
    asked: Option<u64>,
    ask_again: bool,

    stored: Option<Stored>,
    stored_asked: Option<(u64, Receiver<Stored>)>,
    /// It may have changed since it was asked for.
    stored_old: bool,
    /// When the database last gave no answer, which it does while it is being opened.
    stored_failed: Option<Instant>,

    reveal: Option<u64>,
    /// Why the folder was not opened.
    trouble: Option<String>,
    /// Every process is listed.
    all: bool,
    height: f32,
    /// Place of the button that opens the menu.
    more: Rect,
    commands: Vec<Cmd>,
}

impl Details {
    fn new(shared: &Arc<Shared>, app: u32) -> Details {
        let mut d = Details {
            shared: shared.clone(),
            app,
            meta: AppMeta::default(),
            changes: 0,
            rules_gen: None,
            state: State::default(),
            rules: Vec::new(),
            usage: Vec::new(),
            gpu: [false; 2],
            activity: [0; 4],
            procs: Vec::new(),
            look: None,
            asked: None,
            ask_again: false,
            stored: None,
            stored_asked: None,
            stored_old: true,
            stored_failed: None,
            reveal: None,
            trouble: None,
            all: false,
            height: 0.0,
            more: Rect::default(),
            commands: Vec::new(),
        };
        d.look_at_ring();
        d.update();
        d.ask_look();
        d
    }

    fn look_at_ring(&mut self) {
        // Unpacked after the lock is let go.
        let rows = lock(&self.shared.live)
            .ring
            .iter()
            .map(|r| r.apps.clone())
            .collect::<Vec<_>>();
        for (_, apps) in rows.iter().filter_map(|r| pack::decode(r).ok()) {
            if let Some(e) = apps.iter().find(|e| e.id == self.app) {
                self.gpu[0] |= e.v[A_GPU] > 0;
                self.gpu[1] |= e.v[A_VRAM] > 0;
            }
        }
    }

    /// Takes what is known now. True when something that is shown has changed.
    fn update(&mut self) -> bool {
        let mut new = false;
        let (entry, no_net, no_gpu);
        let mut procs: Vec<ProcKey>;
        {
            let live = lock(&self.shared.live);
            entry = live.now.iter().find(|e| e.id == self.app).copied();
            no_net = live.unknown.net;
            no_gpu = live.unknown.gpu || live.unknown.gpu_apps.contains(&self.app);
            let mine = live.procs.iter().filter(|p| *p.1 == self.app);
            procs = mine.map(|p| *p.0).collect();
        }
        procs.sort_unstable_by_key(|k| (k.pid, k.start));
        if procs != self.procs {
            self.procs = procs;
            // The first look is sent by `new`.
            if self.rules_gen.is_some() {
                self.ask_look();
            }
            new = true;
        }
        let entry = entry.filter(|_| !self.procs.is_empty());
        if let Some(e) = &entry {
            self.gpu[0] |= e.v[A_GPU] > 0;
            self.gpu[1] |= e.v[A_VRAM] > 0;
        }
        let usage = usage(entry.as_ref(), no_net, no_gpu, self.gpu);
        new |= usage != self.usage;
        self.usage = usage;

        let activity = lock(&self.shared.activity).get(&self.app).copied();
        let activity = activity.unwrap_or_default();
        new |= activity != self.activity;
        self.activity = activity;

        let changes = {
            let reg = lock(&self.shared.apps);
            let changes = reg.changes();
            if changes != self.changes {
                let meta = reg.meta(self.app).cloned().unwrap_or_default();
                if meta != self.meta {
                    self.meta = meta;
                    new = true;
                }
            }
            changes
        };
        // Facts of this app may be among what has changed.
        self.stored_old |= std::mem::replace(&mut self.changes, changes) != changes;
        let retry = self.stored_failed.is_some_and(|t| t.elapsed() > RETRY);
        if self.stored_asked.is_none() && (self.stored_old || retry) {
            self.ask_stored();
        }

        let gen = self.shared.rules_gen.load(Acquire);
        if self.rules_gen != Some(gen) {
            self.rules_gen = Some(gen);
            self.take_rules();
            new = true;
        }
        new
    }

    fn take_rules(&mut self) {
        let all = lock(&self.shared.rules);
        self.state = all.apps.get(&self.app).cloned().unwrap_or_default();
        let s = &self.state;
        let path = fold(&self.meta.path);
        let from = |kind: RuleKind| {
            let mut mine = all.list.iter();
            let mine = mine.find(|r| r.kind == kind && fold(&r.path) == path)?;
            let first = all.list.iter().find(|r| Some(r.id) == mine.origin)?;
            Some(first.path.clone())
        };
        let kept = |kind, holds: Option<bool>, text: String| {
            Some(Kept {
                kind,
                text,
                holds: holds?,
                from: from(kind),
            })
        };
        let prio = s.prio.map(prio_name).unwrap_or_default();
        self.rules = [
            kept(RuleKind::Disable, s.disabled, "Disabled".into()),
            kept(RuleKind::Network, s.blocked, "Network blocked".into()),
            kept(
                RuleKind::Priority,
                s.prio.map(|_| true),
                format!("CPU priority: {prio}"),
            ),
        ]
        .into_iter()
        .flatten()
        .collect();
    }

    /// Has the file and the processes looked at. One look at a time: a program that starts
    /// others all the time must not pile them up.
    fn ask_look(&mut self) {
        if self.asked.is_some() {
            self.ask_again = true;
            return;
        }
        self.ask_again = false;
        self.asked = control::ask(&self.shared, OWNER, Job::Look(self.app));
    }

    fn ask_stored(&mut self) {
        let (tx, rx) = channel();
        let app = self.app;
        let job = move |db: &mut Db| {
            let _ = tx.send(stored(db, app)?);
            Ok(Reply::Done)
        };
        self.stored_old = false;
        self.stored_asked = self.shared.ask_db(OWNER, Box::new(job)).map(|id| (id, rx));
    }

    /// Why nothing can be done to the app, and why no lasting rule can be made.
    fn guards(&self) -> (Option<Guard>, Option<Guard>) {
        let seen = self.look.as_ref().and_then(|l| l.guard);
        let live = self.state.guard.or(seen);
        (
            guard_of(&self.meta, false).or(live),
            guard_of(&self.meta, true).or(live),
        )
    }

    /// What to show for a part of the look that is not there.
    fn waiting(&self) -> Option<&'static str> {
        match (&self.look, self.asked) {
            (Some(_), _) => None,
            (None, Some(_)) => Some(READING),
            (None, None) => Some("This could not be read"),
        }
    }

    /// The first answer of the database is on its way. Later ones only bring it up to date.
    fn reading_stored(&self) -> bool {
        self.stored_asked.is_some() && self.stored_failed.is_none()
    }

    fn user_of(&self, key: &ProcKey) -> &str {
        let look = self.look.as_ref();
        let known = look.and_then(|l| l.procs.iter().find(|p| p.0 == *key));
        match known {
            Some((_, user)) if !user.is_empty() => user,
            None if self.asked.is_some() => READING,
            _ => "Unknown user",
        }
    }
}

const OWNER: u8 = 4;

/// The tiles. An app that does not run, and a value that could not be read, has dashes.
fn usage(
    e: Option<&Entry>,
    no_net: bool,
    no_gpu: bool,
    gpu: [bool; 2],
) -> Vec<(&'static str, String)> {
    let text =
        |known: bool, f: &dyn Fn(&Entry) -> String| e.filter(|_| known).map_or(DASH.into(), f);
    let of = |m: Measure| move |e: &Entry| app_text(m, app_value(e, m, 1));
    let mut out = vec![
        ("CPU", text(true, &of(Measure::Cpu))),
        ("Memory", text(true, &of(Measure::Mem))),
        ("Disk", text(true, &of(Measure::Disk))),
        ("Download", text(!no_net, &|e| fmt::rate(e.v[A_NET_RX]))),
        ("Upload", text(!no_net, &|e| fmt::rate(e.v[A_NET_TX]))),
    ];
    // Not known is not zero: then the tile is there too.
    let unknown = no_gpu && e.is_some();
    if gpu[0] || unknown {
        out.push(("GPU", text(!no_gpu, &of(Measure::Gpu))));
    }
    if gpu[1] || unknown {
        let vram = |e: &Entry| app_text(Measure::Mem, e.v[A_VRAM]);
        out.push(("VRAM", text(!no_gpu, &vram)));
    }
    out
}

/// Date and time.
fn date(t: Option<i64>) -> String {
    match t {
        Some(t) if t > 0 => {
            format!(
                "{} {}",
                fmt::axis_time(t, i64::MAX),
                fmt::axis_time(t, 86_400)
            )
        }
        _ => DASH.into(),
    }
}

fn or_dash(s: &str) -> String {
    if s.is_empty() { DASH } else { s }.into()
}

fn last_use(last: i64) -> Option<String> {
    match used(last, unix_now()) {
        Used::Never => None,
        Used::Now => Some("In use now".into()),
        _ => Some(date(Some(last))),
    }
}

// --- Cards ---

/// A button in a card.
struct Press {
    id: u32,
    label: &'static str,
    /// What it is for a screen reader.
    name: String,
    enabled: bool,
}

/// One thing in a card. The cards are lists of these, so that each can be measured before its
/// ground is drawn.
enum Part {
    Head(String, Option<Press>),
    Words(String, bool),
    Field(&'static str, String, Option<Tag>),
    /// Icon, text and what is at the right end.
    Line(&'static str, String, Result<String, Press>),
    Buttons(Vec<Press>),
    Rule,
    Tiles(Vec<(&'static str, String)>),
}

/// A word after a value: good, bad or neither.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Tag {
    Verified,
    Unsigned,
    NotValid,
}

const TEXT: Font = font(14, 400);
const STRONG: Font = font(14, 500);
const SMALL: Font = font(13, 400);
const PAD: f32 = 16.0;
/// Between two cards.
const GAP: f32 = 12.0;
/// Where the values of `Field` begin.
const VALUES: f32 = 130.0;
const TILE_H: f32 = 50.0;

impl Tag {
    fn text(self) -> &'static str {
        match self {
            Tag::Verified => "Verified",
            Tag::Unsigned => "Unsigned",
            Tag::NotValid => "Signature not valid",
        }
    }
}

/// Tiles in each row: three, then two, as they fit best.
fn tile_rows(n: usize) -> Vec<usize> {
    match n {
        5 => vec![3, 2],
        6 => vec![3, 3],
        _ => vec![3, 2, 2],
    }
}

impl Part {
    fn height(&self, g: &mut Gfx, w: f32) -> f32 {
        match self {
            Part::Head(_, None) => 28.0,
            Part::Head(_, Some(_)) => 36.0,
            Part::Words(s, _) => g.paragraph(s, (0.0, 0.0), w, TEXT, None) + 8.0,
            Part::Field(_, s, tag) => {
                let text = g.paragraph(s, (0.0, 0.0), w - VALUES, TEXT, None);
                let tag = if tag.is_some() && !s.is_empty() {
                    26.0
                } else {
                    0.0
                };
                text.max(20.0) + tag + 8.0
            }
            Part::Line(_, _, Ok(_)) => 32.0,
            Part::Line(_, _, Err(_)) => 36.0,
            Part::Buttons(_) => 40.0,
            Part::Rule => 13.0,
            Part::Tiles(all) => tile_rows(all.len()).len() as f32 * (TILE_H + 4.0),
        }
    }

    /// `id` is for the texts and has 8 numbers free after it.
    fn draw(&self, g: &mut Gfx, ui: &mut Ui, id: u32, r: Rect, t: &Theme) {
        let say = |ui: &mut Ui, text: String| ui.add(Widget::new(id, Role::Text, r, text));
        match self {
            Part::Head(text, press) => {
                let w = press
                    .as_ref()
                    .map_or(0.0, |p| kit::button_width(g, p.label));
                let at = rect(r.x, r.y + if w > 0.0 { 4.0 } else { 0.0 }, r.w - w, 20.0);
                kit::heading(g, ui, id, at, text, t);
                if let Some(p) = press {
                    p.draw(g, ui, rect(r.x + r.w - w, r.y, w, 28.0), Look::Plain, t);
                }
            }
            Part::Words(text, gray) => {
                let ink = if *gray { t.text_secondary } else { t.text };
                g.paragraph(text, (r.x, r.y), r.w, TEXT, Some(ink));
                say(ui, text.clone());
            }
            Part::Field(name, text, tag) => {
                let at = rect(r.x, r.y, VALUES - 8.0, 20.0);
                g.text(name, at, SMALL, t.text_secondary, Align::Left);
                let x = r.x + VALUES;
                let h = g.paragraph(text, (x, r.y), r.w - VALUES, TEXT, Some(t.text));
                let mut said = format!("{name}: {text}");
                if let Some(tag) = tag {
                    let mid = r.y + if text.is_empty() { 10.0 } else { h + 14.0 };
                    let colors = match tag {
                        Tag::Verified => (t.tile, t.text),
                        Tag::Unsigned | Tag::NotValid => (t.unsigned, t.on_unsigned),
                    };
                    kit::tag(g, (x, mid), tag.text(), colors, t);
                    let comma = if text.is_empty() { "" } else { ", " };
                    said = format!("{said}{comma}{}", tag.text());
                }
                say(ui, said);
            }
            Part::Line(icon, text, right) => {
                let h = r.h - 4.0;
                let at = rect(r.x, r.y + h / 2.0 - 8.0, 16.0, 16.0);
                g.icon(icon, at, t.text);
                let x = r.x + 28.0;
                let w = match right {
                    Ok(s) => g.text_width(s, SMALL).ceil() + 1.0,
                    Err(p) => kit::button_width(g, p.label),
                };
                let room = rect(x, r.y, (r.w - 28.0 - w - 12.0).max(0.0), h);
                g.text(text, room, STRONG, t.text, Align::Left);
                let at = rect(r.x + r.w - w, r.y, w, h);
                match right {
                    Ok(s) => {
                        g.text(s, at, SMALL, t.text_secondary, Align::Left);
                        say(ui, format!("{text}: {s}"));
                    }
                    Err(p) => {
                        ui.add(Widget::new(id, Role::Text, room, text.clone()));
                        p.draw(g, ui, rect(at.x, r.y + 2.0, w, 28.0), Look::Plain, t);
                    }
                }
            }
            Part::Buttons(all) => {
                let mut x = r.x;
                for p in all {
                    let w = kit::button_width(g, p.label);
                    p.draw(g, ui, rect(x, r.y + 2.0, w, 28.0), Look::Plain, t);
                    x += w + 8.0;
                }
            }
            Part::Rule => {
                let y = r.y + 2.5;
                g.line((r.x, y), (r.x + r.w, y), rule(t), 1.0, false);
            }
            Part::Tiles(all) => {
                let mut tiles = all.iter().enumerate();
                let mut y = r.y;
                for n in tile_rows(all.len()) {
                    let w = (r.w - 4.0 * (n as f32 - 1.0)) / n as f32;
                    for (k, (i, (name, value))) in tiles.by_ref().take(n).enumerate() {
                        let at = rect(r.x + k as f32 * (w + 4.0), y, w, TILE_H);
                        g.rrect(at, 6.0, Some(t.tile), edge(t));
                        let line = rect(at.x + 4.0, at.y + 5.0, w - 8.0, 20.0);
                        g.text(value, line, STRONG, t.text, Align::Center);
                        let line = rect(line.x, at.y + 25.0, line.w, 18.0);
                        g.text(name, line, SMALL, t.text_secondary, Align::Center);
                        let said = if value == DASH { "unknown" } else { value };
                        let said = format!("{name}: {said}");
                        ui.add(Widget::new(id + i as u32, Role::Text, at, said));
                    }
                    y += TILE_H + 4.0;
                }
            }
        }
    }
}

impl Press {
    fn new(id: u32, label: &'static str, name: impl Into<String>, enabled: bool) -> Press {
        Press {
            id,
            label,
            name: name.into(),
            enabled,
        }
    }

    fn draw(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, look: Look, t: &Theme) {
        kit::button(g, ui, self.id, r, self.label, look, self.enabled, t);
        if let Some(w) = ui.widgets.last_mut() {
            w.name.clone_from(&self.name);
        }
    }
}

impl Details {
    /// The cards, each with a number of its own that does not depend on which others there are.
    fn cards(&self) -> Vec<(u32, Vec<Part>)> {
        let mut out = vec![(0, self.usage_card())];
        if !self.rules.is_empty() {
            out.push((1, self.rules_card()));
        }
        if is_file_path(&self.meta.path) {
            out.push((2, self.about_card()));
            out.push((3, self.file_card()));
            out.push((4, self.path_card()));
        } else {
            let text =
                "Windows does not name a file for this, so there is nothing to show about it.";
            let head = Part::Head("File".into(), None);
            out.push((3, vec![head, Part::Words(text.into(), true)]));
        }
        out.push((5, self.procs_card()));
        out.push((6, self.activity_card()));
        out
    }

    fn usage_card(&self) -> Vec<Part> {
        vec![
            Part::Head("Hardware usage".into(), None),
            Part::Tiles(self.usage.clone()),
        ]
    }

    fn rules_card(&self) -> Vec<Part> {
        let mut out = vec![Part::Head("Rules".into(), None)];
        let guarded = self.guards().1.is_some();
        for (i, rule) in self.rules.iter().enumerate() {
            if i > 0 {
                out.push(Part::Rule);
            }
            let state = if rule.holds {
                "In force"
            } else {
                "Not in force"
            };
            let icon = match rule.kind {
                RuleKind::Disable => "forbidden_circle",
                RuleKind::Network => "wi_fi_off",
                RuleKind::Priority => "speedometer_middle",
            };
            out.push(Part::Line(icon, rule.text.clone(), Ok(state.into())));
            if !rule.holds {
                let text = "Another program has removed this rule from Windows.";
                out.push(Part::Words(text.into(), true));
            }
            if let Some(from) = &rule.from {
                let text =
                    format!("Taken over from {from}. Removing it here removes it there too.");
                out.push(Part::Words(text, true));
            }
            let mut buttons = Vec::new();
            let (kind, name) = (rule.kind as u32, &rule.text);
            if !rule.holds {
                let say = format!("Turn on again: {name}");
                buttons.push(Press::new(AGAIN + kind, "Turn on again", say, !guarded));
            }
            let say = format!("Remove rule: {name}");
            buttons.push(Press::new(REMOVE + kind, "Remove", say, true));
            out.push(Part::Buttons(buttons));
        }
        out
    }

    fn about_card(&self) -> Vec<Part> {
        let mut out = vec![Part::Head("About, as the file says itself".into(), None)];
        let Some(look) = &self.look else {
            out.push(Part::Words(self.waiting().unwrap_or(DASH).into(), true));
            return out;
        };
        let more = &look.more;
        let all = [
            ("Description", &more.description),
            ("Product", &more.product),
            ("Copyright", &more.copyright),
            ("Company", &self.meta.publisher),
        ];
        let said = all.into_iter().filter(|a| !a.1.is_empty());
        out.extend(said.map(|(name, text)| Part::Field(name, text.clone(), None)));
        if out.len() == 1 {
            out.push(Part::Words("It says nothing.".into(), true));
        }
        out
    }

    fn file_card(&self) -> Vec<Part> {
        let mut out = vec![Part::Head("File info".into(), None)];
        let created = self.look.as_ref().map(|l| l.more.created);
        if created == Some(None) {
            let text = "The file cannot be read now. It may have been moved or deleted.";
            out.push(Part::Words(text.into(), true));
        }
        let name = self.meta.path.rsplit('\\').next().unwrap_or_default();
        let created = match created {
            None if self.asked.is_some() => READING.into(),
            known => date(known.flatten()),
        };
        let stored = |f: &dyn Fn(&Stored) -> String| match &self.stored {
            Some(s) => f(s),
            None if self.reading_stored() => READING.into(),
            None => DASH.into(),
        };
        let (publisher, tag) = match self.meta.sign {
            Sign::Valid if self.meta.signer.is_empty() => {
                ("Not named. The app package is signed.".into(), None)
            }
            Sign::Valid => (self.meta.signer.clone(), Some(Tag::Verified)),
            Sign::None => (String::new(), Some(Tag::Unsigned)),
            Sign::Bad => (String::new(), Some(Tag::NotValid)),
            Sign::Unknown => ("Not checked yet".into(), None),
        };
        out.extend([
            Part::Field("Name", or_dash(name), None),
            Part::Field("Version", stored(&|s| or_dash(&s.version)), None),
            Part::Field("Created", created, None),
            Part::Field("Modified", stored(&|s| date(s.mtime)), None),
            Part::Field("First seen", date(Some(self.meta.first_seen)), None),
            Part::Rule,
            Part::Field("Publisher", publisher, tag),
            Part::Field("Country", stored(&|s| or_dash(&s.country)), None),
        ]);
        out
    }

    fn path_card(&self) -> Vec<Part> {
        let open = Press::new(FOLDER, "Open folder", "Open folder", self.reveal.is_none());
        let mut out = vec![
            Part::Head("Path".into(), Some(open)),
            Part::Words(self.meta.path.clone(), false),
        ];
        if let Some(why) = &self.trouble {
            out.push(Part::Words(
                format!("The folder was not opened: {why}"),
                true,
            ));
        }
        out.push(Part::Head("SHA-256 hash".into(), None));
        out.push(match &self.stored {
            Some(s) if !s.sha256.is_empty() => Part::Words(s.sha256.clone(), false),
            None if self.reading_stored() => Part::Words(READING.into(), true),
            _ => Part::Words("Not checked yet".into(), true),
        });
        out
    }

    fn procs_card(&self) -> Vec<Part> {
        let n = self.procs.len();
        let many = |n: usize| match n {
            1 => "1 process".to_string(),
            n => format!("{n} processes"),
        };
        if n == 0 {
            let head = Part::Head("Processes".into(), None);
            return vec![head, Part::Words("It is not running.".into(), true)];
        }
        let label = if self.all { "Show less" } else { "See all" };
        let press = Press::new(SEE_ALL, label, format!("{label}: processes"), true);
        let mut out = vec![Part::Head(many(n), Some(press))];
        if self.all {
            let free = self.guards().0.is_none();
            for key in &self.procs {
                let text = format!("ID {}, {}", key.pid, self.user_of(key));
                let name = format!("End process {}", key.pid);
                let end = Press::new(END + (key.pid & END_MASK), "End", name, free);
                out.push(Part::Line("user", text, Err(end)));
            }
            return out;
        }
        let mut users: BTreeMap<&str, usize> = BTreeMap::new();
        for key in &self.procs {
            *users.entry(self.user_of(key)).or_default() += 1;
        }
        let line = |(user, n): (&str, usize)| Part::Line("user", user.into(), Ok(many(n)));
        out.extend(users.into_iter().map(line));
        out
    }

    fn activity_card(&self) -> Vec<Part> {
        let mut out = vec![Part::Head("Detected activities".into(), None)];
        for (last, (icon, name)) in self.activity.iter().zip(ACTIVITIES) {
            if let Some(text) = last_use(*last) {
                out.push(Part::Line(icon, name.into(), Ok(text)));
            }
        }
        if out.len() == 1 {
            out.push(Part::Words("None seen so far.".into(), true));
        }
        out
    }

    /// The buttons, the state and why something cannot be done. Returns where it ends.
    fn draw_top(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let (guard, no_rule) = self.guards();
        let running = !self.procs.is_empty();
        let s = &self.state;
        let (disabled, blocked) = (s.disabled == Some(true), s.blocked == Some(true));
        let w = (r.w - 36.0) / 4.0;
        let tiles = [
            (KILL, "close_square", "Kill", running && guard.is_none()),
            if disabled {
                (DISABLE, "power", "Enable", true)
            } else {
                (DISABLE, "forbidden_circle", "Disable", no_rule.is_none())
            },
            if blocked {
                (BLOCK, "global", "Unblock", true)
            } else {
                (BLOCK, "wi_fi_off", "Block", no_rule.is_none())
            },
            (MORE, "menu_dots", "More", true),
        ];
        let mut y = r.y + 16.0;
        for (i, (id, icon, text, enabled)) in tiles.into_iter().enumerate() {
            let at = rect(r.x + i as f32 * (w + 12.0), y, w, 52.0);
            kit::tile(g, ui, id, at, icon, text, enabled, t);
            if let Some(w) = ui.widgets.last_mut() {
                match id {
                    BLOCK => w.name = format!("{text} network"),
                    MORE => {
                        w.name = "More actions".into();
                        w.expanded = Some(ui.menu.as_ref().is_some_and(|m| m.owner == MORE));
                        self.more = at;
                    }
                    _ => {}
                }
            }
        }
        y += 52.0 + 8.0;

        // The state, in words.
        let marks = state_marks(&self.state);
        let text = if running { "Running" } else { "Not running" };
        let text_w = g.text_width(text, STRONG).ceil() + 1.0;
        let at = rect(r.x, y, r.w, 28.0);
        g.text(
            text,
            rect(r.x, y, text_w, 28.0),
            STRONG,
            t.text,
            Align::Left,
        );
        draw_marks(g, r.x + text_w + 4.0, y + 14.0, &marks, t);
        let said = marks
            .iter()
            .fold(text.to_string(), |s, m| format!("{s}, {m}"));
        ui.add(Widget::new(TEXTS - 2, Role::Text, at, said));
        y += 28.0;

        let why = match (guard, no_rule) {
            (Some(why), _) => Some(format!("{why}. It cannot be ended, disabled or blocked.")),
            (None, Some(why)) => Some(format!("{why}. It cannot be disabled or blocked.")),
            _ => None,
        };
        if let Some(why) = why {
            let h = g.paragraph(&why, (r.x, y + 2.0), r.w, SMALL, Some(t.text_secondary));
            ui.add(Widget::new(
                TEXTS - 1,
                Role::Text,
                rect(r.x, y + 2.0, r.w, h),
                why,
            ));
            y += h + 4.0;
        }
        y + 8.0
    }
}

impl Screen for Details {
    fn draw(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        let mut y = self.draw_top(g, ui, r, t);
        let w = r.w - 2.0 * PAD;
        for (card, parts) in self.cards() {
            let heights: Vec<f32> = parts.iter().map(|p| p.height(g, w)).collect();
            // Every part ends with the gap to the next one.
            let h = heights.iter().sum::<f32>() + 2.0 * PAD - 6.0;
            kit::card(g, rect(r.x, y, r.w, h), t);
            let mut at = y + PAD;
            for (i, (part, h)) in parts.iter().zip(heights).enumerate() {
                let id = TEXTS + card * CARD + i as u32 * 8;
                part.draw(g, ui, id, rect(r.x + PAD, at, w, h), t);
                at += h;
            }
            y += h + GAP;
        }
        self.height = y + 4.0 - r.y;
    }

    fn on_event(&mut self, ev: &Event) -> bool {
        match *ev {
            Event::Tick | Event::QueryDone => self.update(),
            Event::Action(a) => self.action(a),
            Event::Context { id: MORE, .. } => self.action(MORE),
            _ => false,
        }
    }

    fn on_reply(&mut self, id: u64, reply: Reply) -> bool {
        // An answer for the app that was shown before has an ID that is none of these.
        if self.asked == Some(id) {
            self.asked = None;
            if let Reply::App(look) = reply {
                self.look = Some(look);
            }
            if self.ask_again {
                self.ask_look();
            }
            return true;
        }
        if let Some((_, rx)) = self.stored_asked.take_if(|a| a.0 == id) {
            match rx.try_recv() {
                Ok(stored) if reply == Reply::Done => {
                    self.stored = Some(stored);
                    self.stored_failed = None;
                }
                _ => self.stored_failed = Some(Instant::now()),
            }
            return true;
        }
        if self.reveal == Some(id) {
            self.reveal = None;
            self.trouble = match reply {
                Reply::Action(r) => r.failed.into_iter().next().map(|f| f.1),
                _ => Some("Windows gave no answer".into()),
            };
            return true;
        }
        false
    }

    fn commands(&mut self) -> Vec<Cmd> {
        take(&mut self.commands)
    }

    fn title(&self) -> Title {
        Title {
            icon: TitleIcon::App {
                app: self.app,
                path: self.meta.path.clone(),
            },
            text: self.meta.name.clone(),
        }
    }

    fn height(&self) -> f32 {
        self.height
    }
}

impl Details {
    fn action(&mut self, a: u32) -> bool {
        let act = |s: &mut Self, verb| s.commands.push(Cmd::Act(s.app, verb));
        const DISABLED: u32 = RuleKind::Disable as u32;
        const NETWORK: u32 = RuleKind::Network as u32;
        const PRIORITY: u32 = RuleKind::Priority as u32;
        match a {
            KILL => act(self, Verb::Kill),
            DISABLE if self.state.disabled == Some(true) => act(self, Verb::Enable),
            DISABLE => act(self, Verb::Disable),
            BLOCK if self.state.blocked == Some(true) => act(self, Verb::Unblock),
            BLOCK => act(self, Verb::Block),
            MORE => self.commands.push(Cmd::AppMenu {
                app: self.app,
                owner: MORE,
                anchor: self.more,
            }),
            FOLDER => {
                self.reveal = control::ask(&self.shared, OWNER, Job::Reveal(self.app));
                self.trouble = self
                    .reveal
                    .is_none()
                    .then(|| "Task Control is not ready".into());
            }
            SEE_ALL => self.all = !self.all,
            _ if a == REMOVE + DISABLED => act(self, Verb::Enable),
            _ if a == REMOVE + NETWORK => act(self, Verb::Unblock),
            _ if a == REMOVE + PRIORITY => act(self, Verb::Priority(None)),
            _ if a == AGAIN + DISABLED => act(self, Verb::Disable),
            _ if a == AGAIN + NETWORK => act(self, Verb::Block),
            _ if a >= END => {
                let key = self.procs.iter().find(|k| END + (k.pid & END_MASK) == a);
                let Some(key) = key.copied() else {
                    return false;
                };
                act(self, Verb::KillOne(key));
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{Prio, Rule};
    use crate::facts::{Facts, More};
    use crate::recorder::WriterMsg;
    use crate::ui::apps::tests::contrast;
    use crate::ui::gfx::testutil::*;
    use crate::ui::theme::{resolve, Accent, Mode};

    const PATH: &str = r"C:\Apps\Harbor\harbor.exe";

    fn facts(sign: Sign, signer: &str) -> Facts {
        Facts {
            name: "Harbor Browser".into(),
            company: "Claimed Company".into(),
            sign,
            signer: signer.into(),
            ..Facts::default()
        }
    }

    fn key(pid: u32) -> ProcKey {
        ProcKey { pid, start: 1 }
    }

    /// A PC with one app, ID 1, that runs with these processes.
    fn pc(path: &str, pids: &[u32]) -> Arc<Shared> {
        let shared = Shared::new(None);
        assert_eq!(lock(&shared.apps).intern(path), 1);
        lock(&shared.apps).set_facts(1, &facts(Sign::Valid, "Harbor Labs LLC"));
        let mut live = lock(&shared.live);
        live.procs = pids.iter().map(|p| (key(*p), 1)).collect();
        let mut e = Entry {
            id: 1,
            ..Entry::default()
        };
        for (i, v) in [
            (A_CPU, 1230),
            (A_MEM, 500 << 10),
            (A_DISK_R, 2048),
            (A_NET_RX, 1 << 20),
        ] {
            e.v[i] = v;
            e.mask |= 1 << i;
        }
        live.now = vec![e];
        drop(live);
        shared
    }

    /// With the control thread's end of the channel.
    fn with_control(shared: &Arc<Shared>) -> Receiver<Job> {
        let (tx, rx) = channel();
        shared.control.set(tx).unwrap();
        rx
    }

    fn look_asked(jobs: &Receiver<Job>) -> Option<u64> {
        match jobs.try_recv().ok()? {
            Job::Asked(id, job) if *job == Job::Look(1) => Some(id),
            other => panic!("{other:?}"),
        }
    }

    fn look(product: &str, procs: &[(u32, &str)]) -> Reply {
        Reply::App(Box::new(FileLook {
            guard: None,
            more: More {
                product: product.into(),
                description: "Opens web pages".into(),
                copyright: "\u{A9} Harbor Labs".into(),
                created: Some(1_790_000_000),
            },
            procs: procs.iter().map(|p| (key(p.0), p.1.into())).collect(),
        }))
    }

    /// Everything the panel says, one text a line, with the buttons in brackets.
    fn said(d: &mut Details) -> String {
        let ui = draw(d, &resolve(Mode::Light, Accent::Teal), 100, None);
        let line = |w: &Widget| match (w.role, w.enabled) {
            (Role::Button, true) => format!("[{}]\n", w.name),
            (Role::Button, false) => format!("[{}: off]\n", w.name),
            _ => format!("{}\n", w.name),
        };
        ui.widgets.iter().map(line).collect()
    }

    #[test]
    fn the_answer_for_another_look_is_not_shown() {
        let shared = pc(PATH, &[100, 104]);
        let jobs = with_control(&shared);
        let old = Details::new(&shared, 1);
        let late = look_asked(&jobs).unwrap();
        drop(old);
        let mut d = Details::new(&shared, 1);
        let id = look_asked(&jobs).unwrap();
        assert!(said(&mut d).contains("Reading"));
        assert!(!d.on_reply(late, look("Wrong", &[])));
        assert!(d.look.is_none());
        assert!(d.on_reply(id, look("Right", &[(100, "PC\\Me"), (104, "")])));
        let text = said(&mut d);
        assert!(
            text.contains("Product: Right") && !text.contains("Wrong"),
            "{text}"
        );
        assert!(
            text.contains("PC\\Me: 1 process\nUnknown user: 1 process"),
            "{text}"
        );
        assert!(!text.contains("Reading"), "{text}");
    }

    #[test]
    fn a_look_is_asked_for_once_at_a_time() {
        let shared = pc(PATH, &[100]);
        let jobs = with_control(&shared);
        let mut d = Details::new(&shared, 1);
        let id = look_asked(&jobs).unwrap();
        for pid in [108, 112] {
            lock(&shared.live).procs.insert(key(pid), 1);
            assert!(d.on_event(&Event::Tick));
        }
        assert_eq!(look_asked(&jobs), None);
        d.on_reply(id, look("", &[(100, "Me")]));
        let id = look_asked(&jobs).unwrap();
        d.on_reply(id, Reply::Failed);
        assert_eq!(look_asked(&jobs), None);
        assert!(d.look.is_some(), "what is known stays");
        assert!(!d.on_event(&Event::Tick), "nothing new");
        assert_eq!(look_asked(&jobs), None);
    }

    #[test]
    fn only_a_checked_signature_is_verified() {
        let shared = pc(PATH, &[]);
        let mut d = Details::new(&shared, 1);
        let mut with = |sign, signer: &str| {
            lock(&shared.apps).set_facts(1, &facts(sign, signer));
            d.on_event(&Event::Tick);
            said(&mut d)
        };
        assert!(
            with(Sign::Valid, "Harbor Labs LLC").contains("Publisher: Harbor Labs LLC, Verified")
        );
        for (sign, want) in [
            (Sign::None, "Publisher: Unsigned\n"),
            (Sign::Bad, "Publisher: Signature not valid\n"),
            (Sign::Unknown, "Publisher: Not checked yet\n"),
            (
                Sign::Valid,
                "Publisher: Not named. The app package is signed.\n",
            ),
        ] {
            let text = with(sign, "");
            assert!(text.contains(want), "{text}");
            assert!(!text.contains("Verified") && !text.contains("Publisher: Claimed"));
        }
    }

    #[test]
    fn unknown_is_a_dash_and_never_zero() {
        let shared = pc(PATH, &[100]);
        let mut d = Details::new(&shared, 1);
        let text = said(&mut d);
        assert!(
            text.contains("CPU: 12.3%\nMemory: 500 MB\nDisk: 2.0 KB/s\n"),
            "{text}"
        );
        assert!(
            text.contains("Download: 1.0 MB/s\nUpload: 0 B/s\n"),
            "{text}"
        );
        assert!(
            !text.contains("GPU") && text.contains("Not checked yet"),
            "{text}"
        );
        lock(&shared.live).unknown.net = true;
        lock(&shared.live).unknown.gpu_apps.insert(1);
        assert!(d.on_event(&Event::Tick));
        let text = said(&mut d);
        assert!(text.contains("Download: unknown\nUpload: unknown\nGPU: unknown\nVRAM: unknown"));
        // It ends while the panel is open, and the last second still has it.
        lock(&shared.live).procs.clear();
        assert!(d.on_event(&Event::Tick));
        let text = said(&mut d);
        assert!(
            text.contains("CPU: unknown\nMemory: unknown") && !text.contains("GPU"),
            "{text}"
        );
        assert!(
            text.contains("Not running\n") && text.contains("[Kill: off]"),
            "{text}"
        );
    }

    #[test]
    fn gpu_is_shown_once_it_was_used() {
        let shared = pc(PATH, &[100]);
        let mut e = lock(&shared.live).now[0];
        e.v[A_GPU] = 5;
        e.mask |= 1 << A_GPU;
        lock(&shared.live).ring.push_back(Row {
            apps: pack::encode(&[e], true),
            ..Row::default()
        });
        let names = |d: &Details| d.usage.iter().map(|u| u.0).collect::<Vec<_>>();
        let d = Details::new(&shared, 1);
        assert_eq!(
            names(&d),
            ["CPU", "Memory", "Disk", "Download", "Upload", "GPU"]
        );
        assert_eq!(d.usage[5].1, "0%");
    }

    #[test]
    fn protected_apps_cannot_be_acted_on() {
        let shared = pc("System", &[4]);
        let mut d = Details::new(&shared, 1);
        let text = said(&mut d);
        for want in [
            "[Kill: off]",
            "[Disable: off]",
            "[Block network: off]",
            "[More actions]",
        ] {
            assert!(text.contains(want), "{want} in {text}");
        }
        assert!(text.contains("has no file. It cannot be ended"), "{text}");
        assert!(
            !text.contains("SHA-256") && text.contains("does not name a file"),
            "{text}"
        );
        // What only a look at the processes can tell.
        let shared = pc(PATH, &[100]);
        let mut d = Details::new(&shared, 1);
        assert!(said(&mut d).contains("[Kill]\n[Disable]\n[Block network]"));
        let state = State {
            guard: Some(Guard::Security),
            ..State::default()
        };
        lock(&shared.rules).apps.insert(1, state);
        shared.rules_gen.fetch_add(1, Acquire);
        assert!(d.on_event(&Event::Tick));
        assert!(said(&mut d).contains("[Kill: off]\n[Disable: off]"));
    }

    #[test]
    fn buttons_ask_for_actions() {
        let shared = pc(PATH, &[100, 104]);
        let mut d = Details::new(&shared, 1);
        let mut run = |d: &mut Details, a| {
            assert!(d.on_event(&Event::Action(a)));
            match d.commands()[..] {
                [Cmd::Act(1, verb)] => verb,
                ref other => panic!("{other:?}"),
            }
        };
        assert_eq!(run(&mut d, KILL), Verb::Kill);
        assert_eq!(run(&mut d, DISABLE), Verb::Disable);
        assert_eq!(run(&mut d, BLOCK), Verb::Block);
        assert_eq!(run(&mut d, END + 104), Verb::KillOne(key(104)));
        assert!(!d.on_event(&Event::Action(END + 7)), "it is gone");
        d.on_event(&Event::Action(MORE));
        assert!(matches!(
            d.commands()[..],
            [Cmd::AppMenu {
                app: 1,
                owner: MORE,
                ..
            }]
        ));

        ruled(&shared);
        d.on_event(&Event::Tick);
        assert_eq!(
            run(&mut d, DISABLE),
            Verb::Disable,
            "Windows does not have it"
        );
        assert_eq!(run(&mut d, BLOCK), Verb::Unblock);
        for (kind, verb) in [
            (RuleKind::Disable, Verb::Enable),
            (RuleKind::Network, Verb::Unblock),
            (RuleKind::Priority, Verb::Priority(None)),
        ] {
            assert_eq!(run(&mut d, REMOVE + kind as u32), verb);
        }
        assert_eq!(run(&mut d, AGAIN + RuleKind::Disable as u32), Verb::Disable);
        let text = said(&mut d);
        assert!(
            text.contains("Disabled: Not in force\nAnother program has removed"),
            "{text}"
        );
        assert!(
            text.contains(r"Taken over from C:\Old\harbor.exe."),
            "{text}"
        );
        assert!(
            text.contains("[Turn on again: Disabled]\n[Remove rule: Disabled]"),
            "{text}"
        );
    }

    /// Every kind of rule for the app: one is lost, one is taken over.
    fn ruled(shared: &Shared) {
        let rule = |id, kind, path: &str, origin| Rule {
            id,
            kind,
            path: path.into(),
            value: 1,
            undo: None,
            origin,
            holds: kind != RuleKind::Disable,
        };
        let mut rules = lock(&shared.rules);
        rules.list = vec![
            rule(1, RuleKind::Disable, PATH, None),
            rule(2, RuleKind::Network, r"C:\Old\harbor.exe", None),
            rule(3, RuleKind::Network, &PATH.to_uppercase(), Some(2)),
            rule(4, RuleKind::Priority, PATH, None),
        ];
        let state = State {
            disabled: Some(false),
            blocked: Some(true),
            prio: Some(Prio::BelowNormal),
            paused: true,
            guard: None,
        };
        rules.apps.insert(1, state);
        shared.rules_gen.fetch_add(1, Acquire);
    }

    #[test]
    fn stored_facts_come_from_the_database() {
        let dir = std::env::temp_dir().join(format!("taskcontrol-details-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut db = crate::db::open(&dir).unwrap().0.unwrap();
        assert_eq!(
            stored(&mut db, 1).unwrap(),
            Stored::default(),
            "no such app"
        );
        db.insert_app(1, PATH, 5).unwrap();
        let mut f = facts(Sign::Valid, "Harbor Labs LLC");
        (f.version, f.country) = ("1.2.3.4".into(), "US".into());
        (f.sha256, f.mtime) = (Some([0xAB; 32]), 1_790_000_000);
        db.set_facts(1, &f).unwrap();

        let shared = pc(PATH, &[]);
        let (tx, rx) = channel();
        shared.writer.set(tx).unwrap();
        let mut d = Details::new(&shared, 1);
        let mut serve = |d: &mut Details, up: bool| {
            let Ok(WriterMsg::Db(job, id)) = rx.try_recv() else {
                panic!("nothing was asked");
            };
            let reply = if up {
                job(&mut db).unwrap()
            } else {
                Reply::Failed
            };
            assert!(d.on_reply(id, reply));
        };
        assert!(said(&mut d).contains("Version: Reading"));
        serve(&mut d, false);
        assert!(said(&mut d).contains("Version: \u{2013}"));
        // Something new about an app: it is asked again.
        lock(&shared.apps).set_info(1, "Harbor Browser", "Claimed Company");
        d.on_event(&Event::Tick);
        serve(&mut d, true);
        let text = said(&mut d);
        for want in ["Version: 1.2.3.4", "Country: US", &"AB".repeat(32)] {
            assert!(text.contains(want), "{want} in {text}");
        }
        db.close_clean();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_folder_that_does_not_open_says_why() {
        let shared = pc(PATH, &[]);
        let jobs = with_control(&shared);
        let mut d = Details::new(&shared, 1);
        look_asked(&jobs);
        d.on_event(&Event::Action(FOLDER));
        let Ok(Job::Asked(id, job)) = jobs.try_recv() else {
            panic!()
        };
        assert_eq!(*job, Job::Reveal(1));
        let report = control::Report {
            app: 1,
            failed: vec![(0, "The file is gone".into())],
            ..Default::default()
        };
        assert!(d.on_reply(id, Reply::Action(report)));
        assert!(said(&mut d).contains("The folder was not opened: The file is gone"));
    }

    // --- Pictures ---

    /// Draws the panel as the window does, as high as it is, and checks its widgets.
    fn draw(d: &mut Details, t: &Theme, zoom: u32, name: Option<&str>) -> Ui {
        let s = zoom as f32 / 100.0;
        let mut ui = Ui::default();
        let r = rect(16.0, 60.0, 468.0, 700.0);
        let mut high = 800.0;
        for _ in 0..2 {
            let size = ((500.0 * s) as u32, (high * s) as u32);
            let mut g = Gfx::offscreen(size.0, size.1, 96.0 * s).expect("gfx");
            g.begin(t.panel);
            ui.begin();
            Screen::draw(d, &mut g, &mut ui, r, t);
            assert!(!g.end());
            high = r.y + d.height();
            if let Some(name) = name {
                g.save_bmp(&out_dir().join(format!("details-{name}.bmp")));
            }
        }
        for (i, a) in ui.widgets.iter().enumerate() {
            let ar = a.rect;
            assert!(ar.x >= r.x && ar.x + ar.w <= r.x + r.w + 0.01, "{a:?}");
            assert!(
                ar.y >= r.y && ar.y + ar.h <= high && !a.name.is_empty(),
                "{a:?}"
            );
            for b in &ui.widgets[i + 1..] {
                assert_ne!(a.id, b.id, "{a:?} {b:?}");
                let apart = ar.x + ar.w <= b.rect.x + 0.01
                    || b.rect.x + b.rect.w <= ar.x + 0.01
                    || ar.y + ar.h <= b.rect.y + 0.01
                    || b.rect.y + b.rect.h <= ar.y + 0.01;
                assert!(apart, "{a:?} over {b:?}");
            }
        }
        ui
    }

    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn details_visual() {
        let themes = [
            ("light", resolve(Mode::Light, Accent::Teal)),
            ("dark", resolve(Mode::Dark, Accent::Teal)),
            ("contrast", contrast()),
        ];
        for (name, t) in &themes {
            let long = r"C:\Users\Somebody\AppData\Local\Programs\Harbor Browser Preview\Application\140.0.1234.56789\harbor_with_a_long_name.exe";
            let shared = pc(long, &[100, 104, 23_456, 108]);
            let jobs = with_control(&shared);
            lock(&shared.activity).insert(1, [i64::MAX, 1_790_000_000, 0, 0]);
            lock(&shared.live).now[0].v[A_GPU] = 700;
            let mut d = Details::new(&shared, 1);
            draw(&mut d, t, 100, Some(&format!("{name}-reading")));
            let id = look_asked(&jobs).unwrap();
            let users = [(100, r"PC\Somebody"), (104, r"PC\Somebody"), (108, "")];
            d.on_reply(id, look("Harbor Browser", &users));
            d.stored = Some(Stored {
                version: "140.0.1234.56789".into(),
                country: "US".into(),
                sha256: "4392B223CDD48617".repeat(4),
                mtime: Some(1_790_000_000),
            });
            draw(&mut d, t, 100, Some(name));
            draw(&mut d, t, 150, Some(&format!("{name}-150")));

            // Everything at once, unsigned.
            let shared = pc(PATH, &[100, 104]);
            ruled(&shared);
            lock(&shared.apps).set_facts(1, &facts(Sign::Bad, ""));
            let mut d = Details::new(&shared, 1);
            d.all = true;
            draw(&mut d, t, 100, Some(&format!("{name}-rules")));
            let mut d = Details::new(&pc("System", &[4]), 1);
            draw(&mut d, t, 100, Some(&format!("{name}-system")));
        }
    }

    /// What an open panel costs each second. Run it in a release build.
    #[test]
    #[ignore = "measures"]
    fn details_speed() {
        let pids: Vec<u32> = (1..=60).map(|p| p * 4).collect();
        let shared = pc(PATH, &pids);
        let mut d = Details::new(&shared, 1);
        let t = resolve(Mode::Light, Accent::Teal);
        let mut g = Gfx::offscreen(500, 900, 96.0).unwrap();
        let mut ui = Ui::default();
        let us = |from: Instant| from.elapsed().as_secs_f64() * 1e6;
        for all in [false, true] {
            d.all = all;
            let (mut ticks, mut frames) = (vec![], vec![]);
            for i in 0..100 {
                lock(&shared.live).now[0].v[A_CPU] = i;
                let start = Instant::now();
                d.on_event(&Event::Tick);
                ticks.push(us(start));
                g.begin(t.panel);
                ui.begin();
                let start = Instant::now();
                Screen::draw(&mut d, &mut g, &mut ui, rect(16.0, 60.0, 468.0, 800.0), &t);
                frames.push(us(start));
                g.end();
            }
            let (tick, frame) = (median(ticks), median(frames));
            println!("60 processes, listed {all}: tick {tick:.0} us, frame {frame:.0} us");
        }
    }
}
