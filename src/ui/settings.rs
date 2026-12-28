//! Side panel with the settings. S9.
//!
//! A start page with a few topics, each with how it is set now, and one topic open at a time. Here
//! is what the settings are and do; `find.rs` has the topics, their summaries and the search,
//! `start.rs` draws the start page, `draw.rs` the topics and `update.rs` a new version.
//!
//! Widget IDs and actions from `0x6000_0000`, requests with owner 6: see `screens.rs`.
//!
//! What is stored is read from `Shared::settings` for each frame, so a change from elsewhere is
//! seen too. What belongs to Windows is read on a thread of its own, when the panel opens and
//! after each change: a switch shows what is, not what was wished.

mod draw;
mod find;
mod start;
#[cfg(test)]
mod tests;
mod update;

pub use update::{in_short, in_words, Offer, AWAY, COPY, GO, LOOK, WHAT};

use std::mem::take;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetActiveWindow, GetKeyState, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, VIRTUAL_KEY, VK_BACK,
    VK_CONTROL, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_LWIN, VK_MENU, VK_NEXT, VK_PRIOR,
    VK_RETURN, VK_RIGHT, VK_RWIN, VK_SHIFT, VK_UP,
};

use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::db;
use crate::dump;
use crate::lang;
use crate::launch;
use crate::place::{self, Place, Plan, Trouble};
use crate::recorder::{lock, Notice, Reply, Shared, WriterMsg};
use crate::sensors::{self, pawnio};
use crate::setup::taskmgr::{self, Redirect};
use crate::setup::{self, task};
use crate::single;
use crate::steady;
use crate::ui::choices::{self, check, Takes};
use crate::ui::dialog::{Dialog, Look};
use crate::ui::gfx::{Gfx, Rect};
use crate::ui::keys::{self, Chord};
use crate::ui::kit::rect;
use crate::ui::motion::{self, Animated};
use crate::ui::screens::{Cmd, Panel, Screen, Title, TitleIcon};
use crate::ui::settings::find::Topic;
use crate::ui::theme::Theme;
use crate::ui::widgets::{high_contrast_theme, inside, Event, TextBox, Ui, Widget};
use crate::ui::{ai_panel, cost, fmt, strip, WM_KEYS, WM_SETTINGS};
use crate::uninstall::Step;
use crate::update::{self as updates, Shown, Version};

/// Everything that can be set or done here. Its number is part of widget IDs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Row {
    Start,
    /// Shown only once there is a key to check updates with.
    Updates,
    Taskmgr,
    Theme,
    Accent,
    Tabs,
    Shortcuts,
    AskKill,
    AskDisable,
    CpuTemp,
    TempUnit,
    Limits,
    Price,
    Supply,
    Wall,
    PauseRules,
    Pause,
    History,
    Original,
    About,
    Exit,
    Ai,
    /// Shown only when there are dumps.
    Dumps,
    /// Shown only while there is a history, as the next.
    Keep,
    Clear,
    Language,
    Full,
    Support,
}

/// Where somebody can thank the maker with money.
const SUPPORT: &str = "https://ahadhossin404.gumroad.com/coffee"; // lang: no

/// "0" once the card with the first steps was put away.
const STEPS_KEY: &str = "first_steps";

const IDS: u32 = 0x6000_0000;
/// Of what a row has: its control, its title, its gray text, a message, and from `MORE` the rest.
const TITLE: u32 = 1;
const TEXT: u32 = 2;
const NOTE: u32 = 3;
const MORE: u32 = 4;
/// The heading above the first row of a group.
const HEADING: u32 = 0xF;
// What belongs to no row. Those of the start page:
const FIND: u32 = IDS + 0x1000;
const CLEAR_FIND: u32 = IDS + 0x1001;
const NOTHING: u32 = IDS + 0x1002;
const STEPS: u32 = IDS + 0x1003;
const STEPS_CLOSE: u32 = IDS + 0x1004;
/// Plus the place in `Topic::ALL`.
const TOPIC: u32 = IDS + 0x1010;
/// Plus the number of the row: a result of the search, and text and button of a first step.
const RESULT: u32 = IDS + 0x1100;
const STEP: u32 = IDS + 0x1200;
const STEP_DO: u32 = IDS + 0x1300;
/// And how far its light is on, which is no widget.
const LIGHT: u32 = IDS + 0x1400;
/// In the title of a topic.
const BACK: u32 = IDS + 0x1500;
/// What the price means.
const EXAMPLE: u32 = IDS + 0x1501;

/// Of `Row::Limits`, plus 0 to 2: where the warning begins, whether there is one, and what is
/// measured now.
const SLIDE: u32 = MORE;
const WARN: u32 = MORE + 3;
const NOW: u32 = MORE + 6;
/// What a limit can be, in °C.
const LIMITS: std::ops::RangeInclusive<u32> = 40..=120;

// The buttons below the text of `Row::History`, and the questions about it: from `MORE`.
const AGAIN: u32 = MORE;
const REPAIR: u32 = MORE + 1;
const STANDARD: u32 = MORE + 2;
/// The bar of a move.
const BAR: u32 = MORE + 3;
const CHOOSE: u32 = MORE + 4;
/// Tags of the questions, apart from those that are a `Row`.
const MOVE: u32 = 0x100;
const ASK_REPAIR: u32 = 0x101;
const ASK_STANDARD: u32 = 0x102;

impl Row {
    fn id(self, part: u32) -> u32 {
        IDS + self as u32 * 0x10 + part
    }

    /// The setting behind a switch, and whether it is on as long as nobody has switched it.
    fn switch_key(self) -> Option<(&'static str, bool)> {
        match self {
            Row::AskKill => Some(("confirm_kill", true)),
            Row::AskDisable => Some(("confirm_disable", true)),
            Row::PauseRules => Some(("pause_rules", true)),
            Row::Full => Some((steady::FULL, false)),
            _ => None,
        }
    }
}

struct Field {
    row: Row,
    part: u32,
    key: &'static str,
    /// For the screen reader.
    name: &'static str,
    /// After the box.
    unit: &'static str,
    hint: &'static str,
    takes: Takes,
}

#[rustfmt::skip]
const FIELDS: [Field; 5] = [
    Field { row: Row::Price, part: 0, key: "price_kwh", name: n!("Price of one kWh"),
        unit: "", hint: n!("None"), takes: Takes::Decimal(1_000_000) },
    Field { row: Row::Price, part: MORE, key: "currency", name: n!("Currency"),
        unit: "", hint: n!("Auto"), takes: Takes::Text(8) },
    Field { row: Row::Supply, part: 0, key: "psu_efficiency", name: n!("Power supply efficiency in percent"),
        unit: "%", hint: "90", takes: Takes::Whole(50, 100) },
    Field { row: Row::Wall, part: 0, key: "wall_watts", name: n!("Wall meter reading in watts"),
        unit: "W", hint: n!("None"), takes: Takes::Whole(1, 5000) },
    Field { row: Row::Keep, part: 0, key: db::KEEP, name: n!("Days or months that are kept"),
        unit: "", hint: "All", takes: Takes::Whole(1, 999) }, // lang: no
];

/// Setting and name of what `tabs_hidden` can have.
pub const TAB_NAMES: [(&str, &str); 8] = [
    ("cpu", "CPU"),
    ("memory", n!("Memory")),
    ("disk", n!("Disk")),
    ("gpu", "GPU"),
    ("net", n!("Net")),
    ("processes", n!("Processes")),
    ("temp", n!("Temp")),
    ("power", n!("Power")),
];

const UNITS: [(&str, &str, &str); 2] = [
    ("c", n!("Celsius"), "\u{b0}C"),
    ("f", n!("Fahrenheit"), "\u{b0}F"),
];

/// Setting and name. A language is called what it calls itself, so those are never translated.
const LANGUAGES: [(&str, &str); 4] = [
    ("", n!("Like Windows")),
    ("en", "English"),      // lang: no
    ("de", "Deutsch"),      // lang: no
    ("es", "Espa\u{f1}ol"), // lang: no
];

/// Of `Row::Keep`, plus the place in `SPANS`; and the button.
const APPLY: u32 = MORE + 2;

const SHORTCUT: [(&str, &str, Option<Chord>); 2] = [
    (
        "hotkey_show",
        n!("Show the window"),
        Some(Chord {
            mods: MOD_WIN.0 | MOD_CONTROL.0,
            vk: b'A' as u16,
        }),
    ),
    ("hotkey_pause", n!("Pause recording"), None),
];

/// What a thread has found out.
enum Got {
    Logon(Result<bool, String>),
    Redirect(Redirect),
    /// Bytes. `None`: it could not be read.
    Size(Option<u64>),
    /// Files and bytes.
    Dumps(u32, u64),
    Note(Row, String),
    /// The folder that was chosen. `None`: the user has closed the window.
    Plan(Option<Plan>),
    /// What a repair of the data folder takes away, in words.
    Rules(Vec<String>),
}

#[derive(Clone, PartialEq, Debug)]
enum Control {
    None,
    /// In place of what is not known.
    Word(&'static str),
    Switch {
        on: bool,
        enabled: bool,
    },
    /// Opens a menu.
    Choice(&'static str),
    Button {
        text: &'static str,
        name: &'static str,
        look: Look,
    },
}

struct Settings {
    shared: Arc<Shared>,
    /// This is the installed copy.
    installed: bool,
    /// `None` until it is read.
    logon: Option<Result<bool, String>>,
    redirect: Option<Redirect>,
    size: Option<Option<u64>>,
    /// Saved memory dumps: files and bytes.
    dumps: (u32, u64),
    /// What there is to see of updates, read only when it can have changed. `None`: nothing.
    update: Option<Shown>,
    /// What is new in that version is open.
    whats_new: bool,
    /// The address is on the clipboard.
    copied: bool,
    /// Where the button of `Row::Updates` was drawn last, for its menu.
    menu_at: Rect,
    /// Requests on their way.
    busy: Vec<(u64, Row)>,
    clearing: Option<u64>,
    /// How long history shall be kept, before the user has said that it holds: number and unit.
    keep: Option<(String, char)>,
    /// Old history is being deleted.
    trimming: Option<u64>,
    /// What is being done with the data folder, in a word.
    placing: Option<(u64, &'static str)>,
    /// What the open question is about.
    plan: Option<Plan>,
    from: Receiver<Got>,
    to: Sender<Got>,
    /// The box with the focus.
    edit: Option<(&'static Field, TextBox)>,
    /// The place in `SHORTCUT` that waits for keys.
    /// Only `wait` changes it.
    waits: Option<usize>,
    /// The last result or complaint of a row.
    notes: Vec<(Row, String)>,
    /// A limit that is being pulled: which, and to where.
    pull: Option<(usize, u32)>,
    /// Where the scales of the limits were drawn last.
    scales: [Rect; 3],
    /// Energy of the last hour in 0.1 J and the seconds of it that are known, once a price is
    /// looked at.
    hour: Option<(u64, u32)>,
    hour_asked: Option<u64>,
    /// The sign of Windows' currency.
    sign: String,

    /// The open topic. `None` is the start page.
    topic: Option<Topic>,
    /// The one that is seen until the way back to the start page is over.
    seen: Topic,
    /// How far in the topic is: 0 is the start page.
    turn: Animated,
    /// What has led to the topic, for the way back.
    came: u32,
    /// How far the window has scrolled, and was on the page that is not shown.
    now: f32,
    other: f32,
    /// How far it shall.
    to_y: Option<f32>,
    /// Gets the focus with the next frame, if the keyboard is in use.
    focus: Option<u32>,
    /// What has it.
    focused: Option<u32>,
    find: TextBox,
    /// What it has found, as drawn last.
    results: Vec<Row>,
    /// The keyboard was used, whatever the window thinks.
    typed: bool,
    /// What the arrow keys go between on the start page.
    places: Vec<(u32, Rect)>,
    /// To bring into view with the next frame.
    seek: Option<Row>,
    /// What was looked for is lit, for so many more ticks.
    lit: Option<(Row, u8)>,
    /// Place and height of what was drawn last, from the top of the page.
    spots: Vec<(Row, f32, f32)>,
    out: Vec<Cmd>,
    height: f32,
}

/// `at`: the setting that is wanted.
pub fn open(shared: &Arc<Shared>, at: Option<Row>) -> Option<Box<dyn Screen>> {
    let mut panel = Settings::new(shared, setup::installed());
    panel.read();
    if let Some(row) = at {
        panel.lead(row);
        panel.turn.set(panel.turn.target());
    }
    if let Some(news) = place::take_news().filter(|n| !n.is_empty()) {
        panel.note(Row::History, news);
    }
    Some(Box::new(panel))
}

/// `list` without `name`, or with it.
fn flip(list: &str, name: &str) -> String {
    let mut all: Vec<&str> = list.split(',').filter(|s| !s.is_empty()).collect();
    let had = all.len();
    all.retain(|s| *s != name);
    if all.len() == had {
        all.push(name);
    }
    all.join(",")
}

fn logon() -> Result<bool, String> {
    let _com = setup::Com::new();
    let state = task::state().map_err(setup::plain)?;
    Ok(state.is_some_and(|s| s.at_logon))
}

/// Of the history file and what belongs to it.
fn history_size(shared: &Shared) -> Option<u64> {
    let dir = shared.data_dir.as_ref()?;
    let size = |name: &str| std::fs::metadata(dir.join(name)).map(|m| m.len()).ok();
    Some(size("history.db")? + size("history.db-wal").unwrap_or(0))
}

fn dumps(shared: &Shared) -> Vec<Got> {
    let dir = shared.data_dir.as_deref();
    let (files, bytes) = dir.map_or((0, 0), dump::stored);
    vec![Got::Dumps(files, bytes)]
}

impl Settings {
    fn new(shared: &Arc<Shared>, installed: bool) -> Settings {
        let (to, from) = channel();
        Settings {
            shared: shared.clone(),
            installed,
            logon: None,
            redirect: None,
            size: None,
            dumps: (0, 0),
            update: None,
            whats_new: false,
            copied: false,
            menu_at: Rect::default(),
            busy: Vec::new(),
            clearing: None,
            keep: None,
            trimming: None,
            placing: None,
            plan: None,
            from,
            to,
            edit: None,
            waits: None,
            notes: Vec::new(),
            pull: None,
            scales: Default::default(),
            hour: None,
            hour_asked: None,
            sign: cost::system_sign(),
            topic: None,
            seen: Topic::Look,
            turn: Animated::new(0.0),
            came: FIND,
            now: 0.0,
            other: 0.0,
            to_y: None,
            focus: None,
            focused: None,
            find: TextBox::default(),
            results: Vec::new(),
            typed: false,
            places: Vec::new(),
            seek: None,
            lit: None,
            spots: Vec::new(),
            out: Vec::new(),
            height: 0.0,
        }
    }

    // --- Values ---

    /// Asks for what is not in `Shared::settings`.
    fn read(&mut self) {
        self.read_update();
        if self.installed {
            self.run(Row::Start, |_| vec![Got::Logon(logon())]);
        }
        self.run(Row::Taskmgr, |_| vec![Got::Redirect(taskmgr::state())]);
        self.run(Row::History, |s| vec![Got::Size(history_size(s))]);
        self.run(Row::Dumps, |s| dumps(s));
    }

    /// Runs `job` on a thread of its own. The row waits for it.
    fn run(&mut self, row: Row, job: impl FnOnce(&Arc<Shared>) -> Vec<Got> + Send + 'static) {
        let id = Shared::new_id(Panel::Settings.owner());
        self.busy.push((id, row));
        // Tests answer themselves: a job can change Windows.
        if cfg!(test) {
            return;
        }
        let (shared, to) = (self.shared.clone(), self.to.clone());
        self.shared.work(id, move || {
            for got in job(&shared) {
                let _ = to.send(got); // the panel may be closed by now
            }
            Reply::Done
        });
    }

    fn setting(&self, key: &str) -> String {
        let all = lock(&self.shared.settings);
        all.get(key).cloned().unwrap_or_default()
    }

    fn is_on(&self, key: &str, by_default: bool) -> bool {
        match &*self.setting(key) {
            "0" => false,
            "1" => true,
            _ => by_default,
        }
    }

    fn store(&self, key: &str, value: String) {
        let Some(writer) = self.shared.writer.get() else {
            return;
        };
        let msg = WriterMsg::Setting(key.into(), value.clone());
        if writer.send(msg).is_ok() {
            // The writer does the same and tells everyone, but can be busy for a while.
            lock(&self.shared.settings).insert(key.into(), value);
        }
    }

    fn note(&mut self, row: Row, text: impl Into<String>) {
        self.notes.retain(|n| n.0 != row);
        self.notes.push((row, text.into()));
    }

    fn chord(&self, i: usize) -> Option<Chord> {
        let (key, _, default) = SHORTCUT[i];
        keys::load(&self.setting(key)).or(default)
    }

    /// Icon, title and gray text of a row.
    fn words(&self, row: Row, t: &Theme) -> (&'static str, &'static str, String) {
        let (icon, title, text) = match row {
            Row::Start if self.installed => match &self.logon {
                Some(Err(why)) => ("power", t!("Start with Windows"), why.as_str()),
                _ => (
                    "power",
                    t!("Start with Windows"),
                    t!("Records from the moment you sign in, without opening the window."),
                ),
            },
            Row::Start => (
                "power",
                t!("Install Task Control"),
                t!("This copy does not start by itself. Installing puts it into Program Files and starts it with Windows."),
            ),
            Row::Updates => return ("refresh", t!("Look for updates"), self.update_text()),
            Row::Taskmgr => (
                "speedometer_middle",
                t!("Replace Task Manager"),
                match self.redirect {
                    Some(Redirect::NotInstalled) => t!("Install Task Control to use this."),
                    Some(Redirect::Other) => {
                        t!("Another program already replaces Task Manager. Switch it off there first.")
                    }
                    _ => t!("Ctrl+Shift+Esc opens Task Control while it is running."),
                },
            ),
            Row::Theme if high_contrast_theme(t) => {
                ("sun", t!("Theme"), t!("Seen once Windows' contrast theme is switched off."))
            }
            Row::Theme => ("sun", t!("Theme"), ""),
            Row::Accent => ("sun", t!("Accent color"), ""),
            Row::Language => (
                "global",
                t!("Language"),
                t!("Changes at once. Windows' own error messages stay in the language of Windows, and some details in the history stay in English."),
            ),
            Row::Tabs => (
                "widget",
                t!("Tabs on Monitor"),
                t!("Click one to hide or show it. What is hidden is still recorded."),
            ),
            Row::Shortcuts => (
                "keyboard",
                t!("Keyboard shortcuts"),
                t!("They work in every program. Click one, then press the new keys. Esc keeps the old ones."),
            ),
            Row::Ai => (
                "user",
                t!("Your AI"),
                match ai_panel::is_on(&self.shared) {
                    true => t!("On. It can look at this PC, but only you can act."),
                    false => t!("Off. Lets Claude or another AI look at this PC."),
                },
            ),
            Row::AskKill => (
                "close_square",
                t!("Ask before ending an app"),
                t!("A wrong click then loses nothing."),
            ),
            Row::AskDisable => (
                "forbidden_circle",
                t!("Ask before disabling an app"),
                t!("A disabled app cannot start until you enable it again."),
            ),
            Row::CpuTemp => {
                let state = lock(&self.shared.cpu_temp).clone();
                return ("cpu", t!("CPU temperature"), cpu_text(&state));
            }
            Row::TempUnit => ("temperature", t!("Temperature unit"), ""),
            Row::Limits => (
                "danger_triangle",
                t!("Warn when it gets too hot"),
                t!("You get a message, and it is noted in Events."),
            ),
            Row::Price => (
                "dollar_minimalistic",
                t!("Electricity price"),
                t!("For one kWh, as on your electricity bill. Without it, only kWh are shown."),
            ),
            Row::Supply => (
                "plug_circle",
                t!("Power supply efficiency"),
                t!("The part that reaches the PC. Leave it empty if you do not know it."),
            ),
            Row::Wall => (
                "bolt",
                t!("Wall meter reading"),
                t!("If you have a power meter, enter what it shows now. It makes the estimate for the whole PC better."),
            ),
            Row::PauseRules => (
                "shield",
                t!("Keep app rules while paused"),
                t!("Priorities and disabled apps stay in force while recording is paused."),
            ),
            Row::Full => (
                "cpu",
                t!("Full details while the PC is overloaded"),
                t!("Measurements always go on. With this, names, icons and signatures of new apps do not wait either. That is a little more work for the PC."),
            ),
            Row::Pause => (
                "pause",
                t!("Pause recording"),
                t!("Closes the window. Opening it again ends the pause."),
            ),
            Row::History => {
                return ("database", t!("Where the history is"), self.history_text());
            }
            Row::Keep => {
                let (n, unit) = choices::split_keep(&self.setting(db::KEEP));
                let text = match n.as_str() {
                    "" => t!("Nothing is deleted by itself. Enter how much shall be kept.").into(),
                    n => tf!(
                        "What is older than {long} is deleted, every day. To keep all of it, leave the number empty.",
                        long = choices::span(n, unit)
                    ),
                };
                return ("calendar", t!("Delete old history"), text);
            }
            Row::Clear => (
                "history",
                t!("Clear the history"),
                t!("Asks first. What is cleared cannot be brought back."),
            ),
            Row::Dumps => {
                let (files, bytes) = self.dumps;
                let text = tn!(
                    n = files,
                    "{n} file, {size}",
                    "{n} files, {size}",
                    size = fmt::bytes(bytes)
                );
                return ("file", t!("Memory dumps"), text);
            }
            Row::Original => (
                "monitor",
                t!("Windows Task Manager"),
                t!("Opens the one that comes with Windows."),
            ),
            Row::About => {
                let version = tf!("Version {version}", version = Version::ours());
                return ("info_circle", t!("About Task Control"), version);
            }
            Row::Exit => (
                "close_circle",
                t!("Exit Task Control"),
                t!("Recording stops until you start it again."),
            ),
            Row::Support => (
                "tea_cup",
                t!("Support Task Control"),
                t!("It is free and has no ads. If you like it, buy me a coffee."),
            ),
        };
        (icon, title, text.into())
    }

    fn control(&self, row: Row) -> Control {
        let enabled = !self.busy.iter().any(|b| b.1 == row);
        let button = |text, name| Control::Button {
            text,
            name,
            look: Look::Plain,
        };
        if let Some((key, on)) = row.switch_key() {
            let on = self.is_on(key, on);
            return Control::Switch { on, enabled };
        }
        match row {
            Row::Start if self.installed => match self.logon {
                None => Control::Word(t!("Reading\u{2026}")),
                Some(Err(_)) => Control::None,
                Some(Ok(on)) => Control::Switch { on, enabled },
            },
            Row::Start if !enabled => Control::Word(t!("Installing\u{2026}")),
            Row::Start => button(t!("Install"), t!("Install Task Control")),
            Row::Updates => match self.update {
                None => Control::None,
                Some(Shown::NotInstalled) => self.control(Row::Start),
                Some(_) => Control::Choice(lang::get(match updates::is_on(&self.shared) {
                    true => update::DAILY,
                    false => update::OFF,
                })),
            },
            Row::Taskmgr => match &self.redirect {
                None => Control::Word(t!("Reading\u{2026}")),
                Some(Redirect::NotInstalled | Redirect::Other) => Control::None,
                Some(state) => Control::Switch {
                    on: *state == Redirect::On,
                    enabled,
                },
            },
            Row::CpuTemp => Control::Switch {
                on: self.setting("cpu_temp") == "1",
                enabled: enabled && *lock(&self.shared.cpu_temp) != pawnio::State::Working,
            },
            Row::Pause => button(t!("Pause", "verb"), t!("Pause recording")),
            Row::History => {
                let moving = place::shown();
                let place = self.place();
                match self.placing {
                    _ if moving.is_some_and(|m| m.last) => Control::Word(t!("Almost done\u{2026}")),
                    _ if moving.is_some() => button(t!("Cancel"), t!("Cancel the move")),
                    Some((_, word)) => Control::Word(word),
                    None if place.trouble.is_some() || place.given => Control::None,
                    None if self.shared.data_dir.is_none() => Control::None,
                    None => button(t!("Change\u{2026}"), t!("Change the folder of the history")),
                }
            }
            Row::Clear if self.clearing.is_some() => Control::Word(t!("Clearing\u{2026}")),
            Row::Clear => Control::Button {
                text: t!("Clear", "verb"),
                name: t!("Clear the history"),
                // The question before it is the warning.
                look: Look::Plain,
            },
            Row::Dumps if !enabled => Control::Word(t!("Deleting\u{2026}")),
            Row::Dumps if self.dumps.0 == 0 => Control::None,
            Row::Dumps => button(t!("Delete all"), t!("Delete all memory dumps")),
            Row::Original => button(t!("Open", "verb"), t!("Open Windows Task Manager")),
            _ => Control::None,
        }
    }

    // --- Actions ---

    /// Waits for the keys of a shortcut or ends that. The controller lets go of ours meanwhile,
    /// or they would do what they do and never get here.
    fn wait(&mut self, new: Option<usize>) {
        let was = std::mem::replace(&mut self.waits, new).is_some();
        let hwnd = self.shared.ui_hwnd.load(Relaxed);
        if was == new.is_some() || hwnd == 0 {
            return;
        }
        let on = WPARAM(usize::from(new.is_some()));
        // SAFETY: posting to a window that is gone fails and does nothing else.
        let _ = unsafe { PostMessageW(Some(HWND(hwnd as _)), WM_KEYS, on, LPARAM(0)) };
    }

    fn act(&mut self, id: u32) {
        match id {
            BACK => {
                self.back();
                return;
            }
            CLEAR_FIND => {
                self.find.clear();
                self.focus = Some(FIND);
                return;
            }
            STEPS_CLOSE => return self.store(STEPS_KEY, "0".into()),
            _ => {}
        }
        let topic = id.checked_sub(TOPIC).map(|i| i as usize);
        if let Some(topic) = topic.and_then(|i| Topic::ALL.get(i)) {
            return self.open_topic(*topic, id);
        }
        if let Some(row) = find::rows().find(|r| RESULT + *r as u32 == id) {
            self.lead(row);
            self.came = id;
            return;
        }
        let Some(row) = find::rows().find(|r| (r.id(0)..r.id(0x10)).contains(&id)) else {
            return;
        };
        self.notes.retain(|n| n.0 != row);
        let part = id - row.id(0);
        if let Some((key, on)) = row.switch_key() {
            let on = self.is_on(key, on);
            self.store(key, if on { "0" } else { "1" }.into());
            return;
        }
        match (row, part) {
            (Row::Start, _) if self.installed => {
                let Some(Ok(on)) = self.logon else { return };
                self.run(row, move |_| {
                    let _com = setup::Com::new();
                    let done = task::register(!on).map_err(setup::plain);
                    let mut got = vec![Got::Logon(logon())];
                    got.extend(done.err().map(|why| Got::Note(row, why)));
                    got
                });
            }
            (Row::Start, _) => self.ask(
                row,
                t!("Install Task Control?"),
                tf!(
                    "The program is put into {folder} and starts with Windows from then on. This window closes and the installed copy opens. Your history stays.",
                    folder = setup::DIR
                ),
                (t!("Install"), Look::Main),
            ),
            (Row::Updates, _) => self.act_update(part),
            (Row::Taskmgr, _) if self.redirect == Some(Redirect::On) => self.replace(false),
            (Row::Taskmgr, _) => self.ask(
                row,
                t!("Replace Task Manager?"),
                t!("Ctrl+Shift+Esc and every other way to Task Manager then open Task Control, while it is running.\n\nSome antivirus programs report this setting, because harmful programs use the same one. If yours does, switch this off again.\n\nYou do not need it: Win+Ctrl+A opens Task Control without it."),
                (t!("Replace"), Look::Main),
            ),
            (Row::Language, MORE..) => self.speak(LANGUAGES[(part - MORE) as usize % 4].0),
            (Row::TempUnit, MORE..) => {
                self.store("temp_unit", UNITS[(part - MORE) as usize % 2].0.into());
            }
            (Row::Tabs, MORE..) => {
                let hidden = self.setting("tabs_hidden");
                let new = flip(&hidden, TAB_NAMES[(part - MORE) as usize % 8].0);
                if new.split(',').count() < TAB_NAMES.len() {
                    self.store("tabs_hidden", new);
                } else {
                    self.note(row, t!("One tab has to stay."));
                }
            }
            // Again: not after all.
            (Row::Shortcuts, MORE..) if self.waits == Some((part - MORE) as usize) => self.wait(None),
            (Row::Shortcuts, MORE..) => self.wait(Some((part - MORE) as usize % 2)),
            (Row::CpuTemp, _) if self.setting("cpu_temp") == "1" => self.switch_cpu_temp(false),
            (Row::CpuTemp, _) => self.ask(
                row,
                t!("Turn on CPU temperature?"),
                lang::get(choices::DRIVER),
                (t!("Turn on"), Look::Main),
            ),
            (Row::Limits, WARN..NOW) => {
                let i = (part - WARN) as usize;
                let new = match self.limit(i) {
                    None => (strip::LIMITS[i].1 as u32).to_string(),
                    Some(_) => String::new(),
                };
                self.store(strip::LIMITS[i].0, new);
            }
            (Row::Ai, _) => {
                ai_panel::from_settings();
                self.out.push(Cmd::Open(Panel::Ai));
            }
            (Row::Support, _) => self.run(row, |_| {
                let failed = launch::open_page(SUPPORT).err();
                failed.map(|why| Got::Note(Row::Support, why)).into_iter().collect()
            }),
            (Row::Pause, _) => self.shared.paused.store(true, Relaxed),
            (Row::History, AGAIN) => self.do_place(t!("Trying\u{2026}"), |shared, place| {
                place::try_again(shared, place)
            }),
            (Row::History, CHOOSE) => self.choose(),
            (Row::History, REPAIR) => {
                let place = self.place();
                self.placing(t!("Looking\u{2026}"), move |_| {
                    vec![Got::Rules(place::rules_to_go(&place))]
                });
            }
            (Row::History, STANDARD) => {
                let dir = self.place().dir;
                self.ask_tag(
                    ASK_STANDARD,
                    t!("Use the standard folder?"),
                    tf!(
                        "From now on the history is in {to}. If there is none, a new one begins.\n\nThe history in {from} stays there. To use it again, choose that place with \"Change\".",
                        to = single::DATA_DIR,
                        from = dir.display()
                    ),
                    (t!("Use it"), Look::Main),
                );
            }
            (Row::History, _) if place::shown().is_some() => place::cancel(),
            (Row::History, _) => self.choose(),
            (Row::Keep, MORE..APPLY) => {
                let n = self.kept().0;
                self.keep = Some((n, choices::SPANS[(part - MORE) as usize].0));
            }
            (Row::Keep, APPLY) => self.apply_keep(),
            (Row::Clear, _) => self.ask(
                row,
                t!("Clear the history?"),
                t!("All graphs, app times and totals recorded until now are deleted, and the free space history of your disks. This cannot be undone.\n\nEvents, disk health, settings and app rules stay. Recording goes on."),
                (t!("Clear", "verb"), Look::Danger),
            ),
            (Row::Dumps, _) => self.ask(
                row,
                t!("Delete all memory dumps?"),
                t!("Every memory dump that Task Control has saved is deleted. This cannot be undone."),
                (t!("Delete all"), Look::Danger),
            ),
            (Row::Original, _) => self.run(row, move |_| {
                let done = taskmgr::open_original().map_err(setup::plain);
                done.err().map(|why| Got::Note(row, why)).into_iter().collect()
            }),
            _ => {}
        }
    }

    fn ask(&mut self, row: Row, title: &str, text: impl Into<String>, yes: (&str, Look)) {
        self.ask_tag(row as u32, title, text, yes);
    }

    fn ask_tag(&mut self, tag: u32, title: &str, text: impl Into<String>, yes: (&str, Look)) {
        self.out.push(Cmd::Ask(Dialog {
            owner: Panel::Settings.owner(),
            tag,
            title: title.into(),
            text: text.into(),
            check: None,
            buttons: vec![(t!("Cancel").into(), Look::Plain), (yes.0.into(), yes.1)],
        }));
    }

    /// The user has said yes to the question of `row`.
    fn agreed(&mut self, tag: u32) {
        if tag == Row::Start as u32 {
            self.run(Row::Start, |_| {
                let failed = setup::install_here().err();
                failed
                    .map(|why| Got::Note(Row::Start, why))
                    .into_iter()
                    .collect()
            });
        } else if tag == Row::Taskmgr as u32 {
            self.replace(true);
        } else if tag == Row::CpuTemp as u32 {
            self.switch_cpu_temp(true);
        } else if tag == Row::Dumps as u32 {
            self.run(Row::Dumps, |s| {
                let said = s.data_dir.as_deref().map(dump::delete_all);
                let mut got = dumps(s);
                got.extend(said.map(|said| Got::Note(Row::Dumps, said)));
                got
            });
        } else if tag == MOVE {
            let Some(plan) = self.plan.take() else { return };
            let to = self.to.clone();
            self.placing(t!("Starting\u{2026}"), move |shared| {
                if let Err(why) = place::go(shared, &plan) {
                    // The panel may be closed by now.
                    if to.send(Got::Note(Row::History, why.clone())).is_err() {
                        shared.notify(Notice::Say {
                            title: t!("The data was not moved").into(), // lang: max 63
                            text: why,
                            warning: true,
                        });
                    }
                }
                Vec::new()
            });
        } else if tag == ASK_REPAIR {
            self.do_place(t!("Repairing\u{2026}"), place::repair);
        } else if tag == ASK_STANDARD {
            self.do_place(t!("Working\u{2026}"), place::use_standard);
        } else if tag == Row::Keep as u32 {
            self.store_keep();
            let job: crate::recorder::DbJob = Box::new(|db| {
                db::delete_old(db.conn(), super::cost::unix_now())?;
                Ok(Reply::Done)
            });
            self.trimming = self.shared.ask_db(Panel::Settings.owner(), job);
        } else if tag == Row::Clear as u32 {
            let shared = self.shared.clone();
            let job: crate::recorder::DbJob = Box::new(move |db| {
                db::clear_history(db.conn())?;
                // Here, because the panel may be closed by now.
                lock(&shared.live).ring.clear();
                Ok(Reply::Done)
            });
            self.clearing = self.shared.ask_db(Panel::Settings.owner(), job);
            if self.clearing.is_none() {
                self.note(Row::Clear, lang::get(NOT_CLEARED));
            }
        }
    }

    // --- Language ---

    /// The place in `LANGUAGES` of what is stored.
    fn language(&self) -> usize {
        let stored = self.setting(lang::SETTING);
        LANGUAGES.iter().position(|l| l.0 == stored).unwrap_or(0)
    }

    /// Stores the language and has it spoken, for which the window begins again.
    fn speak(&mut self, setting: &str) {
        if setting == LANGUAGES[self.language()].0 {
            return;
        }
        if let Some(why) = self.in_the_way() {
            return self.note(Row::Language, why);
        }
        self.store(lang::SETTING, setting.into());
        // Not only once the writer has got to it.
        lang::choose(setting);
        self.shared.post(WM_SETTINGS);
    }

    /// Why the window cannot begin again now without losing something.
    fn in_the_way(&self) -> Option<&'static str> {
        let done = |s: &Step| matches!(s, Step::Done(_) | Step::Failed(_));
        let uninstalling = lock(&self.shared.uninstall)
            .as_ref()
            .is_some_and(|flow| !done(&flow.step));
        let installing = !self.installed && self.busy.iter().any(|b| b.1 == Row::Start);
        Some(if uninstalling {
            t!("An app is being uninstalled. Finish that first, then try again.")
        } else if dump::now().is_some() {
            t!("A memory dump is being saved. Try again when it is finished.")
        } else if self.placing.is_some() || place::shown().is_some() {
            lang::get(dump::MOVING)
        } else if *lock(&self.shared.cpu_temp) == pawnio::State::Working {
            t!("The driver is being set up. Try again when that is done.")
        } else if installing || updates::installing(&self.shared) {
            lang::get(updates::INSTALLING)
        } else if self.clearing.is_some() || self.trimming.is_some() {
            t!("History is being deleted. Try again when that is done.")
        } else if self.keep_waits() {
            t!("First apply how long history is kept, or put the old number back.")
        } else {
            return None;
        })
    }

    // --- How long history is kept ---

    /// What the row shows: what was entered, or else what holds.
    fn kept(&self) -> (String, char) {
        let stored = || choices::split_keep(&self.setting(db::KEEP));
        self.keep.clone().unwrap_or_else(stored)
    }

    /// Something was entered that does not hold yet.
    fn keep_waits(&self) -> bool {
        self.keep.is_some() && choices::join_keep(&self.kept()) != self.setting(db::KEEP)
    }

    /// Asks before anything is lost. To keep more needs no question.
    fn apply_keep(&mut self) {
        let new = self.kept();
        let seconds = |s: &str| db::keep_seconds(s).unwrap_or(i64::MAX);
        if seconds(&choices::join_keep(&new)) >= seconds(&self.setting(db::KEEP)) {
            return self.store_keep();
        }
        let long = choices::span(&new.0, new.1);
        self.ask(
            Row::Keep,
            &tf!("Delete what is older than {long}?", long = long),
            tf!(
                "All graphs, app times and totals and the free space history of your disks that are older than {long} are deleted now, and from then on every day. This cannot be undone.\n\nEvents, disk health, settings and app rules stay.",
                long = long
            ),
            (t!("Delete"), Look::Danger),
        );
    }

    fn store_keep(&mut self) {
        let new = choices::join_keep(&self.kept());
        self.keep = None;
        self.store(db::KEEP, new);
        self.edit = None;
    }

    // --- The data folder ---

    fn place(&self) -> Place {
        choices::place(&self.shared)
    }

    fn history_text(&self) -> String {
        let place = self.place();
        let dir = place.dir.display();
        if let Some(m) = place::shown() {
            return tf!(
                "Copying to the new folder: {done} of {total}.",
                done = fmt::bytes(m.done),
                total = fmt::bytes(m.total)
            );
        }
        let why_not;
        let off = match &place.trouble {
            Some(Trouble::Link(at)) => {
                why_not = tf!("{folder} is a link to another place, and other programs could change where it leads. So nothing is recorded. Use a folder without a link.", folder = at.display());
                &why_not
            }
            Some(Trouble::Missing) => t!("This folder cannot be found, so nothing is recorded. Connect its drive and try again."),
            Some(Trouble::NotOurs(why)) => {
                why_not = tf!("Other programs can change this folder, and {why}. So nothing is recorded, and its rights are left as they are. Choose another folder.", why = why);
                &why_not
            }
            Some(Trouble::Rights) => t!("Other programs were let into this folder, so nothing is recorded until it is repaired."),
            _ if self.shared.data_dir.is_none() => t!("This folder is a link, belongs to somebody else or cannot be opened, so nothing is recorded."),
            _ => "",
        };
        if !off.is_empty() {
            return format!("{dir}\n{off}");
        }
        let mut text = dir.to_string();
        let size = match self.size {
            None => Some(t!("Reading its size\u{2026}")),
            Some(None) => Some(t!("Its size could not be read.")),
            Some(Some(_)) => None, // the title says it
        };
        let given = place.given.then(|| {
            t!("This folder was given with --data at the start, so it cannot be changed here.")
        });
        for line in [size, given].into_iter().flatten() {
            text = format!("{text}\n{line}");
        }
        text
    }

    /// Runs `job` for the data folder and shows `word` meanwhile.
    fn placing(
        &mut self,
        word: &'static str,
        job: impl FnOnce(&Arc<Shared>) -> Vec<Got> + Send + 'static,
    ) {
        self.run(Row::History, job);
        self.placing = self.busy.last().map(|b| (b.0, word));
    }

    fn do_place(&mut self, word: &'static str, job: fn(&Shared, &Place) -> Result<(), String>) {
        let place = self.place();
        self.placing(word, move |shared| {
            let failed = job(shared, &place).err();
            let note = failed.map(|why| Got::Note(Row::History, why));
            note.into_iter().collect()
        });
    }

    /// Lets the user choose a folder and looks at it.
    fn choose(&mut self) {
        let place = self.place();
        self.placing(t!("Choosing\u{2026}"), move |shared| {
            vec![match choices::pick_folder(shared, &place) {
                Ok(plan) => Got::Plan(plan),
                Err(why) => Got::Note(Row::History, why),
            }]
        });
    }

    fn ask_repair(&mut self, rules: &[String]) {
        // With more, the text is cut in the smallest window.
        const SHOWN: usize = 4;
        let mut text = format!(
            "{}\n\n{}",
            self.place().dir.display(),
            t!("Other programs were given rights to this folder, for example by \"Continue\" in Explorer. Since then they could have read or changed the history, and Task Control cannot tell whether they did.\n\nRepairing lets only administrators in again. Recording goes on with the history that is there.")
        );
        if !rules.is_empty() {
            text = format!(
                "{text}\n\n{}",
                t!("These rules are removed, as another program could have made them. You can set them again:")
            );
            for rule in rules.iter().take(SHOWN) {
                text += &format!("\n{rule}");
            }
            if rules.len() > SHOWN {
                let more = tn!(n = rules.len() - SHOWN, "and {n} more", "and {n} more");
                text = format!("{text}\n{more}");
            }
        }
        self.ask_tag(
            ASK_REPAIR,
            t!("Repair the data folder?"),
            text,
            (t!("Repair"), Look::Main),
        );
    }

    fn ask_move(&mut self, plan: Plan) {
        let (from, to) = (plan.from.display(), plan.to.display());
        if plan.there {
            let text = tf!("{to} has a history of Task Control already.\n\nThe history in {from} stays there and is not shown any more. The window closes for a moment.", to = to, from = from);
            self.ask_tag(
                MOVE,
                t!("Use the history that is there?"),
                text,
                (t!("Use it"), Look::Main),
            );
        } else if plan.begin {
            let text = tf!("A new history begins in {to}.\n\nThe folder {from} stays as it is and is not used any more. The window closes for a moment.", to = to, from = from);
            self.ask_tag(
                MOVE,
                t!("Begin a new history?"),
                text,
                (t!("Begin"), Look::Main),
            );
        } else {
            let size = fmt::bytes(plan.bytes);
            let text = match plan.dumps {
                true => tf!(
                    "From: {from}\nTo: {to}\nSize: {size}, with the memory dumps\n\nRecording pauses while the history is copied. Then the window closes for a moment, and the old files are deleted. Until then you can cancel.",
                    from = from,
                    to = to,
                    size = size
                ),
                false => tf!(
                    "From: {from}\nTo: {to}\nSize: {size}\n\nRecording pauses while the history is copied. Then the window closes for a moment, and the old files are deleted. Until then you can cancel.",
                    from = from,
                    to = to,
                    size = size
                ),
            };
            self.ask_tag(
                MOVE,
                t!("Move the history?"),
                text,
                (t!("Move"), Look::Main),
            );
        }
        self.plan = Some(plan);
    }

    /// Lets Task Control stand in for Task Manager or ends that, and reads what is then.
    fn replace(&mut self, on: bool) {
        self.run(Row::Taskmgr, move |_| {
            let done = taskmgr::set(on);
            let mut got = vec![Got::Redirect(taskmgr::state())];
            got.extend(done.err().map(|why| Got::Note(Row::Taskmgr, why)));
            got
        });
    }

    fn switch_cpu_temp(&mut self, on: bool) {
        self.run(Row::CpuTemp, move |shared| {
            let failed = sensors::set_cpu_temp(shared, on).err();
            failed
                .map(|why| Got::Note(Row::CpuTemp, why))
                .into_iter()
                .collect()
        });
    }

    // --- Where the user is ---

    /// Shows a topic. `came` had led there.
    fn open_topic(&mut self, topic: Topic, came: u32) {
        (self.topic, self.seen, self.came) = (Some(topic), topic, came);
        (self.other, self.to_y) = (self.now, Some(0.0));
        self.turn.go(1.0, motion::PANEL);
        self.focus = Some(BACK);
        if topic == Topic::Power && self.hour_asked.is_none() {
            let now = cost::unix_now();
            let job = cost::job(now - 3600, now);
            self.hour_asked = self.shared.ask_db(Panel::Settings.owner(), job);
        }
    }

    /// Goes to a setting and lights it up.
    fn lead(&mut self, row: Row) {
        match row.topic() {
            Some(topic) => {
                let came = Topic::ALL.iter().position(|t| *t == topic).unwrap_or(0);
                self.open_topic(topic, TOPIC + came as u32);
            }
            // At the foot of the start page.
            None => _ = self.find.clear(),
        }
        (self.seek, self.lit) = (Some(row), Some((row, 2)));
    }

    /// One step back. False when there is none.
    fn back(&mut self) -> bool {
        if self.topic.is_none() {
            let had = self.find.clear();
            if had {
                self.focus = Some(FIND);
            }
            return had;
        }
        self.commit();
        self.edit = None;
        self.wait(None);
        self.topic = None;
        (self.to_y, self.other) = (Some(self.other), self.now);
        self.turn.go(0.0, motion::RETREAT);
        (self.focus, self.lit) = (Some(self.came), None);
        true
    }

    /// The arrow keys among the search, the topics or results, and what is below them.
    fn arrow(&mut self, vk: VIRTUAL_KEY) -> bool {
        let Some(from) = self.focused.filter(|_| self.topic.is_none()) else {
            return false;
        };
        let at = |id: u32| self.places.iter().find(|p| p.0 == id).map(|p| p.1);
        let Some(r) = at(from) else { return false };
        let mid = |r: &Rect| (r.x + r.w / 2.0, r.y + r.h / 2.0);
        // How far on in the direction of the key, and how far beside it.
        let away = |o: &Rect| {
            let (dx, dy) = (mid(o).0 - mid(&r).0, mid(o).1 - mid(&r).1);
            let side = (r.x - (o.x + o.w)).max(o.x - (r.x + r.w)).max(0.0);
            match vk {
                VK_UP if o.y + o.h <= r.y + 1.0 => Some((-dy, side)),
                VK_DOWN if o.y >= r.y + r.h - 1.0 => Some((dy, side)),
                VK_LEFT if dy.abs() < 1.0 && dx < 0.0 => Some((-dx, 0.0)),
                VK_RIGHT if dy.abs() < 1.0 && dx > 0.0 => Some((dx, 0.0)),
                _ => None,
            }
        };
        let near = self.places.iter().filter_map(|(id, o)| {
            let (on, side) = away(o)?;
            Some((on + 4.0 * side + mid(o).0 * 0.001, *id))
        });
        let to = near.min_by(|a, b| a.0.total_cmp(&b.0));
        if let Some((_, id)) = to {
            (self.focus, self.typed) = (Some(id), true);
        }
        to.is_some()
    }

    // --- The limits ---

    /// The limit whose scale has the focus.
    fn on_scale(&self) -> Option<usize> {
        let part = self.focused?.checked_sub(Row::Limits.id(SLIDE))?;
        (part < 3).then_some(part as usize)
    }

    /// Moves the limit with the focus by key.
    fn slide(&mut self, vk: VIRTUAL_KEY) -> bool {
        let Some(i) = self.on_scale() else {
            return false;
        };
        let (low, high) = LIMITS.into_inner();
        let step = match vk {
            VK_LEFT | VK_DOWN => -1,
            VK_RIGHT | VK_UP => 1,
            VK_PRIOR => 5,
            VK_NEXT => -5,
            VK_HOME => -100,
            VK_END => 100,
            _ => return false,
        };
        // Without a warning, the first key begins one where it makes sense.
        let new = match self.limit(i) {
            Some(v) => (v as i32 + step).clamp(low as i32, high as i32) as u32,
            None => strip::LIMITS[i].1 as u32,
        };
        self.store(strip::LIMITS[i].0, new.to_string());
        true
    }

    /// The mouse on a scale. True when it was used.
    fn pulled(&mut self, ev: &Event) -> bool {
        match *ev {
            Event::MouseDown { x, y } if self.topic == Some(Topic::Heat) => {
                let at = self.scales.iter().position(|r| inside(*r, x, y));
                self.pull = at.map(|i| (i, draw::limit_at(self.scales[i], x)));
            }
            Event::MouseMove { x, .. } if self.pull.is_some() => {
                self.pull = self
                    .pull
                    .map(|(i, _)| (i, draw::limit_at(self.scales[i], x)));
            }
            Event::MouseUp { .. } => {
                let Some((i, v)) = self.pull.take() else {
                    return false;
                };
                self.store(strip::LIMITS[i].0, v.to_string());
                return true;
            }
            Event::MouseLeave => return self.pull.take().is_some(),
            _ => return false,
        }
        self.pull.is_some()
    }

    // --- Text boxes ---

    fn box_for(&self, f: &Field) -> TextBox {
        let text = self.value(f);
        match f.takes {
            Takes::Text(_) => {
                let mut it = TextBox::default();
                it.caret = text.chars().count();
                it.text = text;
                it
            }
            _ => TextBox::numbers(text),
        }
    }

    /// What the box of `f` holds while nothing is typed.
    fn value(&self, f: &Field) -> String {
        match f.row {
            Row::Keep => self.kept().0,
            _ => self.setting(f.key),
        }
    }

    /// Stores what is in the box, or puts back what was there and says why.
    fn commit(&mut self) {
        let Some((f, text)) = self.edit.as_ref().map(|e| (e.0, e.1.text.clone())) else {
            return;
        };
        match check(f.takes, &text) {
            Err(why) => self.note(f.row, why),
            Ok(new) if new == self.value(f) => {}
            Ok(new) => {
                self.notes.retain(|n| n.0 != f.row);
                if f.row == Row::Keep {
                    // It holds once the user has said so.
                    self.keep = Some((new, self.kept().1));
                } else if f.row == Row::Wall {
                    self.run(Row::Wall, move |shared| {
                        let done = sensors::calibrate(shared, new.parse().ok());
                        let text =
                            done.map(|w| tf!("Motherboard and fans now count as {w} W.", w = w));
                        vec![Got::Note(Row::Wall, text.unwrap_or_else(|why| why))]
                    });
                } else {
                    self.store(f.key, new);
                }
            }
        }
        let fresh = self.box_for(f);
        self.edit = Some((f, fresh));
    }

    fn key(&mut self, vk: u16, ctrl: bool, shift: bool, ev: &Event) -> bool {
        let vk = VIRTUAL_KEY(vk);
        if let Some(i) = self.waits {
            if matches!(vk, VK_CONTROL | VK_SHIFT | VK_MENU | VK_LWIN | VK_RWIN) {
                return true;
            }
            if vk != VK_ESCAPE {
                // SAFETY: plain call.
                let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(i32::from(k.0)) } < 0;
                let held = [
                    (ctrl, MOD_CONTROL),
                    (shift, MOD_SHIFT),
                    (down(VK_MENU), MOD_ALT),
                    (down(VK_LWIN) || down(VK_RWIN), MOD_WIN),
                ];
                let mods = held.iter().filter(|h| h.0).fold(0, |all, h| all | h.1 .0);
                let chord = Chord { mods, vk: vk.0 };
                let other = 1 - i;
                match keys::allowed(chord) {
                    Ok(()) if self.chord(other) == Some(chord) => {
                        let text = tf!(
                            "{name} already has these keys.",
                            name = lang::get(SHORTCUT[other].1)
                        );
                        self.note(Row::Shortcuts, text);
                    }
                    Ok(()) => self.store(SHORTCUT[i].0, keys::save(chord)),
                    Err(why) => self.note(Row::Shortcuts, why),
                }
            }
            // After it is stored: the controller then takes the new ones.
            self.wait(None);
            return true;
        }
        if self.focused == Some(FIND) && !matches!(vk, VK_ESCAPE | VK_UP | VK_DOWN) {
            if vk == VK_RETURN {
                let first = self.results.first().copied();
                if let Some(row) = first {
                    self.act(RESULT + row as u32);
                    self.typed = true;
                }
                return first.is_some();
            }
            // The ends of the text are no reason to scroll.
            let inside = matches!(vk, VK_LEFT | VK_RIGHT | VK_HOME | VK_END);
            return self.find.on_event(ev) || inside;
        }
        let Some((f, text)) = &mut self.edit else {
            return match vk {
                VK_ESCAPE => self.back(),
                VK_BACK if self.back() => true,
                VK_BACK => {
                    self.out.push(Cmd::Close);
                    true
                }
                _ if ctrl || shift => false,
                _ => self.arrow(vk) || self.slide(vk),
            };
        };
        match vk {
            VK_RETURN if f.row == Row::Keep => {
                self.commit();
                if self.keep_waits() {
                    self.apply_keep();
                }
            }
            VK_RETURN => self.commit(),
            VK_ESCAPE => {
                let (f, text) = (*f, take(&mut text.text));
                if text == self.value(f) {
                    self.edit = Some((f, self.box_for(f)));
                    return self.back();
                }
                let fresh = self.box_for(f);
                self.edit = Some((f, fresh));
            }
            _ => {
                // The ends of the text are no reason to scroll.
                let inside = matches!(vk, VK_LEFT | VK_RIGHT | VK_HOME | VK_END);
                return text.on_event(ev) || inside;
            }
        }
        true
    }
}

const NOT_CLEARED: &str = n!("The history could not be cleared. Try again later.");

fn cpu_text(state: &pawnio::State) -> String {
    use pawnio::State::*;
    match state {
        Off => t!("Needs a small driver, because Windows does not tell programs this.").into(),
        Working => t!("Working on it\u{2026}").into(),
        Ready {
            version,
            ours: true,
        } => tf!(
            "Read with PawnIO {version}, which goes when you switch this off.",
            version = version
        ),
        Ready { version, .. } => tf!(
            "Read with PawnIO {version}, which another program has installed.",
            version = version
        ),
        NotInstalled => {
            t!("Not available: the driver is not installed. Switch this off and on to install it.")
                .into()
        }
        NoAnswer(why) => tf!("Not available: {why}", why = why),
        Unsupported => t!("Not available: this processor is not supported.").into(),
    }
}

impl Drop for Settings {
    fn drop(&mut self) {
        self.wait(None);
    }
}

/// How far beside its place a topic begins to come in.
pub(super) const WAY: f32 = 56.0;

impl Screen for Settings {
    fn draw(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        let part = self.turn.value();
        let there = self.topic.is_some();
        // Each comes in from its side, and is there when the other has nearly gone.
        let aside = |topic: bool| {
            let (away, side) = if topic {
                (1.0 - part, 1.0)
            } else {
                (part, -0.5)
            };
            ((side * WAY * away, 0.0), 1.0 - 1.4 * away)
        };
        if part != f32::from(u8::from(there)) {
            // What goes is only seen any more, where it was.
            let at = rect(r.x, r.y + self.now - self.other, r.w, r.h);
            let (shift, alpha) = aside(!there);
            if alpha > 0.0 {
                ui.only_drawn(|ui| g.aside(shift, alpha, |g| _ = self.page(g, ui, at, !there, t)));
            }
        }
        self.spots.clear();
        self.places.clear();
        let (shift, alpha) = aside(there);
        let from = ui.widgets.len();
        let mut height = 0.0;
        g.aside(shift, alpha, |g| height = self.page(g, ui, r, there, t));
        self.height = height;

        if let Some(row) = self.seek.take() {
            let spot = self.spots.iter().find(|s| s.0 == row);
            if let Some(&(_, y, h)) = spot.filter(|s| s.1 < self.now || s.1 + s.2 > self.now + r.h)
            {
                self.to_y = Some((y + h / 2.0 - r.h / 2.0).min(y - 8.0).max(0.0));
            }
            let mine = |w: &&Widget| (row.id(0)..row.id(0x10)).contains(&w.id) && w.focusable();
            // What is chosen, where something is.
            let mut all = ui.widgets[from..].iter().filter(mine);
            let first = all.clone().find(|w| w.selected).or_else(|| all.next());
            self.focus = first.map(|w| w.id).or(self.focus);
        }
        ui.keyboard |= take(&mut self.typed);
        if let Some(id) = self.focus.take().filter(|_| ui.keyboard) {
            ui.focus = Some(id);
        }
    }

    fn scroll(&mut self, now: f32) -> Option<f32> {
        let to = self.to_y.take();
        self.now = to.unwrap_or(now);
        to
    }

    fn on_event(&mut self, ev: &Event) -> bool {
        match *ev {
            // The keys go to another window now, and ours have to work there.
            // SAFETY: plain call.
            Event::Tick if self.waits.is_some() && unsafe { GetActiveWindow() }.is_invalid() => {
                self.wait(None);
            }
            // The progress of a move.
            Event::Tick if place::shown().is_some() => {}
            Event::Tick => {
                self.lit = self.lit.and_then(|(row, n)| Some((row, n.checked_sub(1)?)));
                // What is measured now is on the scales.
                return self.lit.is_some() || self.topic == Some(Topic::Heat);
            }
            Event::MouseDown { .. }
            | Event::MouseMove { .. }
            | Event::MouseUp { .. }
            | Event::MouseLeave => return self.pulled(ev),
            Event::Action(id) => self.act(id),
            Event::QueryDone => return self.read_update(),
            Event::Answer { tag, button: 1, .. } => self.agreed(tag),
            Event::Focus(id) => {
                self.commit();
                let field = FIELDS.iter().find(|f| Some(f.row.id(f.part)) == id);
                self.edit = field.map(|f| (f, self.box_for(f)));
                self.focused = id;
                self.wait(None);
            }
            Event::Key { vk, ctrl, shift } => return self.key(vk, ctrl, shift, ev),
            Event::Char(_) if self.focused == Some(FIND) => _ = self.find.on_event(ev),
            Event::Char(_) => {
                let Some((f, text)) = &mut self.edit else {
                    return false;
                };
                self.notes.retain(|n| n.0 != f.row);
                text.on_event(ev);
            }
            _ => return false,
        }
        true
    }

    fn on_reply(&mut self, id: u64, reply: Reply) -> bool {
        if self.trimming == Some(id) {
            self.trimming = None;
            if reply == Reply::Done {
                self.note(Row::Keep, t!("What was older is deleted."));
                self.run(Row::History, |s| vec![Got::Size(history_size(s))]);
            } else {
                self.note(
                    Row::Keep,
                    t!("Not everything could be deleted now. It is done bit by bit while recording."),
                );
            }
            return true;
        }
        if self.clearing == Some(id) {
            self.clearing = None;
            if reply == Reply::Done {
                self.note(Row::Clear, t!("The history is cleared."));
                self.run(Row::History, |s| vec![Got::Size(history_size(s))]);
            } else {
                self.note(Row::Clear, lang::get(NOT_CLEARED));
            }
            return true;
        }
        if self.hour_asked == Some(id) {
            if let Reply::Costs(c) = reply {
                self.hour = Some((c.total, c.secs)).filter(|h| h.1 >= 60 && h.0 > 0);
            }
            return true;
        }
        let Some(at) = self.busy.iter().position(|b| b.0 == id) else {
            return false;
        };
        let (_, row) = self.busy.swap_remove(at);
        self.placing = self.placing.filter(|p| p.0 != id);
        for got in self.from.try_iter().collect::<Vec<_>>() {
            match got {
                Got::Logon(state) => self.logon = Some(state),
                Got::Redirect(state) => self.redirect = Some(state),
                Got::Size(size) => self.size = Some(size),
                Got::Dumps(files, bytes) => self.dumps = (files, bytes),
                Got::Note(row, text) => self.note(row, text),
                Got::Plan(Some(plan)) => self.ask_move(plan),
                Got::Plan(None) => {}
                Got::Rules(rules) => self.ask_repair(&rules),
            }
        }
        if reply == Reply::Failed {
            self.note(row, t!("This did not work. Try again."));
        }
        true
    }

    fn commands(&mut self) -> Vec<Cmd> {
        take(&mut self.out)
    }

    fn title(&self) -> Title {
        let (icon, text) = match self.topic {
            Some(topic) => (TitleIcon::Back(BACK), topic.name()),
            None => (TitleIcon::Icon("settings"), t!("Settings")),
        };
        let text = text.into();
        Title { icon, text }
    }

    fn height(&self) -> f32 {
        self.height
    }
}
