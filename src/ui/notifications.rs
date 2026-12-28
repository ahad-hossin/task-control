//! The page "Alerts": what waits for a decision of the user. T8.
//!
//! Widget IDs and actions from `0xC000_0000`, requests with owner 12: see `screens.rs`.
//!
//! What the AI says stands in a block of its own, named "From your AI" and never mixed with what
//! Task Control knows itself. Nothing is done but by a button here and, for ending and disabling,
//! the question of `actions::Flow` after it. Right before that the file is read once more.

use std::mem::take;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use windows::Win32::UI::Input::KeyboardAndMouse::{
    VIRTUAL_KEY, VK_DOWN, VK_END, VK_HOME, VK_NEXT, VK_PRIOR, VK_UP,
};

use crate::ai::{flags, About, Client, ClientState, Flag, FlagState, Level, Suggest};
use crate::apps::{self, clean, fold, AppMeta};
use crate::control::{guard_of, Guard};
use crate::events::{Group, Kind};
use crate::facts::{self, Sign};
use crate::recorder::{lock, Notice, Reply, Shared};
use crate::system::startup;
use crate::ui::actions::{self, Verb};
use crate::ui::ai_panel;
use crate::ui::apps::{used, Used, ACTIVITIES};
use crate::ui::events::{unix_now, Clock};
use crate::ui::fmt;
use crate::ui::gfx::{Align, Font, Gfx, Rect};
use crate::ui::kit::{self, edge, faded, font, rect, Look};
use crate::ui::parts::{self, HEADING, INDENT, MARGIN, NAME, SMALL, TEXT};
use crate::ui::screens::{Cmd, Page, Panel, Screen};
use crate::ui::scroll::Scroll;
use crate::ui::theme::Theme;
use crate::ui::widgets::{high_contrast_theme, Event, Role, Ui, Widget};

pub const READY: bool = true;

pub fn open(shared: &Arc<Shared>) -> Option<Box<dyn Screen>> {
    Some(Box::new(Notifications::new(shared)))
}

const OWNER: u8 = 12;
const IDS: u32 = 0xC000_0000;
const HEAD: u32 = IDS + 0x100;
const YOUR_AI: u32 = IDS + 0x101;
const NOTE: u32 = IDS + 0x102;
const BAR: u32 = IDS + 0x103;
/// The button in place of the rows when there are none.
const SETUP: u32 = IDS + 0x104;
const MESSAGE: u32 = IDS + 0x105;
/// Plus the group.
const GROUPS: u32 = IDS + 0x110;
/// The texts of the open entry.
const TEXTS: u32 = IDS + 0x200;
/// 32 for each client: `ALLOW`, `REFUSE`, and from `CLIENT_TEXTS` its texts.
const CLIENTS: u32 = IDS + 0x1_0000;
const ALLOW: u32 = 0;
const REFUSE: u32 = 1;
const SEES: u32 = 2;
const CLIENT_TEXTS: u32 = 8;
/// The buttons of an entry: 16 for each flag, so that a click never reaches another flag.
const BUTTONS: u32 = IDS + 0x100_0000;
const BUTTON_IDS: i64 = 0x10_0000;
/// The row of a flag has this plus its ID.
const ROWS: u32 = IDS + 0x800_0000;
const ROW_IDS: i64 = 0x800_0000;

/// Rows that wait have two lines; decided ones have one.
const ROW_H: f32 = 56.0;
const PAD: f32 = 16.0;
/// Room at the right in an open entry.
const SIDE: f32 = 8.0;
/// Width of the names of the facts.
const LABEL_W: f32 = 132.0;
/// Between the buttons that do something and those that leave it alone.
const APART: f32 = 24.0;
const NAME_MAX: usize = 200;
const PATH_MAX: usize = 1000;

/// What the user decides, here or in the panel "Your AI".
#[derive(Clone, PartialEq, Debug)]
pub(super) enum Choice {
    Flag(i64, FlagState, Option<Verb>),
    Allow(i64),
    Refuse(i64),
    Remove(i64),
}

/// The only way from a click to `ai::decide`.
pub(super) fn decide(shared: &Arc<Shared>, choice: Choice) {
    #[cfg(test)]
    {
        let _ = shared;
        tests::DECIDED.with_borrow_mut(|all| all.push(choice));
    }
    #[cfg(not(test))]
    {
        use crate::ai::decide;
        match choice {
            Choice::Flag(id, state, verb) => decide::flag(shared, id, state, verb),
            Choice::Allow(id) => decide::allow(shared, id),
            Choice::Refuse(id) => decide::refuse(shared, id),
            Choice::Remove(id) => decide::remove(shared, id),
        }
    }
}

/// What the strip over another page says about `notice`.
pub(super) fn strip_text(notice: &Notice) -> Option<String> {
    match notice {
        Notice::Flags(0 | 1) => Some("Your AI flagged something".into()),
        Notice::Flags(n) => Some(format!("{n} flags of your AI wait for you")),
        Notice::AiAsks(name) => Some(format!("{} wants to look at this PC", clean(name, 60))),
        _ => None,
    }
}

// --- What is known ---

/// What the file of an entry is now, compared with when it was flagged.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum File {
    Same,
    Changed,
    Gone,
    Unknown,
}

/// What a look at the file has found.
#[derive(Clone, PartialEq, Debug)]
struct Seen {
    flag: i64,
    file: File,
    sign: Sign,
    signer: String,
    sha256: Option<[u8; 32]>,
    /// It is among what starts with Windows, and on. `None`: Windows did not say.
    starts: Option<bool>,
}

/// Reads the whole file, so only on a thread of its own.
fn look(flag: &Flag) -> Seen {
    let mut seen = Seen {
        flag: flag.id,
        file: File::Unknown,
        sign: Sign::Unknown,
        signer: String::new(),
        sha256: None,
        starts: None,
    };
    let Some(path) = flag.subject.path.as_deref() else {
        return seen;
    };
    match crate::open::look(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => seen.file = File::Gone,
        Err(_) => {}
        Ok(_) => {
            let facts = facts::read(path);
            seen.file = match (flag.subject.sha256, facts.sha256) {
                (Some(then), Some(now)) if then == now => File::Same,
                (Some(_), Some(_)) => File::Changed,
                _ => File::Unknown,
            };
            (seen.sign, seen.signer, seen.sha256) = (facts.sign, facts.signer, facts.sha256);
        }
    }
    if matches!(flag.about, About::App(_)) {
        let all = startup::list().ok();
        seen.starts = all.map(|all| {
            let mine = |i: &startup::Item| {
                let file = i.file.as_ref().map(|f| fold(&f.to_string_lossy()));
                i.enabled && file == Some(fold(path))
            };
            all.iter().any(mine)
        });
    }
    seen
}

/// What Task Control itself says about a file, in a sentence, and whether that is a warning.
/// `app`: it is about the program itself, and not about something that is started through it.
fn verdict(meta: &AppMeta, guard: Option<Guard>, app: bool) -> (String, bool) {
    let signer = clean(&meta.signer, 100);
    let valid = meta.sign == Sign::Valid;
    let microsoft = [
        "Microsoft Windows",
        "Microsoft Windows Publisher",
        "Microsoft Corporation",
    ];
    let microsoft = valid && microsoft.contains(&meta.signer.as_str());
    let defender = microsoft && meta.path.contains(r"\Windows Defender");
    // The folder alone is no proof of who made a file.
    let windows = !apps::is_file_path(&meta.path) || apps::under(&meta.path, apps::windows_dir());
    let file = meta.path.rsplit('\\').next().unwrap_or_default();
    let host = windows && apps::runs_others(&meta.path);
    let fine = |s: &str| (s.to_string(), false);
    match (guard, meta.sign) {
        _ if host && !app => (
            format!(
                "It is started through {file}, a part of Windows that runs what others give it. \
                 So the signature of that file says nothing about this."
            ),
            true,
        ),
        (Some(Guard::Own), _) => fine("This is Task Control itself."),
        (Some(Guard::Security), _) => fine("This is security software. It protects your PC."),
        (Some(_), _) if defender => fine("This is part of Windows and protects your PC."),
        (Some(Guard::Core | Guard::Critical | Guard::NoPath), _) if !host => {
            fine("This is part of Windows, and Windows does not work without it.")
        }
        _ if windows && microsoft => {
            let more = match host {
                true => " But it runs what other programs give it, so see what has started it.",
                false => "",
            };
            (
                format!("This is part of Windows, signed by {signer}.{more}"),
                false,
            )
        }
        _ if valid && meta.signer.contains("Hardware Compatibility") => {
            fine("Microsoft has signed it for the company that made it. It is not part of Windows.")
        }
        _ if valid && signer.is_empty() => fine("Its app package has a valid signature."),
        _ if valid => (
            format!("Signed by {signer}. That says who made it, not what it does."),
            false,
        ),
        (_, Sign::None) if windows => (
            "It lies in the folder of Windows, but nobody has signed it.".into(),
            true,
        ),
        (_, Sign::None) => {
            fine("Nobody has signed it, so its maker is not known. That is common for small tools.")
        }
        (_, Sign::Bad) => (
            "Its signature is not valid. The file may have been changed after it was signed."
                .into(),
            true,
        ),
        _ => fine("Its signature could not be checked."),
    }
}

fn level_name(level: Level) -> &'static str {
    match level {
        Level::Look => "Worth a look",
        Level::Suspicious => "Suspicious",
        Level::Dangerous => "Dangerous",
    }
}

fn suggestion(s: Suggest) -> &'static str {
    match s {
        Suggest::Nothing => "",
        Suggest::End => "It suggests: End.",
        Suggest::Disable => "It suggests: Disable.",
        Suggest::Block => "It suggests: Block network.",
    }
}

/// What became of an entry, for its row.
fn outcome(f: &Flag) -> &'static str {
    match (f.state, f.verb) {
        (FlagState::Acted, Some(Suggest::End)) => "Ended",
        (FlagState::Acted, Some(Suggest::Disable)) => "Disabled",
        (FlagState::Acted, Some(Suggest::Block)) => "Network blocked",
        (FlagState::Acted, _) => "Dealt with",
        (FlagState::Kept, _) => "Kept",
        (FlagState::Waiting | FlagState::Later, _) => "",
    }
}

/// The kind of the event a flag is about: our key begins with its number.
fn event_kind(f: &Flag) -> Option<Kind> {
    let number = f.subject.key.split_once(':')?.0.parse::<u8>().ok()?;
    Kind::ALL.into_iter().find(|k| *k as u8 == number)
}

/// Icon, and what it is if it is no app.
fn sort_of(f: &Flag) -> (&'static str, &'static str) {
    match f.about {
        About::App(_) => ("widget", ""),
        About::Startup(_) => ("power", "Starts with Windows"),
        About::Service(_) => ("server_square", "Service"),
        About::Driver(_) => ("cpu", "Driver"),
        About::Event(_) => event_kind(f).map_or(("history", "Event"), |k| (k.icon(), k.title())),
    }
}

/// `Today, 14:30`.
fn when(clock: &Clock, t: i64) -> String {
    format!("{}, {}", clock.day_of(t), fmt::axis_time(t, 86_400))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// --- The entry that is open ---

/// What a button of an entry does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
enum Do {
    End,
    Disable,
    Block,
    Enable,
    Unblock,
    Keep,
    Later,
    Again,
    Done,
    Show,
    Event,
    Details,
    Events,
    CopyPath,
    CopyHash,
}

const DOS: [Do; 15] = [
    Do::End,
    Do::Disable,
    Do::Block,
    Do::Enable,
    Do::Unblock,
    Do::Keep,
    Do::Later,
    Do::Again,
    Do::Done,
    Do::Show,
    Do::Event,
    Do::Details,
    Do::Events,
    Do::CopyPath,
    Do::CopyHash,
];

impl Do {
    fn label(self) -> &'static str {
        match self {
            Do::End => "End",
            Do::Disable => "Disable",
            Do::Block => "Block network",
            Do::Enable => "Enable",
            Do::Unblock => "Allow network",
            Do::Keep => "Keep",
            Do::Later => "Later",
            Do::Again => "Decide again",
            Do::Done => "I have dealt with it",
            Do::Show => "Show in System",
            Do::Event => "Open event",
            Do::Details => "Details",
            Do::Events => "Events",
            Do::CopyPath | Do::CopyHash => "Copy",
        }
    }

    fn verb(self) -> Option<Verb> {
        match self {
            Do::End => Some(Verb::Kill),
            Do::Disable => Some(Verb::Disable),
            Do::Block => Some(Verb::Block),
            Do::Enable => Some(Verb::Enable),
            Do::Unblock => Some(Verb::Unblock),
            _ => None,
        }
    }
}

fn button_id(flag: i64, what: Do) -> u32 {
    BUTTONS + flag.rem_euclid(BUTTON_IDS) as u32 * 16 + what as u32
}

fn row_id(flag: i64) -> u32 {
    ROWS + flag.rem_euclid(ROW_IDS) as u32
}

#[derive(Clone, PartialEq, Debug)]
struct Button {
    id: u32,
    label: &'static str,
    /// For a screen reader.
    name: String,
    enabled: bool,
}

/// One thing in an entry. All of them are measured before the ground is drawn.
#[derive(Clone, PartialEq, Debug)]
enum Part {
    /// Everything that comes from the AI: who, how bad, why, what it saw, what it would do.
    Ai {
        who: String,
        level: Level,
        reason: String,
        evidence: Vec<String>,
        suggests: &'static str,
    },
    Head(&'static str),
    /// Our own word on it, and whether it is a warning.
    Verdict(String, bool),
    Fact(&'static str, String, Option<Button>),
    /// Side by side; a group stays together. The first are the ones that do something.
    Buttons(Vec<Vec<Button>>, Line),
    Hint(String),
}

/// How a line of buttons looks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Line {
    /// Decisions.
    Full,
    /// What only shows something.
    Quiet,
}

type Card = Vec<(Part, f32)>;

const REASON: Font = TEXT;
const AI_PAD: f32 = 12.0;

impl Part {
    /// Space above it.
    fn gap(&self) -> f32 {
        match self {
            Part::Ai { .. } => 4.0,
            Part::Head(_) => 20.0,
            Part::Verdict(..) => 4.0,
            Part::Fact(..) => 4.0,
            Part::Buttons(_, Line::Full) => 20.0,
            Part::Buttons(_, Line::Quiet) => 8.0,
            Part::Hint(_) => 10.0,
        }
    }

    /// Draws it into `r`, whose height does not count, or only measures it. Returns its height.
    fn draw(&self, g: &mut Gfx, ui: Option<&mut Ui>, id: u32, r: Rect, t: &Theme) -> f32 {
        let ink = |c| ui.is_some().then_some(c);
        let (text, gray) = (ink(t.text), ink(t.text_secondary));
        match self {
            Part::Ai {
                who,
                level,
                reason,
                evidence,
                suggests,
            } => {
                let inner = rect(
                    r.x + AI_PAD + 4.0,
                    r.y + AI_PAD,
                    r.w - 2.0 * AI_PAD - 4.0,
                    0.0,
                );
                let mut y = inner.y + 20.0 + 8.0;
                let mut all = format!("{who}: {}. {reason}", level_name(*level));
                // Measured first, as the ground lies under it.
                let mut h = 28.0 + g.paragraph(reason, (0.0, 0.0), inner.w, REASON, None);
                let points = |g: &mut Gfx, s: &str| {
                    g.paragraph(s, (0.0, 0.0), inner.w - 16.0, SMALL, None) + 4.0
                };
                if !evidence.is_empty() {
                    h += 6.0 + evidence.iter().map(|s| points(g, s)).sum::<f32>();
                }
                if !suggests.is_empty() {
                    h += 26.0;
                }
                h += 2.0 * AI_PAD;
                let Some(ui) = ui else { return h };
                let ground = rect(r.x, r.y, r.w, h);
                g.rrect(ground, 8.0, Some(faded(t.accent, 0.08)), edge(t));
                let bar = rect(r.x, r.y + 8.0, 3.0, h - 16.0);
                g.rrect(bar, 1.5, Some(t.accent), None);
                let tag_w = parts::mark_width(g, level_name(*level));
                let line = rect(inner.x, inner.y, inner.w - tag_w - 8.0, 20.0);
                g.text(who, line, HEADING, t.text, Align::Left);
                let at = (inner.x + inner.w - tag_w, inner.y + 10.0);
                draw_level(g, at, *level, t);
                y += g.paragraph(reason, (inner.x, y), inner.w, REASON, text);
                if !evidence.is_empty() {
                    y += 6.0;
                    all += " It saw: ";
                }
                for s in evidence {
                    let dot = rect(inner.x + 4.0, y + 7.0, 4.0, 4.0);
                    g.rrect(dot, 2.0, Some(t.text_secondary), None);
                    let x = inner.x + 16.0;
                    y += g.paragraph(s, (x, y), inner.w - 16.0, SMALL, text) + 4.0;
                    all += s;
                    all += ". ";
                }
                if !suggests.is_empty() {
                    let at = rect(inner.x, y + 6.0, inner.w, 20.0);
                    g.text(suggests, at, SMALL, t.text_secondary, Align::Left);
                    all += " ";
                    all += suggests;
                }
                ui.add(Widget::new(id, Role::Text, ground, all));
                h
            }
            Part::Head(name) => {
                if let Some(ui) = ui {
                    kit::heading(g, ui, id, rect(r.x, r.y, r.w, 20.0), name, t);
                }
                24.0
            }
            Part::Verdict(words, warns) => {
                let w = r.w - INDENT;
                let h = g.paragraph(words, (r.x + INDENT, r.y), w, NAME, text);
                if let Some(ui) = ui {
                    let icon = if *warns {
                        "danger_triangle"
                    } else {
                        "info_circle"
                    };
                    g.icon(icon, rect(r.x, r.y + 1.0, 18.0, 18.0), t.text);
                    let at = rect(r.x, r.y, r.w, h);
                    ui.add(Widget::new(id, Role::Text, at, words.clone()));
                }
                h + 4.0
            }
            Part::Fact(label, value, button) => {
                let button_w = match button {
                    Some(b) => parts::plain_width(g, b.label),
                    None => 0.0,
                };
                let x = r.x + LABEL_W;
                let w = (r.w - LABEL_W - button_w).max(40.0);
                // One line stands in the middle of its button.
                let top = if button.is_some() { 5.0 } else { 0.0 };
                let h = g.paragraph(value, (x, r.y + top), w - 8.0, SMALL, text);
                if let Some(ui) = ui {
                    let at = rect(r.x, r.y + top, LABEL_W - 8.0, 18.0);
                    g.text(label, at, SMALL, t.text_secondary, Align::Left);
                    let at = rect(r.x, r.y + top, r.w - button_w, h);
                    ui.add(Widget::new(id, Role::Text, at, format!("{label}: {value}")));
                    if let Some(b) = button {
                        let at = rect(r.x + r.w - button_w, r.y, button_w, 28.0);
                        let name = b.name.clone();
                        parts::plain(g, ui, b.id, at, b.label, None, name, t);
                    }
                }
                match button {
                    Some(_) => (h + 10.0).max(28.0),
                    None => h,
                }
            }
            Part::Buttons(groups, line) => {
                let width = |g: &mut Gfx, b: &Button| match line {
                    Line::Full => kit::button_width(g, b.label),
                    Line::Quiet => parts::plain_width(g, b.label),
                };
                let high = if *line == Line::Full { 32.0 } else { 28.0 };
                let sizes: Vec<Vec<f32>> = groups
                    .iter()
                    .map(|all| all.iter().map(|b| width(g, b)).collect())
                    .collect();
                let wide = |s: &[f32]| s.iter().sum::<f32>() + 8.0 * (s.len().max(1) - 1) as f32;
                let gaps = APART * (groups.len().max(1) - 1) as f32;
                let one_line = sizes.iter().map(|s| wide(s)).sum::<f32>() + gaps <= r.w;
                // The words of a quiet button stand in line with the rest.
                let r = match line {
                    Line::Full => r,
                    Line::Quiet => rect(r.x - 8.0, r.y, r.w + 8.0, r.h),
                };
                let (mut x, mut y) = (r.x, r.y);
                let mut ui = ui;
                for (i, (all, sizes)) in groups.iter().zip(&sizes).enumerate() {
                    if i > 0 && one_line {
                        x += APART - 8.0;
                    } else if i > 0 {
                        (x, y) = (r.x, y + high + 8.0);
                    }
                    for (b, w) in all.iter().zip(sizes) {
                        if x > r.x && x + w > r.x + r.w {
                            (x, y) = (r.x, y + high + 8.0);
                        }
                        let at = rect(x, y, *w, high);
                        if let Some(ui) = ui.as_deref_mut() {
                            match line {
                                Line::Full => {
                                    let plain = Look::Plain;
                                    kit::button(g, ui, b.id, at, b.label, plain, b.enabled, t);
                                    if let Some(w) = ui.widgets.last_mut() {
                                        w.name.clone_from(&b.name);
                                    }
                                }
                                Line::Quiet => {
                                    let name = b.name.clone();
                                    parts::plain(g, ui, b.id, at, b.label, None, name, t);
                                }
                            }
                        }
                        x += w + 8.0;
                    }
                }
                y + high - r.y
            }
            Part::Hint(words) => {
                let h = g.paragraph(words, (r.x, r.y), r.w, SMALL, gray);
                if let Some(ui) = ui {
                    let at = rect(r.x, r.y, r.w, h);
                    ui.add(Widget::new(id, Role::Text, at, words.clone()));
                }
                h
            }
        }
    }

    fn has(&self, id: u32) -> bool {
        match self {
            Part::Fact(_, _, Some(b)) => b.id == id,
            Part::Buttons(all, _) => all.iter().flatten().any(|b| b.id == id),
            _ => false,
        }
    }
}

/// How bad the AI finds it. Red is only for the worst.
fn draw_level(g: &mut Gfx, at: (f32, f32), level: Level, t: &Theme) -> f32 {
    let name = level_name(level);
    match level {
        Level::Look => parts::mark(g, at, name, t),
        Level::Suspicious => kit::tag(g, at, name, (t.unsigned, t.on_unsigned), t),
        Level::Dangerous if high_contrast_theme(t) => parts::mark(g, at, name, t),
        Level::Dangerous => kit::tag(g, at, name, (t.clear_all, t.on_clear_all), t),
    }
}

// --- The page ---

/// What is stored.
#[derive(Clone, Default, PartialEq, Debug)]
struct Stored {
    flags: Vec<Flag>,
    clients: Vec<Client>,
}

/// The answer to the request with the same number in `asked`.
enum Got {
    Stored(u64, Stored),
    Seen(u64, Seen),
}

/// What a request was for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ask {
    /// With `flags_gen` at that time.
    Stored(u32),
    Look,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Section {
    Waiting,
    Later,
    Decided,
}

/// What stands on the page, from top to bottom.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Item {
    Heading(Section, usize),
    /// Place in `clients`.
    Client(usize),
    /// Place in `flags`.
    Flag(usize),
}

struct Placed {
    item: Item,
    top: f32,
    /// Of the row alone, without `card`.
    row_h: f32,
    /// What stands below the row, or all of a client.
    card: Card,
    h: f32,
}

struct Notifications {
    shared: Arc<Shared>,
    flags: Vec<Flag>,
    /// Those that wait for a yes.
    clients: Vec<Client>,
    /// Name of every client, by its ID.
    names: Vec<(i64, String)>,
    /// `flags_gen` that `flags` belong to.
    loaded: Option<u32>,
    /// Request ID, our own number for it, and what it is.
    asked: Vec<(u64, u64, Ask)>,
    turn: u64,
    failed: bool,
    /// Nothing is asked before the next tick, after a failure.
    hold: bool,
    /// There is something newer than `loaded` says.
    stale: bool,
    /// Nobody has looked at the page meanwhile, so it may be put in order.
    fresh: bool,
    from: Receiver<Got>,
    to: Sender<Got>,
    /// The entry that shows everything, and what a look at its file has found.
    open: Option<i64>,
    seen: Option<Seen>,
    /// What to do with the open entry once its file has been read again.
    acting: Option<Verb>,
    /// The client the user has allowed, as it was on the screen.
    allowing: Option<Client>,
    /// The copy button that was used, and for how many ticks it says so.
    copied: Option<(u32, u8)>,
    message: String,
    /// Ticks since the page was last drawn.
    unseen: u32,
    scroll: Scroll,
    view: Rect,
    focus: Option<u32>,
    grab: Option<u32>,
    /// The widget to scroll to.
    reveal: Option<u32>,
    clock: Clock,
    out: Vec<Cmd>,
}

impl Notifications {
    fn new(shared: &Arc<Shared>) -> Notifications {
        let (to, from) = channel();
        Notifications {
            shared: shared.clone(),
            flags: Vec::new(),
            clients: Vec::new(),
            names: Vec::new(),
            loaded: None,
            asked: Vec::new(),
            turn: 0,
            stale: false,
            fresh: true,
            failed: false,
            hold: false,
            from,
            to,
            open: None,
            seen: None,
            acting: None,
            allowing: None,
            copied: None,
            message: String::new(),
            unseen: 0,
            scroll: Scroll::default(),
            view: Rect::default(),
            focus: None,
            grab: None,
            reveal: None,
            clock: Clock::now(),
            out: Vec::new(),
        }
    }

    // --- Data ---

    fn load(&mut self) {
        let gen = self.shared.flags_gen.load(Relaxed);
        let asking = self.asked.iter().any(|a| matches!(a.2, Ask::Stored(_)));
        if self.hold || asking || self.loaded == Some(gen) && !self.stale {
            return;
        }
        self.stale = false;
        self.turn += 1;
        let turn = self.turn;
        let id = if cfg!(test) {
            // The tests answer themselves.
            Some(Shared::new_id(OWNER))
        } else {
            let to = self.to.clone();
            let job = Box::new(move |db: &mut crate::db::Db| {
                let stored = Stored {
                    flags: flags::list(db.conn())?,
                    clients: crate::ai::clients::list(db.conn())?,
                };
                let _ = to.send(Got::Stored(turn, stored));
                Ok(Reply::Done)
            });
            self.shared.ask_db(OWNER, job)
        };
        match id {
            Some(id) => self.asked.push((id, turn, Ask::Stored(gen))),
            None => (self.failed, self.hold) = (true, true),
        }
    }

    /// What was sent to the writer just now is in the answer to the next question.
    fn load_again(&mut self) {
        self.asked.retain(|a| !matches!(a.2, Ask::Stored(_)));
        self.stale = true;
        self.load();
    }

    fn take_stored(&mut self, new: Stored) {
        // Nothing moves while somebody looks: what waits keeps its place, and new ones follow.
        let old: Vec<i64> = match take(&mut self.fresh) || self.unseen > 1 {
            true => Vec::new(),
            false => self.flags.iter().map(|f| f.id).collect(),
        };
        self.names = new
            .clients
            .iter()
            .map(|c| (c.id, clean(&c.name, 60)))
            .collect();
        let asks = |c: &Client| c.state == ClientState::Asked;
        self.clients = new.clients.into_iter().filter(asks).collect();
        self.flags = new.flags;
        for f in &mut self.flags {
            f.reason = clean(&f.reason, 600);
            f.evidence = f.evidence.iter().map(|s| clean(s, 200)).collect();
            f.evidence.retain(|s| !s.is_empty());
            f.subject.name = clean(&f.subject.name, NAME_MAX);
            if f.subject.name.is_empty() {
                f.subject.name = "Without a name".into();
            }
        }
        self.flags.sort_by_cached_key(|f| {
            let place = old.iter().position(|id| *id == f.id);
            match f.state {
                // The worst first, and of those the newest.
                FlagState::Waiting => (0, place.unwrap_or(old.len()), 9 - f.level as i64, -f.made),
                FlagState::Later => (1, 0, 0, -f.made),
                _ => (2, 0, 0, -f.decided.unwrap_or(f.made)),
            }
        });
        if self.open.is_some_and(|id| self.flag(id).is_none()) {
            self.show(None);
        }
        if self.open.is_none() && old.is_empty() {
            self.show_first();
        }
        if let Some(shown) = self.allowing.take() {
            match self.clients.iter().find(|c| c.id == shown.id) {
                Some(now) if same_caller(now, &shown) => self.choose(Choice::Allow(shown.id)),
                _ => {
                    self.message = "Another program has come with this key meanwhile, so nothing \
                                    was allowed. Look at it again."
                        .into();
                }
            }
        }
    }

    fn flag(&self, id: i64) -> Option<&Flag> {
        self.flags.iter().find(|f| f.id == id)
    }

    fn opened(&self) -> Option<&Flag> {
        self.open.and_then(|id| self.flag(id))
    }

    fn show(&mut self, id: Option<i64>) {
        if self.open == id {
            return;
        }
        (self.open, self.seen, self.acting) = (id, None, None);
        self.asked.retain(|a| a.2 != Ask::Look);
        if self.opened().is_some_and(|f| f.subject.path.is_some()) {
            self.look();
        }
    }

    fn show_first(&mut self) {
        let waits = self.flags.first().filter(|f| f.state == FlagState::Waiting);
        // What asks to be let in comes first.
        if let Some(id) = waits.map(|f| f.id).filter(|_| self.clients.is_empty()) {
            self.show(Some(id));
        }
    }

    /// Reads the file of the open entry.
    fn look(&mut self) {
        let Some(flag) = self.opened().cloned() else {
            return;
        };
        let id = Shared::new_id(OWNER);
        self.turn += 1;
        let turn = self.turn;
        self.asked.retain(|a| a.2 != Ask::Look);
        self.asked.push((id, turn, Ask::Look));
        if cfg!(test) {
            return;
        }
        let to = self.to.clone();
        self.shared.work(id, move || {
            let _ = to.send(Got::Seen(turn, look(&flag)));
            Reply::Done
        });
    }

    fn take_seen(&mut self, seen: Seen) {
        if self.open != Some(seen.flag) {
            return;
        }
        let changed = seen.file == File::Changed;
        self.seen = Some(seen);
        let app = self.opened().and_then(app_of);
        if let (Some(flag), Some(app), Some(verb)) = (self.open, app, self.acting.take()) {
            self.out.push(Cmd::ActFor {
                flag,
                app,
                verb,
                changed,
            });
        }
    }

    // --- Actions ---

    fn choose(&mut self, choice: Choice) {
        decide(&self.shared, choice.clone());
        match choice {
            Choice::Flag(id, state, _) => {
                let next = self.neighbor(id);
                let now = unix_now();
                if let Some(f) = self.flags.iter_mut().find(|f| f.id == id) {
                    // As it is stored. The answer to `load_again` puts it into its place.
                    let done = matches!(state, FlagState::Kept | FlagState::Acted);
                    (f.state, f.verb) = (state, None);
                    f.decided = done.then_some(now);
                }
                let place = |f: &Flag| match f.state {
                    FlagState::Waiting => 0,
                    FlagState::Later => 1,
                    _ => 2,
                };
                self.flags.sort_by_key(place);
                if state == FlagState::Waiting {
                    self.reveal = Some(row_id(id));
                } else {
                    self.show(None);
                    self.grab = Some(next);
                }
            }
            Choice::Allow(id) | Choice::Refuse(id) | Choice::Remove(id) => {
                self.clients.retain(|c| c.id != id);
                self.grab = Some(self.flags.first().map_or(YOUR_AI, |f| row_id(f.id)));
            }
        }
        self.load_again();
    }

    /// What gets the focus when the entry `id` goes away.
    fn neighbor(&self, id: i64) -> u32 {
        let waits = |f: &&Flag| f.state == FlagState::Waiting && f.id != id;
        let at = self.flags.iter().position(|f| f.id == id).unwrap_or(0);
        let after = self.flags[at.min(self.flags.len())..].iter().find(waits);
        let next = after.or_else(|| self.flags.iter().find(waits));
        next.map_or(YOUR_AI, |f| row_id(f.id))
    }

    fn act(&mut self, action: u32) -> bool {
        self.message.clear();
        match action {
            YOUR_AI | SETUP => self.out.push(Cmd::Open(Panel::Ai)),
            ROWS.. => {
                let row = self.flags.iter().find(|f| row_id(f.id) == action);
                let Some(id) = row.map(|f| f.id) else {
                    return false;
                };
                let id = (self.open != Some(id)).then_some(id);
                self.show(id);
                self.reveal = Some(action);
            }
            BUTTONS.. => {
                let what = DOS.get((action % 16) as usize).copied();
                let mine = |f: &&Flag| what.is_some_and(|w| button_id(f.id, w) == action);
                let (Some(what), Some(f)) = (what, self.opened().filter(mine).cloned()) else {
                    return false;
                };
                self.press(what, &f, action);
            }
            CLIENTS.. => {
                let n = action - CLIENTS;
                let asks = self
                    .clients
                    .iter()
                    .find(|c| client_id(c.id, n % 32) == action);
                let Some(client) = asks.cloned() else {
                    return false;
                };
                match n % 32 {
                    // Only for the program that was on the screen: another may have come since.
                    ALLOW => {
                        self.allowing = Some(client);
                        self.load_again();
                    }
                    REFUSE => self.choose(Choice::Refuse(client.id)),
                    SEES => self.out.push(Cmd::Open(Panel::Ai)),
                    _ => return false,
                }
            }
            _ => return false,
        }
        true
    }

    fn press(&mut self, what: Do, f: &Flag, id: u32) {
        let flag = |state| Choice::Flag(f.id, state, None);
        match what {
            Do::End | Do::Disable | Do::Block => {
                self.acting = what.verb();
                self.look();
            }
            // Taking back needs no look at the file.
            Do::Enable | Do::Unblock => {
                if let (Some(app), Some(verb)) = (app_of(f), what.verb()) {
                    self.out.push(Cmd::ActFor {
                        flag: f.id,
                        app,
                        verb,
                        changed: false,
                    });
                }
            }
            Do::Keep => self.choose(flag(FlagState::Kept)),
            Do::Later => self.choose(flag(FlagState::Later)),
            Do::Again => self.choose(flag(FlagState::Waiting)),
            Do::Done => self.choose(flag(FlagState::Acted)),
            Do::Show => {
                let name = f.subject.name.clone();
                self.out.push(Cmd::Find(f.about.clone(), name));
            }
            Do::Event => {
                if let About::Event(event) = f.about {
                    self.out.push(Cmd::Open(Panel::Event(event)));
                }
            }
            Do::Details => {
                let app = f.subject.app.map(|app| Cmd::Open(Panel::App(app)));
                self.out.extend(app);
            }
            Do::Events => {
                let app = f.subject.app.map(|app| Cmd::Filter(Page::Events, app));
                self.out.extend(app);
            }
            Do::CopyPath | Do::CopyHash => {
                let text = match what {
                    Do::CopyPath => f.subject.path.clone(),
                    _ => self.hash(f).map(|h| hex(&h)),
                };
                if actions::copy(&text.unwrap_or_default()) {
                    self.copied = Some((id, 3));
                } else {
                    self.message = "It was not copied: another program is using the clipboard. \
                                    Try again."
                        .into();
                }
            }
        }
    }

    /// Of the file as it is now, or as it was when it was flagged.
    fn hash(&self, f: &Flag) -> Option<[u8; 32]> {
        let now = self.seen.as_ref().and_then(|s| s.sha256);
        now.or(f.subject.sha256)
    }

    // --- What an entry says ---

    fn button(&self, f: &Flag, what: Do, name: impl Into<String>, enabled: bool) -> Button {
        let id = button_id(f.id, what);
        let copied = self.copied.is_some_and(|c| c.0 == id);
        Button {
            id,
            label: if copied { "Copied" } else { what.label() },
            name: match copied {
                true => "Copied".into(),
                false => name.into(),
            },
            enabled,
        }
    }

    /// The file of the open entry is being read.
    fn looking(&self) -> bool {
        self.asked.iter().any(|a| a.2 == Ask::Look)
    }

    fn card(&self, f: &Flag) -> Vec<Part> {
        let name = &f.subject.name;
        let client = self.names.iter().find(|n| n.0 == f.client);
        let who = match client {
            Some((_, client)) => format!("From your AI, {client}"),
            None => "From your AI".into(),
        };
        let mut out = vec![
            Part::Ai {
                who,
                level: f.level,
                reason: f.reason.clone(),
                evidence: f.evidence.clone(),
                suggests: suggestion(f.suggest),
            },
            Part::Head("What Task Control knows"),
        ];
        self.own_facts(f, &mut out);
        let mut quiet = Vec::new();
        if matches!(f.about, About::Event(_)) {
            quiet.push(self.button(f, Do::Event, "Open event", true));
        }
        if f.subject.app.is_some() {
            quiet.push(self.button(f, Do::Details, format!("Details of {name}"), true));
            quiet.push(self.button(f, Do::Events, format!("Events of {name}"), true));
        }
        if !quiet.is_empty() {
            out.push(Part::Buttons(vec![quiet], Line::Quiet));
        }
        self.choices(f, &mut out);
        out
    }

    fn own_facts(&self, f: &Flag, out: &mut Vec<Part>) {
        let known = f
            .subject
            .app
            .and_then(|app| lock(&self.shared.apps).meta(app).cloned());
        let app = app_of(f);
        let path = f.subject.path.clone().unwrap_or_default();
        let mut meta = known.clone().unwrap_or_default();
        if app.is_none() || known.is_none() {
            meta.path.clone_from(&path);
        }
        let seen = self.seen.as_ref();
        if let Some(seen) = seen.filter(|s| s.sign != Sign::Unknown) {
            (meta.sign, meta.signer) = (seen.sign, seen.signer.clone());
        }
        let file = seen.map(|s| s.file);
        // Of a file that is gone and never was checked there is nothing to say.
        let blank = meta.path.is_empty() || file == Some(File::Gone) && meta.sign == Sign::Unknown;
        if let About::Event(_) = f.about {
            // The app is only what the event belongs to, such as the browser of an extension.
            let what = event_kind(f).map_or("", |k| k.about());
            if !what.is_empty() {
                out.push(Part::Verdict(what.into(), false));
            }
            if let Some(meta) = &known {
                let by = meta.by();
                let text = match by.is_empty() {
                    true => meta.name.clone(),
                    false => format!("{}, {by}", meta.name),
                };
                out.push(Part::Fact("App", clean(&text, NAME_MAX), None));
            }
        } else if !blank {
            let state = app.and_then(|app| lock(&self.shared.rules).apps.get(&app)?.guard);
            let guard = guard_of(&meta, true).or(state).filter(|_| app.is_some());
            let (words, warns) = match seen {
                None if meta.sign == Sign::Unknown && guard.is_none() && self.looking() => {
                    ("Reading its file\u{2026}".into(), false)
                }
                _ => verdict(&meta, guard, app.is_some()),
            };
            out.push(Part::Verdict(words, warns));
        }
        match file {
            Some(File::Changed) => out.push(Part::Verdict(actions::CHANGED.into(), true)),
            Some(File::Gone) => out.push(Part::Verdict("The file is gone.".into(), true)),
            _ => {}
        }
        if let Some(app) = app {
            let running = lock(&self.shared.live)
                .procs
                .values()
                .filter(|a| **a == app)
                .count();
            let text = match running {
                0 => "Not now".into(),
                1 => "Yes, 1 process".into(),
                n => format!("Yes, {n} processes"),
            };
            out.push(Part::Fact("Running", text, None));
            let rules = lock(&self.shared.rules)
                .apps
                .get(&app)
                .cloned()
                .unwrap_or_default();
            let force: Vec<&str> = [
                (rules.disabled == Some(true), "Disabled"),
                (rules.blocked == Some(true), "Network blocked"),
            ]
            .into_iter()
            .filter(|r| r.0)
            .map(|r| r.1)
            .collect();
            if !force.is_empty() {
                out.push(Part::Fact("Your rules", force.join(", "), None));
            }
            if meta.first_seen > 0 {
                let day = self.clock.day_of(meta.first_seen);
                out.push(Part::Fact("First seen", day, None));
            }
            let starts = match seen.map(|s| s.starts) {
                None if self.looking() => "Reading\u{2026}",
                Some(Some(true)) => "Yes",
                Some(Some(false)) => "No",
                _ => "Not known",
            };
            out.push(Part::Fact("Starts with Windows", starts.into(), None));
            let last = lock(&self.shared.activity).get(&app).copied();
            let last = self.has_used(last.unwrap_or_default());
            out.push(Part::Fact("Has used", last, None));
        }
        if !path.is_empty() {
            let copy = self.button(f, Do::CopyPath, "Copy path", true);
            out.push(Part::Fact("File", clean(&path, PATH_MAX), Some(copy)));
        } else if app.is_some() {
            out.push(Part::Fact("File", "Not known".into(), None));
        }
        if let Some(hash) = self.hash(f) {
            let copy = self.button(f, Do::CopyHash, "Copy SHA-256 hash", true);
            let short = format!("{}\u{2026}", hex(&hash[..12]));
            out.push(Part::Fact("SHA-256", short, Some(copy)));
        }
        if file == Some(File::Unknown) {
            out.push(Part::Fact("Changed since", "Not known".into(), None));
        }
    }

    /// `Network now, Microphone yesterday`.
    fn has_used(&self, last: [i64; 4]) -> String {
        let now = unix_now();
        let all = last.into_iter().zip(ACTIVITIES);
        let all = all.filter_map(|(last, (_, name))| match used(last, now) {
            Used::Never => None,
            Used::Now => Some(format!("{name}: now")),
            _ => Some(format!(
                "{name}: {}",
                self.clock.day_of(last).to_lowercase()
            )),
        });
        let all: Vec<String> = all.collect();
        match all.is_empty() {
            true => "No network, microphone, camera or location so far".into(),
            false => all.join(", "),
        }
    }

    fn choices(&self, f: &Flag, out: &mut Vec<Part>) {
        let name = &f.subject.name;
        let of = |what: Do| self.button(f, what, format!("{}: {name}", what.label()), true);
        let app = app_of(f);
        let rules = app.and_then(|app| lock(&self.shared.rules).apps.get(&app).cloned());
        let rules = rules.unwrap_or_default();
        if matches!(f.state, FlagState::Kept | FlagState::Acted) {
            let mut all = Vec::new();
            match f.verb {
                Some(Suggest::Disable) if rules.disabled == Some(true) => all.push(of(Do::Enable)),
                Some(Suggest::Block) if rules.blocked == Some(true) => all.push(of(Do::Unblock)),
                _ => {}
            }
            let back = !all.is_empty();
            all.push(of(Do::Again));
            out.push(Part::Buttons(vec![all], Line::Full));
            out.push(Part::Hint(match (f.state, f.verb) {
                (FlagState::Kept, _) => {
                    "You kept this. Your AI can flag it again only when something about it has changed \
                     or cannot be checked."
                        .into()
                }
                (_, Some(Suggest::End)) => {
                    "You ended this. That cannot be taken back; start it again if you need it."
                        .into()
                }
                _ if back => "After you take it back, this waits again.".into(),
                _ => "Decide again puts it back to what waits.".into(),
            }));
            return;
        }
        let gone = self.seen.as_ref().is_some_and(|s| s.file == File::Gone);
        let leave = |later: bool| {
            let mut all = vec![of(Do::Keep)];
            if later && f.state == FlagState::Waiting && !gone {
                all.push(of(Do::Later));
            }
            all
        };
        let this = match f.about {
            About::App(_) => " for this file",
            _ => "",
        };
        let keep = format!("Keep leaves it alone and remembers that{this}.");
        let hint = match f.state {
            _ if gone => "Keep leaves it as it is and moves this to Decided.".into(),
            FlagState::Later => keep,
            _ => format!("{keep} Later puts it aside, without another reminder."),
        };
        let Some(app) = app else {
            let (show, words) = match f.about {
                About::Startup(_) => (true, "You can switch it off in System."),
                About::Service(_) => (true, "In System you see what it does, and can stop it."),
                About::Driver(_) => (
                    true,
                    "Task Control removes no drivers, as that can keep Windows from starting. If \
                     you do not want it, uninstall the program it came with.",
                ),
                _ => match event_kind(f) {
                    Some(k) if k.group() == Group::Browser => {
                        (false, "An extension is removed in the browser itself.")
                    }
                    Some(Kind::Hosts) => (false, "Task Control does not change the hosts file."),
                    _ => (false, ""),
                },
            };
            let mut act = Vec::new();
            if show {
                act.push(of(Do::Show));
            }
            act.push(of(Do::Done));
            out.push(Part::Buttons(vec![act, leave(true)], Line::Full));
            let words = match words {
                "" => hint,
                words => format!("{words}\n{hint}"),
            };
            out.push(Part::Hint(words));
            return;
        };
        let mut act = Vec::new();
        let mut whys: Vec<(&str, String)> = Vec::new();
        for what in [Do::End, Do::Disable, Do::Block] {
            let Some(verb) = what.verb() else { continue };
            let why = actions::why_not(&self.shared, app, verb);
            // A file that is gone cannot start again, but what runs of it can be ended.
            if gone && (what != Do::End || why.is_some()) {
                continue;
            }
            let why = why.or_else(|| match what {
                Do::Disable if rules.disabled == Some(true) => Some("It is disabled".into()),
                Do::Block if rules.blocked == Some(true) => Some("It is blocked".into()),
                _ => None,
            });
            let mut b = of(what);
            b.enabled = why.is_none() && self.acting.is_none();
            if let Some(why) = why {
                b.name = format!("{}, not possible: {why}", b.name);
                whys.push((what.label(), why));
            }
            act.push(b);
        }
        let mut groups = vec![act, leave(true)];
        groups.retain(|all| !all.is_empty());
        out.push(Part::Buttons(groups, Line::Full));
        let mut words = Vec::new();
        if self.acting.is_some() {
            words.push("Reading the file once more\u{2026}".to_string());
        }
        // Protected in every way is said once.
        if whys.len() == 3 && whys.iter().all(|w| w.1 == whys[0].1) {
            let why = &whys[0].1;
            words.push(format!("Cannot be ended, disabled or blocked. {why}."));
        } else {
            words.extend(whys.iter().map(|(what, why)| format!("{what}: {why}.")));
        }
        words.push(hint);
        out.push(Part::Hint(words.join("\n")));
    }

    /// A client that wants to look for the first time, or from another program than before.
    fn client_card(&self, c: &Client) -> Vec<Part> {
        let id = |part| client_id(c.id, part);
        let button = |part, label: &'static str| Button {
            id: id(part),
            label,
            name: format!("{label}: {}", clean(&c.name, 60)),
            enabled: self.allowing.is_none(),
        };
        let signed = match (&c.signer, c.sha256) {
            (Some(by), _) => {
                let by = clean(by, 100);
                // PowerShell, Python and the like: whoever wrote the script has no signature.
                match c.path.as_deref().is_some_and(apps::runs_others) {
                    true => (
                        format!(
                            "The program is signed by {by}. But it runs what others give it, so \
                             that does not say who asks."
                        ),
                        true,
                    ),
                    false => (format!("The program is signed by {by}."), false),
                }
            }
            (None, Some(_)) => ("The program has no valid signature.".into(), true),
            (None, None) => ("The program could not be checked.".into(), true),
        };
        let path = match &c.path {
            Some(path) => clean(path, PATH_MAX),
            None => "Not known".into(),
        };
        vec![
            Part::Verdict(signed.0, signed.1),
            Part::Fact("Program", path, None),
            Part::Buttons(
                vec![vec![
                    button(ALLOW, "Allow"),
                    button(REFUSE, "Don't allow"),
                ]],
                Line::Full,
            ),
            Part::Hint(
                "It could then read what runs here and flag things for you. It can change nothing. \
                 Allow it only if this is the AI you have set up."
                    .into(),
            ),
            Part::Buttons(vec![vec![button(SEES, "What it can see")]], Line::Quiet),
        ]
    }

    // --- Layout ---

    fn items(&self) -> Vec<Item> {
        let mut out = Vec::new();
        for section in [Section::Waiting, Section::Later, Section::Decided] {
            let mine = |f: &Flag| match f.state {
                FlagState::Waiting => section == Section::Waiting,
                FlagState::Later => section == Section::Later,
                _ => section == Section::Decided,
            };
            let first = section == Section::Waiting;
            let asks = if first { self.clients.len() } else { 0 };
            let all: Vec<usize> = (0..self.flags.len())
                .filter(|i| mine(&self.flags[*i]))
                .collect();
            if asks + all.len() > 0 {
                out.push(Item::Heading(section, asks + all.len()));
            }
            out.extend((0..asks).map(Item::Client));
            out.extend(all.into_iter().map(Item::Flag));
        }
        out
    }

    /// Where everything stands for the width `w`, and how high all of it is.
    fn layout(&self, g: &mut Gfx, w: f32, t: &Theme) -> (Vec<Placed>, f32) {
        let mut top = 0.0;
        let mut out: Vec<Placed> = Vec::new();
        for item in self.items() {
            let (row_h, parts) = match item {
                Item::Heading(..) => {
                    top += if top > 0.0 { 12.0 } else { 0.0 };
                    (parts::ROW_H, Vec::new())
                }
                Item::Client(i) => (ROW_H - 8.0, self.client_card(&self.clients[i])),
                Item::Flag(i) => {
                    let f = &self.flags[i];
                    let decided = matches!(f.state, FlagState::Kept | FlagState::Acted);
                    let row_h = if decided || self.open == Some(f.id) {
                        44.0
                    } else {
                        ROW_H
                    };
                    match self.open == Some(f.id) {
                        true => (row_h, self.card(f)),
                        false => (row_h, Vec::new()),
                    }
                }
            };
            let mut h = row_h;
            let mut card = Vec::new();
            for part in parts {
                let high = part.draw(g, None, 0, rect(0.0, 0.0, w - INDENT - SIDE, 0.0), t);
                h += part.gap() + high;
                card.push((part, high));
            }
            if !card.is_empty() {
                h += PAD + 4.0;
            }
            out.push(Placed {
                item,
                top,
                row_h,
                card,
                h,
            });
            top += h;
        }
        (out, top + PAD)
    }

    /// Top and bottom of the widget `id`.
    fn place_of(&self, all: &[Placed], id: u32) -> Option<(f32, f32)> {
        for p in all {
            if let Item::Flag(i) = p.item {
                if row_id(self.flags[i].id) == id {
                    return Some((p.top, p.top + p.h));
                }
            }
            let mut y = p.top + p.row_h;
            for (part, h) in &p.card {
                y += part.gap();
                if part.has(id) {
                    return Some((y - 8.0, y + h + 8.0));
                }
                y += h;
            }
        }
        None
    }

    // --- Drawing ---

    fn draw_head(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let w = kit::button_width(g, "Your AI");
        let at = rect(r.x + r.w - w, r.y + 2.0, w, 28.0);
        kit::button(g, ui, YOUR_AI, at, "Your AI", Look::Plain, true, t);
        let waits = self.flags.iter().filter(|f| f.state == FlagState::Waiting);
        let text = match waits.count() + self.clients.len() {
            _ if self.loaded.is_none() && self.flags.is_empty() => String::new(),
            // Said where the rows would be.
            0 if self.flags.is_empty() => String::new(),
            0 => "Nothing waits for your decision".into(),
            1 => "One thing waits for your decision".into(),
            n => format!("{n} things wait for your decision"),
        };
        let mut y = r.y + parts::SEARCH_H;
        if !text.is_empty() {
            let line = rect(r.x, r.y, r.w - w - 12.0, parts::SEARCH_H);
            g.text(&text, line, font(16, 500), t.text, Align::Left);
            ui.add(Widget::new(HEAD, Role::Text, line, text));
        }
        if !self.message.is_empty() {
            let h = g.paragraph(&self.message, (r.x, y + 4.0), r.w, NAME, Some(t.text));
            let at = rect(r.x, y + 4.0, r.w, h);
            ui.add(Widget::new(MESSAGE, Role::Text, at, self.message.clone()));
            y += h + 8.0;
        }
        y + 4.0
    }

    /// What to say in place of the rows.
    fn note(&self) -> (&'static str, &'static str, Option<(u32, &'static str)>) {
        if self.failed && self.loaded.is_none() {
            return (
                "Alerts cannot be read now",
                "The history file cannot be used. This page tries again by itself.",
                None,
            );
        }
        if self.loaded.is_none() {
            return ("Reading\u{2026}", "", None);
        }
        if self.names.is_empty() {
            return (
                "Let your AI look for you",
                "Connect Claude or another AI. It can look at what runs on this PC and flag what \
                 seems wrong. What it flags waits here, and only you decide what happens.",
                Some((SETUP, "Set up your AI")),
            );
        }
        if !ai_panel::is_on(&self.shared) {
            return (
                "Nothing waits for your decision",
                "Your AI cannot look at this PC now: its access is switched off.",
                Some((SETUP, "Open Your AI")),
            );
        }
        (
            "Nothing waits for your decision",
            "Your AI has not flagged anything. What it flags waits here for you.",
            None,
        )
    }

    fn draw_flag(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, f: &Flag, t: &Theme) {
        let id = row_id(f.id);
        let open = self.open == Some(f.id);
        let decided = matches!(f.state, FlagState::Kept | FlagState::Acted);
        if !open {
            parts::ground(g, ui, id, r, false, t);
        }
        let (icon, kind) = sort_of(f);
        let line = match decided || open {
            true => r,
            false => rect(r.x, r.y + 7.0, r.w, 22.0),
        };
        // When it was flagged, or what became of it.
        let time = when(&self.clock, f.decided.filter(|_| decided).unwrap_or(f.made));
        let time_w = g.text_width(&time, SMALL).ceil() + 1.0;
        let at = rect(line.x + line.w - time_w, line.y, time_w, line.h);
        g.text(&time, at, SMALL, t.text_secondary, Align::Right);
        let mut end = at.x - 12.0;
        let became = outcome(f);
        if !became.is_empty() {
            let w = g.text_width(became, SMALL).ceil() + 1.0;
            let at = rect(end - w, line.y, w, line.h);
            g.text(became, at, SMALL, t.text, Align::Right);
            end -= w + 12.0;
        }
        let kind_w = match kind {
            "" => 0.0,
            kind => g.text_width(kind, SMALL).ceil() + 1.0,
        };
        let room = (end - line.x - if kind_w > 0.0 { kind_w + 8.0 } else { 0.0 }).max(40.0);
        let room = rect(line.x, line.y, room, line.h);
        let look = (font(14, if decided { 400 } else { 600 }), t.text);
        let path = f.subject.path.as_deref().unwrap_or_default();
        let x = match app_of(f) {
            Some(app) => parts::app(g, ui, room, (app, path, &f.subject.name), look, t),
            None => {
                let mid = line.y + line.h / 2.0;
                let at = rect(room.x, parts::snap(g, mid - 8.0), 16.0, 16.0);
                g.icon(icon, at, t.text);
                let w = g.text_width(&f.subject.name, look.0).ceil() + 1.0;
                let w = w.min(room.w - INDENT);
                let at = rect(room.x + INDENT, room.y, w, room.h);
                g.text(&f.subject.name, at, look.0, look.1, Align::Left);
                at.x + w
            }
        };
        if kind_w > 0.0 {
            let at = rect(x + 8.0, line.y, kind_w, line.h);
            g.text(kind, at, SMALL, t.text_secondary, Align::Left);
        }
        if !decided && !open {
            let y = r.y + 40.0;
            let x = draw_level(g, (r.x + INDENT, y), f.level, t) + 8.0;
            let text = format!("From your AI: {}", f.reason);
            let at = rect(x, y - 10.0, (r.x + r.w - x).max(0.0), 20.0);
            g.text(&text, at, SMALL, t.text_secondary, Align::Left);
        }
        let mut spoken = f.subject.name.clone();
        for part in [kind, became] {
            if !part.is_empty() {
                spoken += ", ";
                spoken += part;
            }
        }
        spoken += &format!(", {time}");
        if !decided {
            let level = level_name(f.level);
            spoken += &format!(", from your AI: {level}. {}", f.reason);
        }
        let at = if open { r } else { parts::row(r) };
        ui.add(Widget {
            action: id,
            selected: open,
            ..Widget::new(id, Role::ListItem, at, spoken)
        });
        if let Some(w) = ui.widgets.last_mut() {
            w.expanded = Some(open); // `add` takes it for that of a menu
        }
    }

    fn draw_client(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, c: &Client, t: &Theme) {
        let time = when(&self.clock, c.last.unwrap_or(c.made));
        let time_w = g.text_width(&time, SMALL).ceil() + 1.0;
        let at = rect(r.x + r.w - time_w, r.y, time_w, r.h);
        g.text(&time, at, SMALL, t.text_secondary, Align::Right);
        let mid = r.y + r.h / 2.0;
        g.icon("user", rect(r.x, mid - 9.0, 18.0, 18.0), t.text);
        let text = format!("{} wants to look at this PC", clean(&c.name, 60));
        let line = rect(r.x + INDENT, r.y, at.x - 12.0 - r.x - INDENT, r.h);
        g.text(&text, line, font(14, 600), t.text, Align::Left);
        let id = client_id(c.id, CLIENT_TEXTS);
        ui.add(Widget::new(id, Role::Text, r, format!("{text}, {time}")));
    }

    fn draw_items(&self, g: &mut Gfx, ui: &mut Ui, all: &[Placed], t: &Theme) {
        let view = self.view;
        let off = view.y - self.scroll.y;
        for p in all {
            let y = parts::snap(g, p.top + off);
            if y + p.h <= view.y {
                continue;
            }
            if y >= view.y + view.h {
                break;
            }
            let side = if p.card.is_empty() { 0.0 } else { SIDE };
            let row = rect(view.x, y, view.w - side, p.row_h);
            if !p.card.is_empty() {
                let at = rect(
                    view.x - parts::BLEED,
                    y,
                    view.w + parts::BLEED + 5.0,
                    p.h - 4.0,
                );
                g.rrect(at, 12.0, Some(faded(t.text, 0.04)), edge(t));
            }
            let texts = match p.item {
                Item::Heading(section, n) => {
                    let name = match section {
                        Section::Waiting => "Waiting",
                        Section::Later => "Later",
                        Section::Decided => "Decided",
                    };
                    parts::group(g, row, name, &n.to_string(), t);
                    let id = GROUPS + section as u32;
                    ui.add(Widget::new(id, Role::Text, row, format!("{name}, {n}")));
                    continue;
                }
                Item::Client(i) => {
                    let c = &self.clients[i];
                    self.draw_client(g, ui, row, c, t);
                    client_id(c.id, CLIENT_TEXTS + 1)
                }
                Item::Flag(i) => {
                    self.draw_flag(g, ui, row, &self.flags[i], t);
                    TEXTS
                }
            };
            let mut y = y + p.row_h;
            for ((part, h), id) in p.card.iter().zip(texts..) {
                y += part.gap();
                let at = rect(view.x + INDENT, y, view.w - INDENT - SIDE, 0.0);
                part.draw(g, Some(ui), id, at, t);
                y += h;
            }
        }
    }

    // --- Keys ---

    fn key(&mut self, vk: VIRTUAL_KEY) -> bool {
        let rows: Vec<u32> = self.flags.iter().map(|f| row_id(f.id)).collect();
        let on_page = self.focus.is_none_or(|id| id >> 28 == IDS >> 28);
        let here = rows.iter().position(|id| Some(*id) == self.focus);
        let to = match (vk, here) {
            _ if !on_page => return false,
            (VK_DOWN, Some(i)) => (i + 1).min(rows.len() - 1),
            (VK_UP, Some(i)) => i.saturating_sub(1),
            (VK_HOME, Some(_)) => 0,
            (VK_END, Some(_)) => rows.len() - 1,
            (VK_DOWN, None) if self.focus.is_none() && !rows.is_empty() => 0,
            // From a button, and by pages, the page moves.
            (VK_DOWN | VK_UP | VK_HOME | VK_END | VK_NEXT | VK_PRIOR, _) => {
                return self.scroll.key(vk.0);
            }
            _ => return false,
        };
        (self.grab, self.reveal) = (Some(rows[to]), Some(rows[to]));
        true
    }
}

/// The app that can be acted on. An event may only name the app it belongs to.
fn app_of(f: &Flag) -> Option<u32> {
    match f.about {
        About::App(app) => Some(app),
        _ => None,
    }
}

fn client_id(client: i64, part: u32) -> u32 {
    CLIENTS + client.rem_euclid(0x4000) as u32 * 32 + part
}

fn same_caller(a: &Client, b: &Client) -> bool {
    (&a.path, &a.signer, a.sha256) == (&b.path, &b.signer, b.sha256)
}

impl Screen for Notifications {
    fn draw(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        // Somebody comes back to it: the worst is on top again.
        if take(&mut self.unseen) >= 2 {
            (self.fresh, self.stale) = (true, true);
        }
        self.load();
        if let Some(id) = self.grab.take() {
            ui.focus = Some(id);
        }
        let head = rect(
            r.x + MARGIN,
            r.y + parts::TOP,
            (r.w - 2.0 * MARGIN).max(0.0),
            0.0,
        );
        let y = self.draw_head(g, ui, head, t);
        self.view = rect(head.x, y, head.w, (r.y + r.h - y).max(0.0));
        if self.flags.is_empty() && self.clients.is_empty() {
            let (title, text, button) = self.note();
            parts::say(g, ui, NOTE, self.view, (title, text), button, t);
            return;
        }
        let (all, height) = self.layout(g, self.view.w, t);
        self.scroll.set(self.view, height);
        if let Some((top, bottom)) = self.reveal.take().and_then(|id| self.place_of(&all, id)) {
            // With the heading, if it is the first row.
            let above = if top <= parts::ROW_H { 0.0 } else { top };
            self.scroll.reveal(above, bottom + 8.0);
            self.scroll.set(self.view, height);
        }
        let from = ui.widgets.len();
        g.push_clip(rect(r.x, self.view.y, r.w, self.view.h));
        self.draw_items(g, ui, &all, t);
        g.pop_clip();
        ui.cut(from, self.view);
        self.scroll.draw(g, ui, BAR, t);
    }

    fn on_event(&mut self, ev: &Event) -> bool {
        match *ev {
            Event::Tick => {
                self.hold = false;
                self.unseen = self.unseen.saturating_add(1);
                let clock = Clock::now();
                let turned = clock != self.clock;
                self.clock = clock;
                if let Some((_, left)) = &mut self.copied {
                    *left = left.saturating_sub(1);
                }
                let over = self.copied.take_if(|c| c.1 == 0).is_some();
                self.load();
                // What runs and what an app uses changes with each tick.
                turned || over || self.open.is_some()
            }
            Event::Action(a) => self.act(a),
            Event::Focus(id) => {
                self.focus = id;
                if id.is_some_and(|id| id >= CLIENTS && id >> 28 == IDS >> 28) {
                    self.reveal = id;
                }
                true
            }
            Event::Key { vk, .. } => self.key(VIRTUAL_KEY(vk)),
            Event::MouseDown { .. } => {
                // What is under the pointer has just got the focus. It must not move away.
                self.reveal = None;
                self.scroll.on_event(ev)
            }
            Event::Wheel { .. }
            | Event::MouseMove { .. }
            | Event::MouseUp { .. }
            | Event::MouseLeave => self.scroll.on_event(ev),
            _ => false,
        }
    }

    fn on_reply(&mut self, id: u64, _reply: Reply) -> bool {
        let mut any = false;
        for got in self.from.try_iter().collect::<Vec<_>>() {
            let (Got::Stored(turn, _) | Got::Seen(turn, _)) = got;
            // Else it is not wanted any more.
            let Some(at) = self.asked.iter().position(|a| a.1 == turn) else {
                continue;
            };
            any = true;
            match (got, self.asked.swap_remove(at).2) {
                (Got::Stored(_, new), Ask::Stored(gen)) => {
                    (self.failed, self.loaded) = (false, Some(gen));
                    self.take_stored(new);
                }
                (Got::Seen(_, seen), _) => self.take_seen(seen),
                (Got::Stored(..), Ask::Look) => {}
            }
        }
        // An answer that brought nothing is a failure.
        let Some(at) = self.asked.iter().position(|a| a.0 == id) else {
            return any;
        };
        match self.asked.swap_remove(at).2 {
            Ask::Stored(_) => {
                (self.failed, self.hold, self.stale) = (true, true, true);
                if self.allowing.take().is_some() {
                    self.message = "This did not work, so nothing was allowed. Try again.".into();
                }
            }
            // Nothing is done with a file that could not be looked at.
            Ask::Look if self.acting.take().is_some() => {
                self.message = "The file could not be read, so nothing was done.".into();
            }
            Ask::Look => {}
        }
        true
    }

    fn commands(&mut self) -> Vec<Cmd> {
        take(&mut self.out)
    }

    fn badge(&self) -> u32 {
        if self.loaded.is_none() && self.flags.is_empty() {
            return self.shared.flags_waiting.load(Relaxed) + self.clients.len() as u32;
        }
        let waits = self.flags.iter().filter(|f| f.state == FlagState::Waiting);
        (waits.count() + self.clients.len()) as u32
    }
}

#[cfg(test)]
pub(super) mod tests;
