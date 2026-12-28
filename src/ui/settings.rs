//! Side panel with the settings. S9.
//!
//! Widget IDs and actions from `0x6000_0000`, requests with owner 6: see `screens.rs`.
//!
//! What is stored is read from `Shared::settings` for each frame, so a change from elsewhere is
//! seen too. What belongs to Windows is read on a thread of its own, when the panel opens and
//! after each change: a switch shows what is, not what was wished.

use std::mem::take;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetActiveWindow, GetKeyState, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, VIRTUAL_KEY,
    VK_CONTROL, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_LWIN, VK_MENU, VK_RETURN, VK_RIGHT,
    VK_RWIN, VK_SHIFT,
};

use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::db;
use crate::dump;
use crate::place::{self, Place, Plan, Trouble};
use crate::recorder::{lock, Notice, Reply, Shared, WriterMsg};
use crate::sensors::{self, pawnio};
use crate::setup::taskmgr::{self, Redirect};
use crate::setup::{self, task};
use crate::single;
use crate::system::locks;
use crate::ui::dialog::{Dialog, Look};
use crate::ui::gfx::{Align, Gfx, Rect};
use crate::ui::keys::{self, Chord};
use crate::ui::kit::{self, edge, font, rect};
use crate::ui::parts::{self, INDENT, NAME, SMALL, TEXT as BODY};
use crate::ui::screens::{Cmd, Panel, Screen, Title, TitleIcon};
use crate::ui::theme::{self, Mode, Theme};
use crate::ui::widgets::{high_contrast_theme, Event, Menu, MenuItem, Role, TextBox, Ui, Widget};
use crate::ui::{ai_panel, fmt, window, WM_KEYS};

// Rows that would do nothing yet. True shows the row; whoever builds what is named does that.
/// `taskmgr::state` and `set`: S3.
const TASKMGR: bool = true;
/// Whoever reads `tabs_hidden`: S12.
const TABS: bool = true;
/// Whoever reads `hotkey_show` and `hotkey_pause`, and `keys.rs`: S10.
const SHORTCUTS: bool = true;
/// Whoever reads `confirm_kill`: A6.
const ASK_KILL: bool = true;
/// Whoever reads `confirm_disable`: A6.
const ASK_DISABLE: bool = true;
/// `sensors::set_cpu_temp`: P4, with the driver of P2.
const CPU_TEMP: bool = true;
/// The first temperature on the screen: P5.
const TEMP_UNIT: bool = true;
/// Whoever reads `temp_max_cpu`, `temp_max_gpu` and `temp_max_disk`: phase 4's event.
const LIMITS: bool = true;
/// Whoever reads `price_kwh` and `currency`: P6.
const PRICE: bool = true;
/// Whoever reads `psu_efficiency`: P4.
const SUPPLY: bool = true;
/// `sensors::calibrate`: P4.
const WALL: bool = true;
/// Whoever reads `pause_rules`: S10.
const PAUSE_RULES: bool = true;
/// Whoever reads `Shared::paused`: S10.
const PAUSE: bool = true;
/// `taskmgr::open_original`: S3.
const ORIGINAL: bool = true;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Row {
    Start,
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
    /// Shown only while there is a history.
    Clear,
}

/// From top to bottom, and whether it is shown. What most people look for comes first.
const ROWS: [(Row, bool); 23] = [
    (Row::Start, true),
    (Row::Taskmgr, TASKMGR),
    (Row::Theme, true),
    (Row::Accent, true),
    (Row::TempUnit, TEMP_UNIT),
    (Row::Tabs, TABS),
    (Row::Shortcuts, SHORTCUTS),
    (Row::Ai, ai_panel::READY),
    (Row::AskKill, ASK_KILL),
    (Row::AskDisable, ASK_DISABLE),
    (Row::Pause, PAUSE),
    (Row::History, true),
    (Row::Dumps, true),
    (Row::Clear, true),
    (Row::CpuTemp, CPU_TEMP),
    (Row::Limits, LIMITS),
    (Row::Price, PRICE),
    (Row::PauseRules, PAUSE_RULES),
    (Row::Supply, SUPPLY),
    (Row::Wall, WALL),
    (Row::Original, ORIGINAL),
    (Row::About, true),
    (Row::Exit, true),
];

/// The group that is closed until it is asked for.
const RARE: &str = "More settings";

const IDS: u32 = 0x6000_0000;
/// Of what a row has: its control, its title, its gray text, a message, and from `MORE` the rest.
const TITLE: u32 = 1;
const TEXT: u32 = 2;
const NOTE: u32 = 3;
const MORE: u32 = 4;
/// The heading above the first row of a group.
const HEADING: u32 = 0xF;
/// Opens and closes `RARE`.
const UNFOLD: u32 = IDS + 0x1000;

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

    /// The heading under which it stands.
    fn group(self) -> &'static str {
        match self {
            Row::Start
            | Row::Taskmgr
            | Row::Theme
            | Row::Accent
            | Row::TempUnit
            | Row::Tabs
            | Row::Shortcuts
            | Row::Ai => "General",
            Row::AskKill | Row::AskDisable => "Apps",
            Row::Pause | Row::History | Row::Dumps | Row::Clear => "Recording",
            Row::CpuTemp | Row::Limits | Row::Price => "Temperature and power",
            Row::PauseRules | Row::Supply | Row::Wall | Row::Original => RARE,
            Row::About | Row::Exit => "Task Control",
        }
    }

    /// The setting behind a switch that is on unless it was switched off.
    fn switch_key(self) -> Option<&'static str> {
        match self {
            Row::AskKill => Some("confirm_kill"),
            Row::AskDisable => Some("confirm_disable"),
            Row::PauseRules => Some("pause_rules"),
            _ => None,
        }
    }
}

/// What a text box takes. Empty is always right and means the default.
#[derive(Clone, Copy)]
enum Takes {
    Whole(u32, u32),
    /// From 0 up to this.
    Decimal(u32),
    /// So many characters.
    Text(usize),
}

struct Field {
    row: Row,
    part: u32,
    key: &'static str,
    /// For the screen reader.
    name: &'static str,
    /// Before and after the box.
    label: &'static str,
    unit: &'static str,
    hint: &'static str,
    takes: Takes,
}

#[rustfmt::skip]
const FIELDS: [Field; 7] = [
    Field { row: Row::Limits, part: MORE, key: "temp_max_cpu", name: "Critical temperature of the CPU in \u{b0}C",
        label: "CPU", unit: "\u{b0}C", hint: "None", takes: Takes::Whole(40, 120) },
    Field { row: Row::Limits, part: MORE + 1, key: "temp_max_gpu", name: "Critical temperature of the GPU in \u{b0}C",
        label: "GPU", unit: "\u{b0}C", hint: "None", takes: Takes::Whole(40, 120) },
    Field { row: Row::Limits, part: MORE + 2, key: "temp_max_disk", name: "Critical temperature of disks in \u{b0}C",
        label: "Disks", unit: "\u{b0}C", hint: "None", takes: Takes::Whole(40, 120) },
    Field { row: Row::Price, part: 0, key: "price_kwh", name: "Price of one kWh",
        label: "", unit: "", hint: "None", takes: Takes::Decimal(1_000_000) },
    Field { row: Row::Price, part: MORE, key: "currency", name: "Currency",
        label: "", unit: "", hint: "Auto", takes: Takes::Text(8) },
    Field { row: Row::Supply, part: 0, key: "psu_efficiency", name: "Power supply efficiency in percent",
        label: "", unit: "%", hint: "90", takes: Takes::Whole(50, 100) },
    Field { row: Row::Wall, part: 0, key: "wall_watts", name: "Wall meter reading in watts",
        label: "", unit: "W", hint: "None", takes: Takes::Whole(1, 5000) },
];

/// Setting and name of what `tabs_hidden` can have.
pub const TAB_NAMES: [(&str, &str); 8] = [
    ("cpu", "CPU"),
    ("memory", "Memory"),
    ("disk", "Disk"),
    ("gpu", "GPU"),
    ("net", "Net"),
    ("processes", "Processes"),
    ("temp", "Temp"),
    ("power", "Power"),
];

const UNITS: [(&str, &str); 2] = [("c", "Celsius (\u{b0}C)"), ("f", "Fahrenheit (\u{b0}F)")];

const SHORTCUT: [(&str, &str, Option<Chord>); 2] = [
    (
        "hotkey_show",
        "Show the window",
        Some(Chord {
            mods: MOD_WIN.0 | MOD_CONTROL.0,
            vk: b'A' as u16,
        }),
    ),
    ("hotkey_pause", "Pause recording", None),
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
    Choice(&'static str),
    Button {
        text: &'static str,
        name: &'static str,
        look: Look,
        /// 0 is the ID of the control.
        action: u32,
    },
}

struct Settings {
    shared: Arc<Shared>,
    rows: Vec<Row>,
    /// This is the installed copy.
    installed: bool,
    /// `None` until it is read.
    logon: Option<Result<bool, String>>,
    redirect: Option<Redirect>,
    size: Option<Option<u64>>,
    /// Saved memory dumps: files and bytes.
    dumps: (u32, u64),
    /// Requests on their way.
    busy: Vec<(u64, Row)>,
    clearing: Option<u64>,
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
    /// `RARE` is open.
    more: bool,
    /// The last result or complaint of a row.
    notes: Vec<(Row, String)>,
    /// A menu to open with the next frame.
    menu: Option<Row>,
    out: Vec<Cmd>,
    height: f32,
}

pub fn open(shared: &Arc<Shared>) -> Option<Box<dyn Screen>> {
    let mut panel = Settings::new(shared, setup::installed());
    panel.read();
    if let Some(news) = place::take_news().filter(|n| !n.is_empty()) {
        panel.note(Row::History, news);
    }
    Some(Box::new(panel))
}

/// The text to store, or why it is refused.
fn check(takes: Takes, text: &str) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(String::new());
    }
    match takes {
        Takes::Whole(min, max) => {
            let v = text.parse().ok().filter(|v| (min..=max).contains(v));
            v.map(|v: u32| v.to_string())
                .ok_or(format!("Enter a whole number from {min} to {max}."))
        }
        Takes::Decimal(max) => {
            let v = text.replace(',', ".").parse().ok();
            v.filter(|v| (0.0..=f64::from(max)).contains(v))
                .map(|v| v.to_string())
                .ok_or(format!("Enter a number from 0 to {max}."))
        }
        Takes::Text(most) if text.chars().count() > most => {
            Err(format!("Enter up to {most} characters."))
        }
        Takes::Text(_) => Ok(text.into()),
    }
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

/// Runs the installer and waits for it. It has messages of its own and, if all goes well, ends
/// this copy.
fn install() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let run = Command::new(exe)
        .arg("--install")
        .creation_flags(CREATE_NO_WINDOW.0)
        .status();
    match run {
        Ok(code) if code.success() => Ok(()),
        Ok(_) => Err("Task Control was not installed.".into()),
        Err(e) => Err(format!("The installation did not start. {e}")),
    }
}

impl Settings {
    fn new(shared: &Arc<Shared>, installed: bool) -> Settings {
        let (to, from) = channel();
        Settings {
            shared: shared.clone(),
            rows: ROWS.iter().filter(|r| r.1).map(|r| r.0).collect(),
            installed,
            logon: None,
            redirect: None,
            size: None,
            dumps: (0, 0),
            busy: Vec::new(),
            clearing: None,
            placing: None,
            plan: None,
            from,
            to,
            edit: None,
            waits: None,
            more: false,
            notes: Vec::new(),
            menu: None,
            out: Vec::new(),
            height: 0.0,
        }
    }

    // --- Values ---

    /// Asks for what is not in `Shared::settings`.
    fn read(&mut self) {
        if self.installed {
            self.run(Row::Start, |_| vec![Got::Logon(logon())]);
        }
        if self.rows.contains(&Row::Taskmgr) {
            self.run(Row::Taskmgr, |_| vec![Got::Redirect(taskmgr::state())]);
        }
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
                Some(Err(why)) => ("power", "Start with Windows", why.as_str()),
                _ => (
                    "power",
                    "Start with Windows",
                    "Records from the moment you sign in, without opening the window.",
                ),
            },
            Row::Start => (
                "power",
                "Install Task Control",
                "This copy does not start by itself. Installing puts it into Program Files and starts it with Windows.",
            ),
            Row::Taskmgr => (
                "speedometer_middle",
                "Replace Task Manager",
                match self.redirect {
                    Some(Redirect::NotInstalled) => "Install Task Control to use this.",
                    Some(Redirect::Other) => {
                        "Another program already replaces Task Manager. Switch it off there first."
                    }
                    _ => "Ctrl+Shift+Esc opens Task Control while it is running.",
                },
            ),
            Row::Theme if high_contrast_theme(t) => {
                ("sun", "Theme", "Seen once Windows' contrast theme is switched off.")
            }
            Row::Theme => (if t.dark { "moon" } else { "sun" }, "Theme", ""),
            Row::Accent => ("", "Accent color", ""),
            Row::Tabs => ("widget", "Visible tabs", ""),
            Row::Shortcuts => (
                "keyboard",
                "Keyboard shortcuts",
                "Choose one, then press the new keys. Esc keeps the old ones.",
            ),
            Row::Ai => (
                "user",
                "Your AI",
                match ai_panel::is_on(&self.shared) {
                    true => "It can look at this PC and flag what seems wrong. Only you can act.",
                    false => "Let Claude or another AI look at this PC. Only you can act.",
                },
            ),
            Row::AskKill => ("close_square", "Ask before ending an app", ""),
            Row::AskDisable => ("forbidden_circle", "Ask before disabling an app", ""),
            Row::CpuTemp => {
                let state = lock(&self.shared.cpu_temp).clone();
                return ("cpu", "CPU temperature", cpu_text(&state));
            }
            Row::TempUnit => ("temperature", "Temperature unit", ""),
            Row::Limits => (
                "danger_triangle",
                "Critical temperature",
                "Hotter than this is an event. Leave a box empty for no warning.",
            ),
            Row::Price => (
                "dollar_minimalistic",
                "Electricity price",
                "Of one kWh, and its currency. Without a price, only kWh are shown.",
            ),
            Row::Supply => (
                "plug_circle",
                "Power supply efficiency",
                "The part that reaches the PC. Leave it empty if you do not know it.",
            ),
            Row::Wall => (
                "bolt",
                "Wall meter reading",
                "If you have a power meter, enter what it shows now. It makes the estimate for the whole PC better.",
            ),
            Row::PauseRules => (
                "shield",
                "Keep app rules while paused",
                "Priorities and disabled apps stay in force while recording is paused.",
            ),
            Row::Pause => (
                "pause",
                "Pause recording",
                "Closes the window. Opening it again ends the pause.",
            ),
            Row::History => {
                return ("database", "History", self.history_text());
            }
            Row::Clear => ("history", "Clear the history", ""),
            Row::Dumps => {
                let (files, bytes) = self.dumps;
                let s = if files == 1 { "file" } else { "files" };
                let text = format!("{files} {s}, {}", fmt::bytes(bytes));
                return ("database", "Memory dumps", text);
            }
            Row::Original => (
                "monitor",
                "Windows Task Manager",
                "Opens the one that comes with Windows.",
            ),
            Row::About => ("info_circle", "About Task Control", ""),
            Row::Exit => (
                "close_circle",
                "Exit Task Control",
                "Recording stops until you start it again.",
            ),
        };
        (icon, title, text.into())
    }

    fn control(&self, row: Row, t: &Theme) -> Control {
        let enabled = !self.busy.iter().any(|b| b.1 == row);
        let button = |text, name| Control::Button {
            text,
            name,
            look: Look::Plain,
            action: 0,
        };
        if let Some(key) = row.switch_key() {
            let on = self.setting(key) != "0";
            return Control::Switch { on, enabled };
        }
        match row {
            Row::Start if self.installed => match self.logon {
                None => Control::Word("Reading\u{2026}"),
                Some(Err(_)) => Control::None,
                Some(Ok(on)) => Control::Switch { on, enabled },
            },
            Row::Start if !enabled => Control::Word("Installing\u{2026}"),
            Row::Start => button("Install", "Install Task Control"),
            Row::Taskmgr => match &self.redirect {
                None => Control::Word("Reading\u{2026}"),
                Some(Redirect::NotInstalled | Redirect::Other) => Control::None,
                Some(state) => Control::Switch {
                    on: *state == Redirect::On,
                    enabled,
                },
            },
            Row::Theme => {
                let mode = window::chosen(t).0;
                let known = window::MODES.iter().find(|m| m.2 == mode);
                Control::Choice(known.map_or("", |m| m.1))
            }
            Row::Accent => {
                let accent = window::chosen(t).1;
                let known = window::ACCENTS.iter().find(|a| a.2 == accent);
                Control::Choice(known.map_or("", |a| a.1))
            }
            Row::CpuTemp => Control::Switch {
                on: self.setting("cpu_temp") == "1",
                enabled: enabled && *lock(&self.shared.cpu_temp) != pawnio::State::Working,
            },
            Row::TempUnit => {
                Control::Choice(UNITS[usize::from(self.setting("temp_unit") == "f")].1)
            }
            Row::Pause => button("Pause", "Pause recording"),
            Row::History => {
                let moving = place::shown();
                let place = self.place();
                match self.placing {
                    _ if moving.is_some_and(|m| m.last) => Control::Word("Almost done\u{2026}"),
                    _ if moving.is_some() => button("Cancel", "Cancel the move"),
                    Some((_, word)) => Control::Word(word),
                    None if place.trouble.is_some() || place.given => Control::None,
                    None if self.shared.data_dir.is_none() => Control::None,
                    None => button("Change\u{2026}", "Change the folder of the history"),
                }
            }
            Row::Clear if self.clearing.is_some() => Control::Word("Clearing\u{2026}"),
            Row::Clear => Control::Button {
                text: "Clear",
                name: "Clear the history",
                // The question before it is the warning.
                look: Look::Plain,
                action: 0,
            },
            Row::Dumps if !enabled => Control::Word("Deleting\u{2026}"),
            Row::Dumps if self.dumps.0 == 0 => Control::None,
            Row::Dumps => button("Delete all", "Delete all memory dumps"),
            Row::Ai => button("Open", "Open Your AI"),
            Row::Original => button("Open", "Open Windows Task Manager"),
            Row::About => Control::Button {
                text: "Show",
                name: "About Task Control",
                look: Look::Plain,
                action: window::ABOUT,
            },
            Row::Exit => Control::Button {
                text: "Exit",
                name: "Exit Task Control",
                look: Look::Plain,
                action: window::EXIT,
            },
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
        if id == UNFOLD {
            self.more = !self.more;
            return;
        }
        let mut rows = self.rows.iter().copied();
        let Some(row) = rows.find(|r| (r.id(0)..r.id(0x10)).contains(&id)) else {
            return;
        };
        self.notes.retain(|n| n.0 != row);
        let part = id - row.id(0);
        if let Some(key) = row.switch_key() {
            let on = self.setting(key) != "0";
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
                "Install Task Control?",
                format!(
                    "The program is put into {} and starts with Windows from then on. This window closes and the installed copy opens. Your history stays.",
                    setup::DIR
                ),
                ("Install", Look::Main),
            ),
            (Row::Taskmgr, _) if self.redirect == Some(Redirect::On) => self.replace(false),
            (Row::Taskmgr, _) => self.ask(
                row,
                "Replace Task Manager?",
                "Ctrl+Shift+Esc and every other way to Task Manager then open Task Control, while it is running.\n\nSome antivirus programs report this setting, because harmful programs use the same one. If yours does, switch this off again.\n\nYou do not need it: Win+Ctrl+A opens Task Control without it.",
                ("Replace", Look::Main),
            ),
            (Row::TempUnit, MORE..) => {
                self.store("temp_unit", UNITS[(part - MORE) as usize % 2].0.into());
            }
            (Row::Theme | Row::Accent | Row::TempUnit, _) => self.menu = Some(row),
            (Row::Tabs, MORE..) => {
                let hidden = self.setting("tabs_hidden");
                let new = flip(&hidden, TAB_NAMES[(part - MORE) as usize % 8].0);
                if new.split(',').count() < TAB_NAMES.len() {
                    self.store("tabs_hidden", new);
                } else {
                    self.note(row, "One tab has to stay.");
                }
            }
            (Row::Shortcuts, MORE..) => self.wait(Some((part - MORE) as usize % 2)),
            (Row::CpuTemp, _) if self.setting("cpu_temp") == "1" => self.switch_cpu_temp(false),
            (Row::CpuTemp, _) => self.ask(
                row,
                "Turn on CPU temperature?",
                "Windows does not tell programs the CPU temperature. To read it, Task Control installs PawnIO, a small signed driver that comes with Task Control.\n\nIt is removed again when you switch this off or uninstall Task Control. If another program has installed PawnIO already, that one is used and stays.",
                ("Turn on", Look::Main),
            ),
            (Row::Ai, _) => self.out.push(Cmd::Open(Panel::Ai)),
            (Row::Pause, _) => self.shared.paused.store(true, Relaxed),
            (Row::History, AGAIN) => self.do_place("Trying\u{2026}", |shared, place| {
                place::try_again(shared, place)
            }),
            (Row::History, CHOOSE) => self.choose(),
            (Row::History, REPAIR) => {
                let place = self.place();
                self.placing("Looking\u{2026}", move |_| {
                    vec![Got::Rules(place::rules_to_go(&place))]
                });
            }
            (Row::History, STANDARD) => {
                let dir = self.place().dir;
                self.ask_tag(
                    ASK_STANDARD,
                    "Use the standard folder?",
                    format!(
                        "From now on the history is in {}. If there is none, a new one begins.\n\nThe history in {} stays there. To use it again, choose that place with \"Change\".",
                        single::DATA_DIR,
                        dir.display()
                    ),
                    ("Use it", Look::Main),
                );
            }
            (Row::History, _) if place::shown().is_some() => place::cancel(),
            (Row::History, _) => self.choose(),
            (Row::Clear, _) => self.ask(
                row,
                "Clear the history?",
                "All graphs and app times recorded until now are deleted, and the free space history of your disks. This cannot be undone.\n\nEvents, disk health, settings and app rules stay. Recording goes on.",
                ("Clear", Look::Danger),
            ),
            (Row::Dumps, _) => self.ask(
                row,
                "Delete all memory dumps?",
                "Every memory dump that Task Control has saved is deleted. This cannot be undone.",
                ("Delete all", Look::Danger),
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
            buttons: vec![("Cancel".into(), Look::Plain), (yes.0.into(), yes.1)],
        }));
    }

    /// The user has said yes to the question of `row`.
    fn agreed(&mut self, tag: u32) {
        if tag == Row::Start as u32 {
            self.run(Row::Start, |_| {
                let failed = install().err();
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
            self.placing("Starting\u{2026}", move |shared| {
                if let Err(why) = place::go(shared, &plan) {
                    // The panel may be closed by now.
                    if to.send(Got::Note(Row::History, why.clone())).is_err() {
                        shared.notify(Notice::Say {
                            title: "The data was not moved".into(),
                            text: why,
                            warning: true,
                        });
                    }
                }
                Vec::new()
            });
        } else if tag == ASK_REPAIR {
            self.do_place("Repairing\u{2026}", place::repair);
        } else if tag == ASK_STANDARD {
            self.do_place("Working\u{2026}", place::use_standard);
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
                self.note(Row::Clear, NOT_CLEARED);
            }
        }
    }

    // --- The data folder ---

    fn place(&self) -> Place {
        self.shared.place.get().cloned().unwrap_or_else(|| Place {
            dir: self.shared.data_dir.clone().unwrap_or_default(),
            given: false,
            standard: true,
            trouble: None,
        })
    }

    fn history_text(&self) -> String {
        let place = self.place();
        let dir = place.dir.display();
        if let Some(m) = place::shown() {
            return format!(
                "Copying to the new folder: {} of {}.",
                fmt::bytes(m.done),
                fmt::bytes(m.total)
            );
        }
        let why_not;
        let off = match &place.trouble {
            Some(Trouble::Link(at)) => {
                why_not = format!("{} is a link to another place, and other programs could change where it leads. So nothing is recorded. Use a folder without a link.", at.display());
                &why_not
            }
            Some(Trouble::Missing) => "This folder cannot be found, so nothing is recorded. Connect its drive and try again.",
            Some(Trouble::NotOurs(why)) => {
                why_not = format!("Other programs can change this folder, and {why}. So nothing is recorded, and its rights are left as they are. Choose another folder.");
                &why_not
            }
            Some(Trouble::Rights) => "Other programs were let into this folder, so nothing is recorded until it is repaired.",
            _ if self.shared.data_dir.is_none() => "This folder is a link, belongs to somebody else or cannot be opened, so nothing is recorded.",
            _ => "",
        };
        if !off.is_empty() {
            return format!("{dir}\n{off}");
        }
        let size = match self.size {
            None => "Reading its size\u{2026}".into(),
            Some(None) => "Its size could not be read.".into(),
            Some(Some(bytes)) => fmt::bytes(bytes),
        };
        let given = if place.given {
            "\nThis folder was given with --data at the start, so it cannot be changed here."
        } else {
            ""
        };
        format!("{dir}\n{size}{given}")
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
        let Place {
            dir: from, trouble, ..
        } = self.place();
        let plan = match trouble {
            None => place::plan,
            Some(_) => place::plan_without,
        };
        self.placing("Choosing\u{2026}", move |shared| {
            if let Err(why) = place::nothing_suspended(shared) {
                return vec![Got::Note(Row::History, why)];
            }
            let plan = locks::pick(true).map(|dir| plan(&dir, &from));
            vec![match plan.transpose() {
                Ok(plan) => Got::Plan(plan),
                Err(why) => Got::Note(Row::History, why),
            }]
        });
    }

    fn ask_repair(&mut self, rules: &[String]) {
        // With more, the text is cut in the smallest window.
        const SHOWN: usize = 4;
        let mut text = format!("{}\n\nOther programs were given rights to this folder, for example by \"Continue\" in Explorer. Since then they could have read or changed the history, and Task Control cannot tell whether they did.\n\nRepairing lets only administrators in again. Recording goes on with the history that is there.", self.place().dir.display());
        if !rules.is_empty() {
            text += "\n\nThese rules are removed, as another program could have made them. You can set them again:";
            for rule in rules.iter().take(SHOWN) {
                text += &format!("\n{rule}");
            }
            if rules.len() > SHOWN {
                text += &format!("\nand {} more", rules.len() - SHOWN);
            }
        }
        self.ask_tag(
            ASK_REPAIR,
            "Repair the data folder?",
            text,
            ("Repair", Look::Main),
        );
    }

    fn ask_move(&mut self, plan: Plan) {
        let (from, to) = (plan.from.display(), plan.to.display());
        if plan.there {
            let text = format!("{to} has a history of Task Control already.\n\nThe history in {from} stays there and is not shown any more. The window closes for a moment.");
            self.ask_tag(
                MOVE,
                "Use the history that is there?",
                text,
                ("Use it", Look::Main),
            );
        } else if plan.begin {
            let text = format!("A new history begins in {to}.\n\nThe folder {from} stays as it is and is not used any more. The window closes for a moment.");
            self.ask_tag(MOVE, "Begin a new history?", text, ("Begin", Look::Main));
        } else {
            let dumps = if plan.dumps {
                ", with the memory dumps"
            } else {
                ""
            };
            let size = fmt::bytes(plan.bytes);
            let text = format!("From: {from}\nTo: {to}\nSize: {size}{dumps}\n\nRecording pauses while the history is copied. Then the window closes for a moment, and the old files are deleted. Until then you can cancel.");
            self.ask_tag(MOVE, "Move the history?", text, ("Move", Look::Main));
        }
        self.plan = Some(plan);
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

    // --- Text boxes ---

    fn box_for(&self, f: &Field) -> TextBox {
        let text = self.setting(f.key);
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

    /// Stores what is in the box, or puts back what was there and says why.
    fn commit(&mut self) {
        let Some((f, text)) = self.edit.as_ref().map(|e| (e.0, e.1.text.clone())) else {
            return;
        };
        match check(f.takes, &text) {
            Err(why) => self.note(f.row, why),
            Ok(new) if new == self.setting(f.key) => {}
            Ok(new) => {
                self.notes.retain(|n| n.0 != f.row);
                if f.row == Row::Wall {
                    self.run(Row::Wall, move |shared| {
                        let done = sensors::calibrate(shared, new.parse().ok());
                        let text =
                            done.map(|w| format!("Motherboard and fans now count as {w} W."));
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
                        let text = format!("{} already has these keys.", SHORTCUT[other].1);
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
        let Some((f, text)) = &mut self.edit else {
            return false;
        };
        match vk {
            VK_RETURN => self.commit(),
            VK_ESCAPE => {
                let (f, text) = (*f, take(&mut text.text));
                if text == self.setting(f.key) {
                    self.edit = Some((f, self.box_for(f)));
                    return false;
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

    // --- Drawing ---

    /// The line that opens and closes `RARE`. Returns where it ends.
    fn draw_unfold(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        parts::ground(g, ui, UNFOLD, r, false, t);
        let icon = if self.more {
            "alt_arrow_down"
        } else {
            "alt_arrow_right"
        };
        let mid = r.y + r.h / 2.0;
        g.icon(icon, rect(r.x + 3.0, mid - 7.0, 14.0, 14.0), t.text);
        let at = rect(r.x + INDENT, r.y, r.w - INDENT, r.h);
        g.text(RARE, at, NAME, t.text, Align::Left);
        ui.add(Widget {
            action: UNFOLD,
            expanded: Some(self.more),
            ..Widget::new(UNFOLD, Role::Button, r, RARE)
        });
        r.y + r.h
    }

    /// Draws a row from `top` down and returns where it ends.
    fn draw_row(&mut self, g: &mut Gfx, ui: &mut Ui, at: Rect, row: Row, t: &Theme) -> f32 {
        let (x, w, end) = (at.x, at.w, at.x + at.w);
        let (icon, title, text) = self.words(row, t);
        let control = self.control(row, t);
        let note = self.notes.iter().find(|n| n.0 == row).map(|n| n.1.clone());
        let more = matches!(row, Row::Tabs | Row::Shortcuts | Row::Limits);
        let band = rect(x, at.y + 6.0, w, 28.0);

        if row == Row::Accent {
            let dot = rect(x + 2.0, band.y + 6.0, 16.0, 16.0);
            g.rrect(dot, 8.0, Some(t.accent), edge(t));
        } else {
            g.icon(icon, rect(x, band.y + 4.0, 20.0, 20.0), t.text);
        }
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
                kit::switch(g, ui, id, band, title, on, enabled, t);
            }
            Control::Choice(text) => {
                left -= kit::choice_width(g, text);
                let r = rect(left, band.y, end - left, band.h);
                kit::choice(g, ui, id, r, text, format!("{title}, {text}"), t);
                if self.menu == Some(row) {
                    self.menu = None;
                    let items = self.items(row, t);
                    let owner = id;
                    ui.open_menu(Menu {
                        owner,
                        anchor: r,
                        items,
                    });
                }
            }
            Control::Button {
                text,
                name,
                look,
                action,
            } => {
                left -= kit::button_width(g, text);
                let r = rect(left, band.y, end - left, band.h);
                kit::button(g, ui, id, r, text, look, true, t);
                if let Some(w) = ui.widgets.last_mut() {
                    w.name = name.into();
                    w.action = if action == 0 { id } else { action };
                }
            }
        }
        if !more {
            let mine = FIELDS.iter().filter(|f| f.row == row);
            for f in mine.collect::<Vec<_>>().into_iter().rev() {
                left = self.draw_field(g, ui, f, left, band.y, t) - 8.0;
            }
        }
        let head = rect(
            x + INDENT,
            band.y,
            (left - 8.0 - x - INDENT).max(0.0),
            band.h,
        );
        g.text(title, head, NAME, t.text, Align::Left);
        if !matches!(control, Control::Switch { .. }) {
            ui.add(Widget::new(row.id(TITLE), Role::Text, head, title));
        }

        // Everything else stands below the title, not below the icon.
        let (x, w) = (x + INDENT, (w - INDENT).max(0.0));
        let boxed = FIELDS.iter().any(|f| f.row == row);
        let mut y = band.y + band.h + if boxed { 3.0 } else { 0.0 };
        if more {
            y = self.draw_more(g, ui, rect(x, y + 4.0, w, 0.0), row, t);
        }
        for (part, text, weight, ink) in [
            (TEXT, text, 400, t.text_secondary),
            (NOTE, note.unwrap_or_default(), 500, t.text),
        ] {
            if text.is_empty() {
                continue;
            }
            let h = g.paragraph(&text, (x, y), w, font(13, weight), Some(ink));
            ui.add(Widget::new(
                row.id(part),
                Role::Text,
                rect(x, y, w, h),
                text,
            ));
            y += h + 4.0;
        }
        if row == Row::History {
            y = self.draw_place(g, ui, rect(x, y, w, 0.0), t);
        }
        y + 6.0
    }

    /// The part of a row that needs lines of its own, from `r.y` down. Returns where it ends.
    fn draw_more(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, row: Row, t: &Theme) -> f32 {
        match row {
            Row::Tabs => {
                let hidden = self.setting("tabs_hidden");
                let col = r.w / 4.0;
                for (i, (key, name)) in TAB_NAMES.iter().enumerate() {
                    let at = rect(
                        r.x + (i % 4) as f32 * col,
                        r.y + (i / 4) as f32 * 32.0,
                        col - 8.0,
                        28.0,
                    );
                    let on = !hidden.split(',').any(|h| h == *key);
                    kit::check(g, ui, row.id(MORE + i as u32), at, name, on, t);
                }
                r.y + 64.0
            }
            Row::Shortcuts => {
                let mut y = r.y;
                for (i, (_, name, _)) in SHORTCUT.iter().enumerate() {
                    let at = rect(r.x, y, r.w, 28.0);
                    g.text(name, at, BODY, t.text, Align::Left);
                    let text = match self.chord(i) {
                        _ if self.waits == Some(i) => "Press the new keys\u{2026}".into(),
                        Some(chord) => keys::show(chord),
                        None => "None".into(),
                    };
                    let w = kit::button_width(g, &text);
                    let at = rect(r.x + r.w - w, y, w, 28.0);
                    let id = row.id(MORE + i as u32);
                    let look = match self.waits == Some(i) {
                        true => Look::Main,
                        false => Look::Plain,
                    };
                    kit::button(g, ui, id, at, &text, look, true, t);
                    if let Some(w) = ui.widgets.last_mut() {
                        w.name = format!("{name}, {text}");
                    }
                    y += 32.0;
                }
                y
            }
            _ => {
                let col = (r.w - 40.0) / 3.0;
                for (i, f) in FIELDS.iter().filter(|f| f.row == row).enumerate() {
                    let x = r.x + i as f32 * (col + 20.0);
                    let left = self.draw_field(g, ui, f, x + col, r.y, t);
                    let at = rect(x, r.y, (left - 6.0 - x).max(0.0), 28.0);
                    g.text(f.label, at, BODY, t.text, Align::Left);
                }
                r.y + 36.0
            }
        }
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
        let shown = match &self.edit {
            Some((mine, text)) if mine.key == f.key => {
                text.draw(g, inner, f.hint, true, t);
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
                    f.hint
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

    fn items(&self, row: Row, t: &Theme) -> Vec<MenuItem> {
        let (mode, accent) = window::chosen(t);
        match row {
            Row::Theme => {
                let all = window::MODES.iter().enumerate();
                all.map(|(i, m)| MenuItem::new(m.1, window::THEME + i as u32).checked(m.2 == mode))
                    .collect()
            }
            Row::Accent => {
                let shade = if t.dark { Mode::Dark } else { Mode::Light };
                let all = window::ACCENTS.iter().enumerate();
                all.map(|(i, a)| {
                    MenuItem::new(a.1, window::ACCENT + i as u32)
                        .checked(a.2 == accent)
                        .swatch(theme::resolve(shade, a.2).accent)
                })
                .collect()
            }
            _ => {
                let f = usize::from(self.setting("temp_unit") == "f");
                let all = UNITS.iter().enumerate();
                all.map(|(i, u)| MenuItem::new(u.1, row.id(MORE + i as u32)).checked(i == f))
                    .collect()
            }
        }
    }
}

const NOT_CLEARED: &str = "The history could not be cleared. Try again later.";

fn cpu_text(state: &pawnio::State) -> String {
    use pawnio::State::*;
    match state {
        Off => "Needs a small driver, because Windows does not tell programs this.".into(),
        Working => "Working on it\u{2026}".into(),
        Ready { version, ours } => format!(
            "Read with PawnIO {version}, {}.",
            if *ours {
                "which goes when you switch this off"
            } else {
                "which another program has installed"
            }
        ),
        NotInstalled => {
            "Not available: the driver is not installed. Switch this off and on to install it."
                .into()
        }
        NoAnswer(why) => format!("Not available: {why}"),
        Unsupported => "Not available: this processor is not supported.".into(),
    }
}

impl Drop for Settings {
    fn drop(&mut self) {
        self.wait(None);
    }
}

impl Screen for Settings {
    fn draw(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        let mut y = r.y;
        // Groups by heading and space, no lines.
        let mut group = "";
        for row in self.rows.clone() {
            // Without dumps only what was just said about them stays.
            if row == Row::Dumps && self.dumps.0 == 0 && !self.notes.iter().any(|n| n.0 == row) {
                continue;
            }
            if row == Row::Clear && (self.shared.data_dir.is_none() || place::shown().is_some()) {
                continue;
            }
            if row.group() != group {
                group = row.group();
                y += if y > r.y { 16.0 } else { 8.0 };
                if group == RARE {
                    y = self.draw_unfold(g, ui, rect(r.x, y, r.w, parts::ROW_H), t);
                } else {
                    kit::heading(g, ui, row.id(HEADING), rect(r.x, y, r.w, 20.0), group, t);
                    y += 24.0;
                }
            }
            if group != RARE || self.more {
                y = self.draw_row(g, ui, rect(r.x, y, r.w, 0.0), row, t).round();
            }
        }
        y += 8.0;
        self.height = y - r.y;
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
            Event::Action(id) => self.act(id),
            Event::Answer { tag, button: 1, .. } => self.agreed(tag),
            Event::Focus(id) => {
                self.commit();
                let field = FIELDS.iter().find(|f| Some(f.row.id(f.part)) == id);
                self.edit = field.map(|f| (f, self.box_for(f)));
                self.wait(None);
            }
            Event::Key { vk, ctrl, shift } => return self.key(vk, ctrl, shift, ev),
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
        if self.clearing == Some(id) {
            self.clearing = None;
            if reply == Reply::Done {
                self.note(Row::Clear, "The history is cleared.");
                self.run(Row::History, |s| vec![Got::Size(history_size(s))]);
            } else {
                self.note(Row::Clear, NOT_CLEARED);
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
            self.note(row, "This did not work. Try again.");
        }
        true
    }

    fn commands(&mut self) -> Vec<Cmd> {
        take(&mut self.out)
    }

    fn title(&self) -> Title {
        Title {
            icon: TitleIcon::Icon("settings"),
            text: "Settings".into(),
        }
    }

    fn height(&self) -> f32 {
        self.height
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_BACK;

    use super::*;
    use crate::model::{Row as Second, SysVals};
    use crate::ui::gfx::testutil::out_dir;
    use crate::ui::theme::{resolve, Accent, Color};

    fn panel(rows: &[Row]) -> (Settings, Receiver<WriterMsg>) {
        let shared = Shared::new(Some(out_dir()));
        let (tx, rx) = channel();
        shared.writer.set(tx).ok().unwrap();
        let mut p = Settings::new(&shared, true);
        p.rows = rows.to_vec();
        (p, rx)
    }

    fn all() -> Vec<Row> {
        ROWS.iter().map(|r| r.0).collect()
    }

    fn stored(rx: &Receiver<WriterMsg>) -> Vec<(String, String)> {
        let msgs = rx.try_iter().map(|m| match m {
            WriterMsg::Setting(key, value) => (key, value),
            _ => panic!("not a setting"),
        });
        msgs.collect()
    }

    fn set(p: &Settings, key: &str, value: &str) {
        lock(&p.shared.settings).insert(key.into(), value.into());
    }

    fn press(p: &mut Settings, vk: VIRTUAL_KEY) -> bool {
        p.on_event(&Event::Key {
            vk: vk.0,
            ctrl: false,
            shift: false,
        })
    }

    fn light() -> Theme {
        resolve(Mode::Light, Accent::Teal)
    }

    #[test]
    fn numbers_are_checked() {
        let whole = |s| check(Takes::Whole(40, 120), s);
        for (text, value) in [
            ("", ""),
            (" ", ""),
            ("40", "40"),
            ("120", "120"),
            ("090", "90"),
        ] {
            assert_eq!(whole(text), Ok(value.into()), "{text}");
        }
        for text in ["39", "121", "90.5", "90,5", "-50", "x", "99999999999"] {
            assert_eq!(
                whole(text),
                Err("Enter a whole number from 40 to 120.".into())
            );
        }
        let price = |s| check(Takes::Decimal(1000), s);
        for (text, value) in [
            ("0,30", "0.3"),
            ("0.305", "0.305"),
            (".5", "0.5"),
            ("12", "12"),
        ] {
            assert_eq!(price(text), Ok(value.into()), "{text}");
        }
        for text in [",", "1001", "NaN", "inf", "-1"] {
            assert!(price(text).is_err(), "{text}");
        }
        assert_eq!(check(Takes::Text(3), " kr "), Ok("kr".into()));
        assert!(check(Takes::Text(3), "kr\u{e4}n").is_err());
    }

    /// Each switch, choice and tab: shows what somebody else has stored, and stores the other.
    #[test]
    fn what_can_be_switched_is_stored() {
        let (mut p, rx) = panel(&all());
        let t = light();
        for row in [Row::AskKill, Row::AskDisable, Row::PauseRules] {
            let key = row.switch_key().unwrap();
            let shown = |p: &Settings| p.control(row, &t);
            let is = |on| Control::Switch { on, enabled: true };
            assert_eq!(shown(&p), is(true), "{key}: the default");
            set(&p, key, "0");
            assert_eq!(shown(&p), is(false), "{key}");
            p.on_event(&Event::Action(row.id(0)));
            assert_eq!(shown(&p), is(true), "{key}");
            assert_eq!(stored(&rx), [(key.into(), "1".into())]);
        }
        assert_eq!(p.control(Row::TempUnit, &t), Control::Choice(UNITS[0].1));
        p.on_event(&Event::Action(Row::TempUnit.id(MORE + 1)));
        assert_eq!(p.control(Row::TempUnit, &t), Control::Choice(UNITS[1].1));
        assert_eq!(stored(&rx), [("temp_unit".into(), "f".into())]);

        for i in 0..8 {
            p.on_event(&Event::Action(Row::Tabs.id(MORE + i)));
        }
        let hidden = p.setting("tabs_hidden");
        assert_eq!(hidden, "cpu,memory,disk,gpu,net,processes,temp");
        assert_eq!(p.notes, [(Row::Tabs, "One tab has to stay.".into())]);
        p.on_event(&Event::Action(Row::Tabs.id(MORE + 1)));
        assert_eq!(p.setting("tabs_hidden"), "cpu,disk,gpu,net,processes,temp");
    }

    #[test]
    fn boxes_store_what_is_right_and_put_back_what_is_not() {
        let (mut p, rx) = panel(&all());
        for f in FIELDS.iter().filter(|f| f.row != Row::Wall) {
            let id = f.row.id(f.part);
            set(&p, f.key, "80");
            p.on_event(&Event::Focus(Some(id)));
            assert_eq!(p.edit.as_ref().unwrap().1.text, "80", "{}", f.key);
            p.on_event(&Event::Char('7'));
            press(&mut p, VK_LEFT);
            press(&mut p, VK_BACK);
            press(&mut p, VK_BACK);
            // Leaving the box is enough.
            p.on_event(&Event::Focus(None));
            let wrong = matches!(f.takes, Takes::Whole(..));
            assert_eq!(p.notes.iter().any(|n| n.0 == f.row), wrong, "{}", f.key);
            assert_eq!(p.setting(f.key), if wrong { "80" } else { "7" });
            assert_eq!(stored(&rx).len(), usize::from(!wrong));
            p.notes.clear();
        }
        // Enter stores and stays. Esc puts back first, and then is for the panel.
        p.on_event(&Event::Focus(Some(Row::Supply.id(0))));
        press(&mut p, VK_BACK);
        p.on_event(&Event::Char('5'));
        assert!(press(&mut p, VK_RETURN));
        assert_eq!(stored(&rx), [("psu_efficiency".into(), "85".into())]);
        p.on_event(&Event::Char('5'));
        assert!(press(&mut p, VK_ESCAPE));
        assert_eq!(p.edit.as_ref().unwrap().1.text, "85");
        assert!(!press(&mut p, VK_ESCAPE));
        p.on_event(&Event::Focus(None));
        assert!(stored(&rx).is_empty() && !press(&mut p, VK_RETURN));
    }

    #[test]
    fn what_changes_much_asks_first() {
        let (mut p, rx) = panel(&all());
        p.installed = false;
        p.redirect = Some(Redirect::Off);
        for (row, title) in [
            (Row::Start, "Install Task Control?"),
            (Row::Taskmgr, "Replace Task Manager?"),
            (Row::CpuTemp, "Turn on CPU temperature?"),
            (Row::Clear, "Clear the history?"),
            (Row::Dumps, "Delete all memory dumps?"),
        ] {
            p.on_event(&Event::Action(row.id(0)));
            let Some(Cmd::Ask(d)) = p.commands().pop() else {
                panic!("{row:?} does not ask");
            };
            assert_eq!((d.title.as_str(), d.owner), (title, 6));
            p.on_event(&Event::Answer {
                tag: d.tag,
                button: 0,
                checked: false,
            });
            assert!(p.busy.is_empty() && p.clearing.is_none(), "{row:?}");
        }
        assert_eq!(rx.try_iter().count(), 0);

        // What the user has to know before saying yes.
        let text = |p: &mut Settings, row: Row| {
            p.on_event(&Event::Action(row.id(0)));
            match p.commands().pop() {
                Some(Cmd::Ask(d)) => d.text,
                _ => panic!("{row:?} does not ask"),
            }
        };
        let replace = text(&mut p, Row::Taskmgr);
        assert!(replace.contains("Some antivirus programs report this setting"));
        assert!(replace.contains("Win+Ctrl+A opens Task Control without it"));
        let driver = text(&mut p, Row::CpuTemp);
        assert!(
            driver.contains("installs PawnIO, a small signed driver that comes with Task Control")
        );
        assert!(driver.contains("removed again when you switch this off or uninstall Task Control"));

        // Yes does it; switching off again does not ask.
        let yes = |p: &mut Settings, row: Row| {
            p.on_event(&Event::Answer {
                tag: row as u32,
                button: 1,
                checked: false,
            });
            p.busy.drain(..).map(|b| b.1).collect::<Vec<_>>()
        };
        assert_eq!(yes(&mut p, Row::Taskmgr), [Row::Taskmgr]);
        assert_eq!(yes(&mut p, Row::CpuTemp), [Row::CpuTemp]);
        assert_eq!(yes(&mut p, Row::Dumps), [Row::Dumps]);
        p.redirect = Some(Redirect::On);
        set(&p, "cpu_temp", "1");
        for row in [Row::Taskmgr, Row::CpuTemp] {
            p.on_event(&Event::Action(row.id(0)));
            assert!(p.commands().is_empty(), "{row:?}");
            assert_eq!(p.busy.drain(..).count(), 1, "{row:?}");
        }
    }

    #[test]
    fn clearing_empties_the_file_and_the_ring() {
        let dir = std::env::temp_dir().join(format!("tc-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut db = db::open(&dir).unwrap().0.unwrap();
        let (mut p, rx) = panel(&all());
        lock(&p.shared.live).ring.push_back(Second {
            t: 1,
            sys: SysVals::default(),
            dev: Vec::new(),
            by_dev: Vec::new(),
            apps: Vec::new(),
        });
        p.on_event(&Event::Answer {
            tag: Row::Clear as u32,
            button: 1,
            checked: false,
        });
        assert_eq!(
            p.control(Row::Clear, &light()),
            Control::Word("Clearing\u{2026}")
        );
        let Ok(WriterMsg::Db(job, id)) = rx.try_recv() else {
            panic!("no job");
        };
        let reply = job(&mut db).unwrap();
        assert!(lock(&p.shared.live).ring.is_empty());
        assert!(p.on_reply(id, reply));
        assert_eq!(p.notes[0].1, "The history is cleared.");
        // And when it does not work:
        p.clearing = Some(9);
        p.on_reply(9, Reply::Failed);
        assert_eq!(p.notes[0].1, NOT_CLEARED);
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Never with real keys: a message-only window of this test takes the messages.
    #[test]
    fn our_shortcuts_are_released_while_new_ones_are_pressed() {
        use windows::core::w;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, PeekMessageW, HWND_MESSAGE, MSG, PM_REMOVE,
        };
        let (mut p, rx) = panel(&all());
        // SAFETY: a window of this thread, destroyed below.
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                None,
                Default::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .unwrap();
        p.shared.ui_hwnd.store(hwnd.0 as isize, Relaxed);
        let told = || {
            let mut all = Vec::new();
            let mut m = MSG::default();
            // SAFETY: plain call for our own window.
            while unsafe { PeekMessageW(&mut m, Some(hwnd), WM_KEYS, WM_KEYS, PM_REMOVE) }.as_bool()
            {
                all.push(m.wParam.0);
            }
            all
        };
        let button = |i: u32| Event::Action(Row::Shortcuts.id(MORE + i));
        p.on_event(&button(1));
        assert_eq!(told(), [1]);
        p.on_event(&button(0));
        assert!(told().is_empty(), "it waits already");
        // Esc keeps the old ones, and they work again.
        assert!(press(&mut p, VK_ESCAPE));
        assert_eq!((told(), stored(&rx).len()), (vec![0], 0));
        // New ones are stored first.
        p.on_event(&button(1));
        let key = |vk: u16| Event::Key {
            vk,
            ctrl: true,
            shift: true,
        };
        p.on_event(&key(b'P' as u16));
        assert_eq!(told(), [1, 0]);
        assert_eq!(stored(&rx).len(), 1);
        // The same for the other one is refused.
        p.on_event(&button(0));
        p.on_event(&key(b'P' as u16));
        assert!(p.notes[0].1.contains("already has these keys"));
        assert!(stored(&rx).is_empty());
        // Leaving the button and closing the panel end it too.
        told();
        p.on_event(&button(0));
        p.on_event(&Event::Focus(None));
        assert_eq!(told(), [1, 0]);
        p.on_event(&button(0));
        // No window of this test is the active one.
        p.on_event(&Event::Tick);
        assert_eq!(told(), [1, 0]);
        p.on_event(&button(0));
        drop(p);
        assert_eq!(told(), [1, 0]);
        // SAFETY: ours, from this thread.
        let _ = unsafe { DestroyWindow(hwnd) };
    }

    #[test]
    fn a_switch_shows_what_windows_has() {
        let (mut p, _rx) = panel(&[Row::Start]);
        let t = light();
        assert_eq!(p.control(Row::Start, &t), Control::Word("Reading\u{2026}"));
        let answer = |p: &mut Settings, got: Vec<Got>| {
            p.busy.push((5, Row::Start));
            got.into_iter().for_each(|g| p.to.send(g).unwrap());
            assert!(p.on_reply(5, Reply::Done));
        };
        answer(&mut p, vec![Got::Logon(Ok(false))]);
        let off = Control::Switch {
            on: false,
            enabled: true,
        };
        assert_eq!(p.control(Row::Start, &t), off);
        // It was refused: still off, and the reason is there.
        let why = Got::Note(Row::Start, "Access is denied.".into());
        answer(&mut p, vec![Got::Logon(Ok(false)), why]);
        assert_eq!(p.control(Row::Start, &t), off);
        assert_eq!(p.notes, [(Row::Start, "Access is denied.".into())]);
        answer(&mut p, vec![Got::Logon(Err("Not ours".into()))]);
        assert_eq!(p.control(Row::Start, &t), Control::None);
        assert_eq!(p.words(Row::Start, &t).2, "Not ours");
        assert!(!p.on_reply(77, Reply::Done), "not asked here");
    }

    #[test]
    fn rows_without_an_engine_are_hidden() {
        let p = Settings::new(&Shared::new(None), false);
        let shown = [
            Row::Start,
            Row::Taskmgr,
            Row::Theme,
            Row::Accent,
            Row::TempUnit,
            Row::Tabs,
            Row::Shortcuts,
            Row::Ai,
            Row::AskKill,
            Row::AskDisable,
            Row::Pause,
            Row::History,
            Row::Dumps,
            Row::Clear,
            Row::CpuTemp,
            Row::Limits,
            Row::Price,
            Row::PauseRules,
            Row::Supply,
            Row::Wall,
            Row::Original,
            Row::About,
            Row::Exit,
        ];
        assert_eq!(p.rows, shown);
        assert_eq!(
            p.control(Row::History, &light()),
            Control::None,
            "history is off"
        );
    }

    /// Draws the panel as the window does and checks its widgets.
    fn draw(p: &mut Settings, focus: Option<u32>, zoom: u32, t: &Theme) -> (Gfx, Ui) {
        let s = zoom as f32 / 100.0;
        let (w, mut h) = (500.0, 400.0);
        let mut ui = Ui::default();
        if focus.is_some() {
            p.on_event(&Event::Focus(focus));
            ui.focus = focus;
        }
        // Twice: the first time the height is not known.
        let mut picture = None;
        for _ in 0..2 {
            let mut g = Gfx::offscreen((w * s) as u32, (h * s) as u32, 96.0 * s).expect("gfx");
            g.begin(t.panel);
            ui.begin();
            p.draw(&mut g, &mut ui, rect(16.0, 0.0, w - 32.0, h), t);
            if let Some(menu) = ui.menu.take() {
                menu.draw(&mut g, &mut ui, (w, h), t);
                ui.menu = Some(menu);
            }
            assert!(!g.end(), "lost target");
            picture = Some(g);
            h = p.height();
        }
        for (i, a) in ui.widgets.iter().enumerate() {
            if ui.menu.is_some() {
                break;
            }
            let r = a.rect;
            assert!(r.x >= 15.9 && r.x + r.w <= w - 15.9, "{a:?}");
            assert!(r.y >= 0.0 && r.y + r.h <= h && r.w > 8.0, "{a:?}");
            assert!(!a.name.is_empty(), "{a:?}");
            for b in &ui.widgets[i + 1..] {
                let o = b.rect;
                assert_ne!(a.id, b.id, "{a:?}");
                let apart = r.x + r.w <= o.x + 0.01
                    || o.x + o.w <= r.x + 0.01
                    || r.y + r.h <= o.y + 0.01
                    || o.y + o.h <= r.y + 0.01;
                assert!(apart, "{a:?} over {b:?}");
            }
        }
        (picture.unwrap(), ui)
    }

    /// Every row, with the longest texts, by its widgets alone.
    #[test]
    fn every_control_can_be_reached() {
        let (mut p, _rx) = panel(&all());
        p.logon = Some(Ok(true));
        p.redirect = Some(Redirect::On);
        // Without dumps there is no row for them.
        let (_, ui) = draw(&mut p, None, 100, &light());
        assert!(ui.get(Row::Dumps.id(TITLE)).is_none());
        p.dumps = (2, 3_328_599_654);
        let (_, ui) = draw(&mut p, None, 100, &light());
        assert_eq!(ui.get(Row::Dumps.id(TEXT)).unwrap().name, "2 files, 3.1 GB");
        // The rare ones are one click away.
        let (_, ui) = draw(&mut p, None, 100, &light());
        assert!(ui.get(Row::Wall.id(0)).is_none());
        assert_eq!(ui.get(UNFOLD).unwrap().expanded, Some(false));
        p.on_event(&Event::Action(UNFOLD));
        p.note(Row::Supply, "Enter a whole number from 50 to 100.");
        set(&p, "price_kwh", "123456.789123");
        let (_, ui) = draw(&mut p, None, 100, &light());
        for row in all() {
            let mine = |w: &&Widget| (row.id(0)..row.id(0x10)).contains(&w.id);
            let usable = ui.widgets.iter().filter(mine).filter(|w| w.focusable());
            assert!(usable.count() > 0, "{row:?}");
        }
        for f in &FIELDS {
            assert_eq!(ui.get(f.row.id(f.part)).unwrap().role, Role::Edit);
        }
        assert_eq!(ui.get(Row::Exit.id(0)).unwrap().action, window::EXIT);
        for (row, items) in [(Row::Theme, 3), (Row::Accent, 6), (Row::TempUnit, 2)] {
            p.on_event(&Event::Action(row.id(0)));
            let (_, ui) = draw(&mut p, None, 100, &light());
            assert_eq!(ui.active().len(), items);
            assert_eq!(ui.active().iter().filter(|w| w.selected).count(), 1);
        }
    }

    /// The panel with the data folder `dir` in this state.
    fn placed(dir: &str, given: bool, trouble: Option<Trouble>) -> Settings {
        let shared = Shared::new(trouble.is_none().then(|| dir.into()));
        let standard = !given && dir == single::DATA_DIR;
        let place = Place {
            dir: dir.into(),
            given,
            standard,
            trouble,
        };
        shared.place.set(place).unwrap();
        let mut p = Settings::new(&shared, true);
        p.rows = vec![Row::Pause, Row::History, Row::Dumps, Row::Clear];
        p.size = Some(Some(1_288_490_188));
        p
    }

    fn a_plan(there: bool) -> Plan {
        Plan {
            from: single::DATA_DIR.into(),
            to: r"D:\Data\Task Control".into(),
            bytes: 3_328_599_654,
            dumps: true,
            there,
            begin: false,
        }
    }

    #[test]
    fn the_data_folder_is_shown_and_changed() {
        let t = light();
        let buttons = |p: &mut Settings| {
            let (_, ui) = draw(p, None, 100, &light());
            let mine = ui.widgets.iter().filter(|w| {
                (Row::History.id(0)..Row::History.id(0x10)).contains(&w.id) && w.focusable()
            });
            mine.map(|w| w.id - Row::History.id(0)).collect::<Vec<_>>()
        };
        let mut p = placed(r"D:\Data\Task Control", false, None);
        assert_eq!(p.history_text(), "D:\\Data\\Task Control\n1.2 GB");
        assert_eq!(buttons(&mut p), [0]);
        // Given at the start: no button, and the reason.
        let mut p = placed(r"D:\x", true, None);
        assert!(p.history_text().contains("--data") && buttons(&mut p).is_empty());
        // What helps depends on what is wrong and on whether there is another place.
        let e = r"E:\Task Control";
        let mut p = placed(e, false, Some(Trouble::Missing));
        assert_eq!(buttons(&mut p), [AGAIN, CHOOSE, STANDARD]);
        let mut p = placed(single::DATA_DIR, false, Some(Trouble::Rights));
        assert_eq!(buttons(&mut p), [REPAIR, CHOOSE]);
        let not_ours =
            || Trouble::NotOurs(r"E:\Task Control\a.txt is not from Task Control".into());
        let mut p = placed(e, false, Some(not_ours()));
        assert_eq!(buttons(&mut p), [CHOOSE, AGAIN, STANDARD]);
        assert!(p
            .history_text()
            .contains("a.txt is not from Task Control. So"));
        let mut p = placed(e, true, Some(not_ours()));
        assert_eq!(buttons(&mut p), [AGAIN]);
        let mut p = placed(single::DATA_DIR, false, Some(Trouble::Unsafe));
        assert_eq!(buttons(&mut p), [AGAIN, CHOOSE]);

        // Choosing, a refusal, and the question. Nothing happens before its answer.
        let mut p = placed(single::DATA_DIR, false, None);
        let answer = |p: &mut Settings, got: Got| {
            p.on_event(&Event::Action(Row::History.id(0)));
            assert_eq!(
                p.control(Row::History, &t),
                Control::Word("Choosing\u{2026}")
            );
            let id = p.busy.last().unwrap().0;
            p.to.send(got).unwrap();
            assert!(p.on_reply(id, Reply::Done) && p.placing.is_none());
        };
        answer(&mut p, Got::Plan(None));
        assert!(p.commands().is_empty() && p.notes.is_empty());
        answer(&mut p, Got::Note(Row::History, "No.".into()));
        assert_eq!(p.notes, [(Row::History, "No.".into())]);
        for (there, title) in [
            (false, "Move the history?"),
            (true, "Use the history that is there?"),
        ] {
            answer(&mut p, Got::Plan(Some(a_plan(there))));
            let Some(Cmd::Ask(d)) = p.commands().pop() else {
                panic!("no question");
            };
            assert_eq!(d.title, title);
            assert!(d.text.contains(single::DATA_DIR) && d.text.contains(r"D:\Data"));
            assert_eq!(there, !d.text.contains("3.1 GB"));
            assert!(there || d.text.contains("Recording pauses"));
            assert!(p.busy.is_empty());
            p.on_event(&Event::Answer {
                tag: d.tag,
                button: 1,
                checked: false,
            });
            assert_eq!(p.busy.drain(..).count(), 1);
            p.placing = None;
        }

        // The repair tells what may have happened.
        let mut p = placed(single::DATA_DIR, false, Some(Trouble::Rights));
        p.on_event(&Event::Action(Row::History.id(REPAIR)));
        assert!(
            p.commands().is_empty() && p.busy.len() == 1,
            "the rules are read first"
        );
        let id = p.busy.last().unwrap().0;
        let rules = (1..=8).map(|n| format!("app{n}.exe: priority High"));
        p.to.send(Got::Rules(rules.collect())).unwrap();
        assert!(p.on_reply(id, Reply::Done));
        let Some(Cmd::Ask(d)) = p.commands().pop() else {
            panic!("no question");
        };
        assert!(d.text.contains("could have read or changed the history"));
        assert!(
            d.text.contains("app4.exe: priority High\nand 4 more"),
            "{}",
            d.text
        );
        assert!(p.busy.is_empty());

        // While it moves: how far, a way back, and no clearing.
        let mut p = placed(single::DATA_DIR, false, None);
        let mut far = place::Progress {
            done: 1 << 30,
            total: 4 << 30,
            last: false,
        };
        place::pretend(Some(far));
        let (_, ui) = draw(&mut p, None, 100, &t);
        assert_eq!(ui.get(Row::History.id(BAR)).unwrap().value, "25 %");
        assert_eq!(ui.get(Row::History.id(0)).unwrap().name, "Cancel the move");
        assert!(ui.get(Row::Clear.id(0)).is_none());
        far.last = true;
        place::pretend(Some(far));
        assert!(buttons(&mut p).is_empty());
        place::pretend(None);
        assert_eq!(buttons(&mut p), [0]);
    }

    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn place_visual() {
        let dark = resolve(Mode::Dark, Accent::Teal);
        let long = r"D:\Games and other large things\Data of programs that do not belong on C\2026\Task Control";
        for (name, t) in [("light", light()), ("dark", dark)] {
            let save = |what: &str, p: &mut Settings, zoom| {
                let path = out_dir().join(format!("place-{name}-{what}.bmp"));
                draw(p, None, zoom, &t).0.save_bmp(&path);
                println!("{}", path.display());
            };
            save("good", &mut placed(single::DATA_DIR, false, None), 100);
            let mut p = placed(long, false, None);
            p.note(
                Row::History,
                "The history has moved, and recording goes on.",
            );
            save("moved", &mut p, 100);
            let mut p = placed(single::DATA_DIR, false, None);
            p.placing = Some((1, "Choosing\u{2026}"));
            p.size = None;
            save("choosing", &mut p, 100);
            let mut p = placed(single::DATA_DIR, false, None);
            p.note(Row::History, "This drive can be taken out, and the history with it. Choose a drive that stays in the PC.");
            save("refused", &mut p, 100);
            let far = |last| place::Progress {
                done: 1_288_490_188,
                total: 3_328_599_654,
                last,
            };
            let mut p = placed(single::DATA_DIR, false, None);
            place::pretend(Some(far(false)));
            save("moving", &mut p, 100);
            place::pretend(Some(far(true)));
            save("last", &mut p, 100);
            place::pretend(None);
            save("given", &mut placed(r"D:\test", true, None), 100);
            let e = r"E:\Task Control";
            for (what, dir, trouble) in [
                ("missing", e, Trouble::Missing),
                ("rights", single::DATA_DIR, Trouble::Rights),
                ("rights-chosen", e, Trouble::Rights),
                ("unsafe", single::DATA_DIR, Trouble::Unsafe),
            ] {
                save(what, &mut placed(dir, false, Some(trouble)), 100);
            }
            save(
                "missing-150",
                &mut placed(e, false, Some(Trouble::Missing)),
                150,
            );

            let mut p = placed(single::DATA_DIR, false, Some(Trouble::Rights));
            p.ask_move(a_plan(false));
            p.ask_move(a_plan(true));
            p.ask_move(Plan {
                begin: true,
                ..a_plan(false)
            });
            p.ask_repair(&[
                "game.exe: priority High".into(),
                "render.exe: processor cores".into(),
            ]);
            p.act(Row::History.id(STANDARD));
            for (i, cmd) in p.commands().into_iter().enumerate() {
                let Cmd::Ask(d) = cmd else { continue };
                let mut g = Gfx::offscreen(640, 560, 96.0).expect("gfx");
                let mut ui = Ui::default();
                g.begin(t.panel);
                ui.begin();
                d.draw(&mut g, &mut ui, (640.0, 560.0), false, &t);
                assert!(!g.end());
                let path = out_dir().join(format!("place-{name}-ask{i}.bmp"));
                g.save_bmp(&path);
                println!("{}", path.display());
            }
        }
    }

    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn settings_visual() {
        let mut contrast = resolve(Mode::Dark, Accent::Teal);
        window::contrast_theme(&mut contrast, |i| {
            use windows::Win32::Graphics::Gdi::{COLOR_HIGHLIGHT, COLOR_WINDOWTEXT};
            Color(match i {
                COLOR_WINDOWTEXT => 0xFFFF_FFFF,
                COLOR_HIGHLIGHT => 0xFF1A_EBFF,
                _ => 0xFF00_0000,
            })
        });
        let dark = resolve(Mode::Dark, Accent::Teal);
        let save = |name: &str, p: &mut Settings, focus, zoom, t: &Theme| {
            let path = out_dir().join(format!("settings-{name}.bmp"));
            draw(p, focus, zoom, t).0.save_bmp(&path);
            println!("{}", path.display());
        };
        for (name, t) in [("light", light()), ("dark", dark), ("contrast", contrast)] {
            for zoom in [100, 150] {
                let now = Settings::new(&Shared::new(None), false).rows.clone();
                let (mut p, _rx) = panel(&now);
                p.logon = Some(Ok(true));
                p.size = Some(Some(180 << 20));
                p.dumps = (2, 3_328_599_654);
                save(&format!("{name}-now-{zoom}"), &mut p, None, zoom, &t);
                p.menu = Some(Row::Accent);
                save(&format!("{name}-menu-{zoom}"), &mut p, None, zoom, &t);

                let (mut p, _rx) = panel(&all());
                p.logon = Some(Ok(false));
                p.redirect = Some(Redirect::Other);
                p.size = Some(Some(3 << 30));
                p.clearing = Some(1);
                p.more = true;
                p.waits = Some(1);
                set(&p, "tabs_hidden", "disk,power");
                set(&p, "price_kwh", "0.305");
                set(&p, "wall_watts", "185");
                set(&p, "cpu_temp", "1");
                p.note(Row::Supply, "Enter a whole number from 50 to 100.");
                let focus = Some(Row::Wall.id(0));
                save(&format!("{name}-all-{zoom}"), &mut p, focus, zoom, &t);
            }
        }
    }
}
