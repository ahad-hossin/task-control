//! The side panel "Your AI": what an AI may see, the switch for it, which ones are added, and
//! what they have asked. T9.
//!
//! Widget IDs and actions from `0xD000_0000`, requests with owner 13: see `screens.rs`.
//!
//! The text with the key is made once and lives only in the open panel: the database has no more
//! than a hash of the key.

use std::cell::Cell;
use std::mem::take;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use windows::Win32::UI::Input::KeyboardAndMouse::{VK_BACK, VK_ESCAPE};

use crate::ai::clients::{self, Entry};
use crate::ai::mcp::KEY_VARIABLE;
use crate::ai::view::{self, ON};
use crate::ai::wire::Status;
use crate::ai::{Access, Client, ClientState};
use crate::apps::clean;
use crate::lang;
use crate::recorder::{lock, Reply, Shared, WriterMsg};
use crate::setup;
use crate::ui::actions;
use crate::ui::dialog::Dialog;
use crate::ui::events::Clock;
use crate::ui::fmt;
use crate::ui::gfx::{Align, Font, Gfx, Rect};
use crate::ui::kit::{self, edge, rect, Look};
use crate::ui::motion::{self, Animated};
use crate::ui::notifications::{decide, Choice};
use crate::ui::parts::{self, NAME, SMALL, TEXT};
use crate::ui::screens::{Cmd, Page, Panel, Screen, Title, TitleIcon};
use crate::ui::settings::{self, Row};
use crate::ui::theme::Theme;
use crate::ui::widgets::{Event, Role, Ui, Widget};

pub const READY: bool = true;

thread_local! {
    static FROM_SETTINGS: Cell<bool> = const { Cell::new(false) };
}

/// The next one is opened from Settings, and leads back there.
pub(super) fn from_settings() {
    FROM_SETTINGS.set(true);
}

pub fn open(shared: &Arc<Shared>) -> Option<Box<dyn Screen>> {
    let mut panel = AiPanel::new(shared);
    panel.back = FROM_SETTINGS.take();
    if panel.back {
        // As the topics of Settings come in.
        panel.glide = Animated::new(0.0);
        panel.glide.go(1.0, motion::PANEL);
    }
    Some(Box::new(panel))
}

const OWNER: u8 = 13;
const IDS: u32 = 0xD000_0000;
const INTRO: u32 = IDS + 0x100;
const SEES_HEAD: u32 = IDS + 0x101;
const SEES: u32 = IDS + 0x102;
const KNOW_HEAD: u32 = IDS + 0x103;
const KNOW: u32 = IDS + 0x104;
const SWITCH: u32 = IDS + 0x105;
const COMMANDS: u32 = IDS + 0x106;
const COMMANDS_TEXT: u32 = IDS + 0x107;
const MINE_HEAD: u32 = IDS + 0x108;
const ADD_HEAD: u32 = IDS + 0x109;
const ADD_TEXT: u32 = IDS + 0x10A;
const LOG_HEAD: u32 = IDS + 0x10B;
const MORE: u32 = IDS + 0x10C;
const NOTE: u32 = IDS + 0x10D;
const HOW: u32 = IDS + 0x10E;
const SETUP: u32 = IDS + 0x10F;
const COPY: u32 = IDS + 0x110;
const CLOSE: u32 = IDS + 0x111;
const AFTER: u32 = IDS + 0x112;
const TROUBLE: u32 = IDS + 0x113;
const BACK: u32 = IDS + 0x114;
/// Plus the place in `KINDS`.
const ADD: u32 = IDS + 0x120;
const LOG: u32 = IDS + 0x1000;
/// 4 for each client: its text, "Decide" and "Remove".
const CLIENTS: u32 = IDS + 0x1_0000;

const GAP: f32 = 20.0;
/// Rows of the log at first, and at most.
const FEW: usize = 5;
const MOST: u32 = 50;
/// Ticks between two looks while the panel is open.
const EVERY: u32 = 3;

pub(super) fn is_on(shared: &Shared) -> bool {
    lock(&shared.settings).get(ON).is_some_and(|v| v == "1")
}

/// `Access::trouble` in the language of the user: what `ai` says itself is not marked.
fn trouble(access: Access) -> Option<&'static str> {
    match access {
        Access::Off | Access::Starting | Access::On => None,
        Access::Taken => Some(t!(
            "AI access does not work: another program uses the name that Task Control needs for \
             it. Task Control keeps trying."
        )),
        Access::OtherUser => Some(t!(
            "AI access is not available: Task Control was started with the password of another \
             account than the one you are signed in with."
        )),
        Access::Failed => Some(t!(
            "AI access does not work: Windows refused it. Task Control keeps trying."
        )),
    }
}

/// In the order of `wire::Ask::tag`.
const ASKS: [&str; 9] = [
    n!("Overview of the PC"),
    n!("List of apps"),
    n!("One app"),
    n!("What starts with Windows"),
    n!("Services and drivers"),
    n!("Events"),
    n!("Open connections"),
    n!("Its own flags"),
    n!("Flagged something"),
];

fn status_name(status: Status) -> &'static str {
    match status {
        Status::Ok => "",
        Status::Wait => t!("Waited for you"),
        Status::Refused | Status::NoKey => t!("Refused"),
        Status::Busy => t!("Too many at once"),
        Status::Bad | Status::Failed => t!("Not answered"),
    }
}

// --- Setting it up ---

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Desktop,
    Code,
    Other,
}

/// It is stored as the name of the client, with a number from the second one on.
const OTHER: &str = n!("Another AI");
// lang: no
const KINDS: [(Kind, &str); 3] = [
    (Kind::Desktop, "Claude Desktop"),
    (Kind::Code, "Claude Code"),
    (Kind::Other, OTHER),
];

/// The name of a client as it is shown.
pub(super) fn client_name(name: &str) -> String {
    let name = clean(name, 60);
    match name.strip_prefix(OTHER) {
        Some("") => lang::get(OTHER).into(),
        Some(n)
            if n.strip_prefix(' ')
                .is_some_and(|n| n.parse::<u32>().is_ok()) =>
        {
            format!("{}{n}", lang::get(OTHER))
        }
        _ => name,
    }
}

// lang: no
/// What the user puts into the settings of the AI.
fn setup_text(kind: Kind, exe: &str, key: &[u8; 16]) -> String {
    let key: String = key.iter().map(|b| format!("{b:02x}")).collect();
    match kind {
        // `--env` takes all that follows it up to the next option, so the name cannot come next.
        // Without its quotes PowerShell keeps the `--` when `claude` is a script there.
        Kind::Code => format!(
            "claude mcp add --env {KEY_VARIABLE}={key} --transport stdio --scope user \
             task-control \"--\" \"{exe}\" --mcp"
        ),
        // A path has no quotes and no control characters.
        Kind::Desktop | Kind::Other => format!(
            r#"{{
  "mcpServers": {{
    "task-control": {{
      "command": "{}",
      "args": ["--mcp"],
      "env": {{ "{KEY_VARIABLE}": "{key}" }}
    }}
  }}
}}"#,
            exe.replace('\\', r"\\")
        ),
    }
}

fn how(kind: Kind) -> &'static str {
    match kind {
        Kind::Desktop => t!(
            "In Claude Desktop, open Settings, Developer, Edit Config. Put this into the file, save \
             it, and start Claude Desktop again. If the file has an \"mcpServers\" part already, \
             add only what is inside it."
        ),
        Kind::Code => t!("Run this line once in a terminal."),
        Kind::Other => {
            t!("Most AI programs that know MCP take this form. Their help says where it belongs.")
        }
    }
}

/// `name`, or `name 2` and so on when there is one.
fn free_name(name: &str, clients: &[Client]) -> String {
    let taken = |n: &str| clients.iter().any(|c| c.name == n);
    let more = (2..).map(|n| format!("{name} {n}"));
    let mut all = std::iter::once(name.to_string()).chain(more);
    all.find(|n| !taken(n)).unwrap_or_default()
}

struct Setup {
    kind: Kind,
    text: String,
    copied: bool,
}

enum Got {
    Stored(Vec<Client>, Vec<Entry>),
    Key(Option<[u8; 16]>),
}

struct AiPanel {
    shared: Arc<Shared>,
    clients: Vec<Client>,
    log: Vec<Entry>,
    loaded: bool,
    failed: bool,
    gen: Option<u32>,
    /// Ticks since `loaded`.
    age: u32,
    asked: Option<u64>,
    adding: Option<(u64, Kind)>,
    setup: Option<Setup>,
    /// More of the log than its first lines.
    more: bool,
    message: String,
    from: Receiver<Got>,
    to: Sender<Got>,
    clock: Clock,
    height: f32,
    /// It was opened from Settings.
    back: bool,
    glide: Animated,
    out: Vec<Cmd>,
}

impl AiPanel {
    fn new(shared: &Arc<Shared>) -> AiPanel {
        let (to, from) = channel();
        AiPanel {
            shared: shared.clone(),
            clients: Vec::new(),
            log: Vec::new(),
            loaded: false,
            failed: false,
            gen: None,
            age: 0,
            asked: None,
            adding: None,
            setup: None,
            more: false,
            message: String::new(),
            from,
            to,
            clock: Clock::now(),
            height: 0.0,
            back: false,
            glide: Animated::new(1.0),
            out: Vec::new(),
        }
    }

    fn load(&mut self) {
        let gen = self.shared.flags_gen.load(Relaxed);
        let old = self.gen != Some(gen) || self.age >= EVERY;
        if self.asked.is_some() || !old {
            return;
        }
        (self.gen, self.age) = (Some(gen), 0);
        if cfg!(test) {
            // The tests answer themselves.
            self.asked = Some(Shared::new_id(OWNER));
            return;
        }
        let to = self.to.clone();
        let job = Box::new(move |db: &mut crate::db::Db| {
            let _ = to.send(Got::Stored(
                clients::list(db.conn())?,
                clients::recent(db.conn(), MOST)?,
            ));
            Ok(Reply::Done)
        });
        self.asked = self.shared.ask_db(OWNER, job);
        self.failed |= self.asked.is_none();
    }

    fn store(&self, key: &str, on: bool) {
        let Some(writer) = self.shared.writer.get() else {
            return;
        };
        let value = if on { "1" } else { "0" };
        let msg = WriterMsg::Setting(key.into(), value.into());
        if writer.send(msg).is_ok() {
            // The writer does the same and tells everyone, but can be busy for a while.
            lock(&self.shared.settings).insert(key.into(), value.into());
        }
    }

    fn commands_on(&self) -> bool {
        let all = lock(&self.shared.settings);
        all.get(view::COMMANDS).is_some_and(|v| v == "1")
    }

    fn act(&mut self, action: u32) -> bool {
        self.message.clear();
        match action {
            SWITCH => self.store(ON, !is_on(&self.shared)),
            COMMANDS => self.store(view::COMMANDS, !self.commands_on()),
            MORE => self.more = !self.more,
            CLOSE => self.setup = None,
            BACK => self.out.push(Cmd::Open(Panel::Setting(Row::Ai))),
            COPY => {
                let Some(setup) = &mut self.setup else {
                    return false;
                };
                setup.copied = actions::copy_secret(&setup.text);
                if !setup.copied {
                    self.message =
                        t!("It was not copied: another program is using the clipboard. Try again.")
                            .into();
                }
            }
            CLIENTS.. => {
                let client = self
                    .clients
                    .iter()
                    .find(|c| client_id(c.id, 0) == action & !3);
                let Some(c) = client else { return false };
                if action & 3 == 1 {
                    self.out.push(Cmd::Go(Page::Notifications));
                } else {
                    let name = client_name(&c.name);
                    self.out.push(Cmd::Ask(Dialog {
                        owner: OWNER,
                        tag: c.id as u32,
                        title: tf!("Remove {name}?", name = name),
                        text: t!(
                            "It cannot look at this PC any more, and its key stops working. To \
                             let it look again you have to add it again.\n\nWhat it has flagged \
                             stays in Alerts."
                        )
                        .into(),
                        check: None,
                        buttons: vec![
                            (t!("Cancel").into(), Look::Plain),
                            (t!("Remove").into(), Look::Danger),
                        ],
                    }));
                }
            }
            _ => {
                let kind = action.checked_sub(ADD).and_then(|i| KINDS.get(i as usize));
                let Some((kind, name)) = kind.filter(|_| self.adding.is_none()) else {
                    return false;
                };
                self.add(*kind, free_name(name, &self.clients));
            }
        }
        true
    }

    /// On a thread of its own, as it writes to the database.
    fn add(&mut self, kind: Kind, name: String) {
        let id = Shared::new_id(OWNER);
        self.adding = Some((id, kind));
        self.setup = None;
        if cfg!(test) {
            let _ = name;
            return;
        }
        let (shared, to) = (self.shared.clone(), self.to.clone());
        self.shared.work(id, move || {
            let key = crate::ai::decide::add_client(&shared, &name);
            let _ = to.send(Got::Key(key));
            Reply::Done
        });
    }

    fn added(&mut self, kind: Kind, key: Option<[u8; 16]>) {
        let exe = std::env::current_exe().ok();
        let exe = exe.map(|p| p.to_string_lossy().into_owned());
        let (Some(key), Some(exe)) = (key, exe) else {
            self.message = t!("It could not be added. The history file cannot be used now.").into();
            return;
        };
        self.setup = Some(Setup {
            kind,
            text: setup_text(kind, &exe, &key),
            copied: false,
        });
        (self.gen, self.asked) = (None, None);
    }

    // --- Drawing ---

    /// Text over the whole width, which is a widget too. Returns where it ends.
    fn say(
        g: &mut Gfx,
        ui: &mut Ui,
        id: u32,
        (at, font, gray): (Rect, Font, bool),
        text: &str,
        t: &Theme,
    ) -> f32 {
        let ink = if gray { t.text_secondary } else { t.text };
        let h = g.paragraph(text, (at.x, at.y), at.w, font, Some(ink));
        ui.add(Widget::new(id, Role::Text, Rect { h, ..at }, text));
        at.y + h
    }

    fn draw_client(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, c: &Client, t: &Theme) -> f32 {
        let name = client_name(&c.name);
        let state = match c.state {
            ClientState::New => t!("Has not come yet"),
            ClientState::Asked => t!("Waits for your answer"),
            ClientState::Allowed => t!("May look"),
            ClientState::Refused => t!("Not allowed"),
        };
        let mut end = r.x + r.w + 8.0;
        for (part, label) in [(2, t!("Remove")), (1, t!("Decide"))] {
            if part == 1 && c.state != ClientState::Asked {
                continue;
            }
            let w = parts::plain_width(g, label);
            let at = rect(end - w, r.y, w, 28.0);
            let spoken = format!("{label}: {name}");
            parts::plain(g, ui, client_id(c.id, part), at, label, None, spoken, t);
            end -= w + 4.0;
        }
        let name_w = g.text_width(&name, NAME).ceil() + 1.0;
        let state_w = g.text_width(state, SMALL).ceil() + 1.0;
        let name_w = name_w.min((end - r.x - state_w - 16.0).max(40.0));
        g.text(
            &name,
            rect(r.x, r.y, name_w, 28.0),
            NAME,
            t.text,
            Align::Left,
        );
        let at = rect(
            r.x + name_w + 8.0,
            r.y,
            (end - r.x - name_w - 8.0).max(0.0),
            28.0,
        );
        g.text(state, at, SMALL, t.text_secondary, Align::Left);

        let mut more = Vec::new();
        if let Some(path) = &c.path {
            more.push(clean(path, 1000));
            more.push(match &c.signer {
                Some(by) => tf!("Signed by {name}", name = clean(by, 100)),
                None => t!("No valid signature").into(),
            });
        }
        if let Some(last) = c.last {
            more.push(tf!("Last time: {time}", time = when(&self.clock, last)));
        }
        if c.state == ClientState::Refused {
            more.push(t!("To allow it after all, remove it and add it again.").into());
        }
        let more = more.join("\n");
        let mut y = r.y + 28.0;
        if !more.is_empty() {
            y += g.paragraph(&more, (r.x, y), r.w, SMALL, Some(t.text_secondary));
        }
        let text = format!("{name}, {state}. {}", more.replace('\n', ". "));
        let at = rect(r.x, r.y, (end - r.x).max(0.0), 28.0);
        ui.add(Widget::new(client_id(c.id, 0), Role::Text, at, text));
        y + 12.0
    }

    fn draw_setup(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, s: &Setup, t: &Theme) -> f32 {
        let y = Self::say(g, ui, HOW, (r, TEXT, false), how(s.kind), t) + 10.0;
        let h = g.paragraph(&s.text, (0.0, 0.0), r.w - 24.0, SMALL, None) + 20.0;
        let ground = rect(r.x, y, r.w, h);
        g.rrect(ground, 8.0, Some(t.search), edge(t));
        g.paragraph(
            &s.text,
            (r.x + 12.0, y + 10.0),
            r.w - 24.0,
            SMALL,
            Some(t.text),
        );
        let name = format!("{}: {}", t!("Text to copy"), s.text);
        ui.add(Widget::new(SETUP, Role::Text, ground, name));
        let mut y = y + h + 10.0;
        let label = if s.copied { t!("Copied") } else { t!("Copy") };
        // It does not get narrower or wider when it is used.
        let copy_w = f32::max(
            kit::button_width(g, t!("Copied")),
            kit::button_width(g, t!("Copy")),
        );
        let at = rect(r.x, y, copy_w, 32.0);
        kit::button(g, ui, COPY, at, label, Look::Main, true, t);
        let done = t!("Done");
        let done_w = kit::button_width(g, done);
        let at = rect(r.x + copy_w + 8.0, y, done_w, 32.0);
        kit::button(g, ui, CLOSE, at, done, Look::Plain, true, t);
        y += 32.0 + 10.0;
        let mut text = String::from(t!(
            "The text has the key for this AI: it is shown only now, and stays out of the clipboard \
             history. Then ask the AI to look at your PC. When it comes for the first time, Alerts \
             asks you whether it may."
        ));
        if !setup::installed() {
            text += "\n\n";
            text += t!(
                "This copy of Task Control is not installed. If you install or move it, the path \
                 in the text has to be changed too."
            );
        }
        Self::say(
            g,
            ui,
            AFTER,
            (rect(r.x, y, r.w, 0.0), SMALL, true),
            &text,
            t,
        )
    }

    fn draw_log(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let mut y = r.y;
        let n = if self.more { MOST as usize } else { FEW };
        for (i, a) in self.log.iter().take(n).enumerate() {
            let time = when(&self.clock, a.t);
            let what = ASKS.get(usize::from(a.ask));
            let mut text = what
                .map_or(t!("Something else"), |w| lang::get(w))
                .to_string();
            let app = a.about.strip_prefix("app-").and_then(|n| n.parse().ok());
            let app = app.and_then(|app| lock(&self.shared.apps).meta(app).map(|m| m.name.clone()));
            let about = app.unwrap_or_else(|| clean(&a.about, 60));
            if !about.is_empty() {
                text += &format!(": {about}");
            }
            let end = match status_name(a.status) {
                "" => fmt::bytes(a.bytes.into()),
                word => word.into(),
            };
            let at = rect(r.x, y, 124.0, 24.0);
            g.text(&time, at, SMALL, t.text_secondary, Align::Left);
            let end_w = g.text_width(&end, SMALL).ceil() + 1.0;
            let at = rect(r.x + r.w - end_w, y, end_w, 24.0);
            g.text(&end, at, SMALL, t.text_secondary, Align::Right);
            let at = rect(r.x + 132.0, y, (r.w - 132.0 - end_w - 12.0).max(0.0), 24.0);
            g.text(&text, at, SMALL, t.text, Align::Left);
            let who = self.clients.iter().find(|c| c.id == a.client);
            let who = who.map_or(t!("An AI you removed").into(), |c| client_name(&c.name));
            let row = rect(r.x, y, r.w, 24.0);
            let spoken = format!("{time}, {who}: {text}, {end}");
            ui.add(Widget::new(LOG + i as u32, Role::Text, row, spoken));
            y += 24.0;
        }
        if self.log.len() > FEW {
            let label = if self.more {
                t!("Show less")
            } else {
                t!("Show more")
            };
            let w = parts::plain_width(g, label);
            let at = rect(r.x - 8.0, y + 2.0, w, 28.0);
            parts::plain(g, ui, MORE, at, label, None, label, t);
            y += 32.0;
        }
        y
    }
}

fn client_id(client: i64, part: u32) -> u32 {
    CLIENTS + client.rem_euclid(0x100_0000) as u32 * 4 + part
}

fn when(clock: &Clock, t: i64) -> String {
    format!("{}, {}", clock.day_of(t), fmt::axis_time(t, 86_400))
}

impl AiPanel {
    fn draw_all(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        self.load();
        let on = is_on(&self.shared);
        let at = |y: f32| rect(r.x, y, r.w, 0.0);
        let head = |g: &mut Gfx, ui: &mut Ui, id: u32, y: f32, text: &str| {
            kit::heading(g, ui, id, rect(r.x, y, r.w, 20.0), text, t);
            y + 24.0
        };
        let text = t!(
            "Claude or another AI can look at this PC through Task Control and flag what \
                    seems wrong. It can change nothing here. Only you decide what happens."
        );
        let mut y = Self::say(g, ui, INTRO, (at(r.y + 12.0), TEXT, false), text, t) + 16.0;

        y = head(g, ui, SEES_HEAD, y, t!("What it can see"));
        let text = t!(
            "Your apps, who made them, where they lie and what they use. What starts with \
                    Windows, services and drivers, events, and open connections with the addresses \
                    they lead to. When your hosts file changes: how many lines, and the names of \
                    the websites and computers in them.\nNothing else that is in your files, and \
                    never your windows or what you type. Your user name is taken out of paths."
        );
        y = Self::say(g, ui, SEES, (at(y), SMALL, false), text, t) + 16.0;

        y = head(g, ui, KNOW_HEAD, y, t!("Good to know"));
        let text = t!(
            "What it reads goes to the company that runs the AI.\nAn AI that can use a \
                    terminal can still change this PC there. Task Control cannot stop that."
        );
        y = Self::say(g, ui, KNOW, (at(y), SMALL, false), text, t) + 14.0;

        for (id, name, is, usable) in [
            (SWITCH, t!("Let my AI look at this PC"), on, true),
            (
                COMMANDS,
                t!("Show it command lines too"),
                self.commands_on(),
                on,
            ),
        ] {
            if !usable {
                continue;
            }
            let band = rect(r.x, y, r.w, 36.0);
            let words = rect(r.x, y, r.w - 52.0, 36.0);
            g.text(name, words, NAME, t.text, Align::Left);
            kit::switch(g, ui, id, band, name, is, true, t);
            y += 36.0;
            let trouble = trouble(*lock(&self.shared.ai_access));
            if let (SWITCH, true, Some(text)) = (id, on, trouble) {
                y = Self::say(g, ui, TROUBLE, (at(y), NAME, false), text, t) + 8.0;
            }
        }
        if on {
            let text = t!("How each program was started. That can hold passwords.");
            let place = rect(r.x, y - 4.0, r.w - 52.0, 0.0);
            y = Self::say(g, ui, COMMANDS_TEXT, (place, SMALL, true), text, t);
        }
        if !self.message.is_empty() {
            y = Self::say(g, ui, NOTE, (at(y + 8.0), NAME, false), &self.message, t);
        }

        if !self.clients.is_empty() {
            y = head(g, ui, MINE_HEAD, y + GAP, t!("Your AIs"));
            for c in &self.clients {
                y = self.draw_client(g, ui, at(y), c, t);
            }
            y -= 12.0;
        }
        if on {
            y = head(g, ui, ADD_HEAD, y + GAP, t!("Add an AI"));
            if let Some(setup) = &self.setup {
                y = self.draw_setup(g, ui, at(y), setup, t);
            } else {
                let mut x = r.x;
                for (i, (_, name)) in KINDS.iter().enumerate() {
                    let name = lang::get(name);
                    let w = kit::button_width(g, name);
                    if x > r.x && x + w > r.x + r.w {
                        (x, y) = (r.x, y + 40.0);
                    }
                    let (id, at) = (ADD + i as u32, rect(x, y + 4.0, w, 32.0));
                    let free = self.adding.is_none();
                    kit::button(g, ui, id, at, name, Look::Plain, free, t);
                    if let Some(w) = ui.widgets.last_mut() {
                        w.name = tf!("Add {name}", name = name);
                    }
                    x += w + 8.0;
                }
                let text = t!("You get a short text to put into its settings.");
                y = Self::say(g, ui, ADD_TEXT, (at(y + 44.0), SMALL, true), text, t);
            }
        }
        if !self.log.is_empty() {
            y = head(g, ui, LOG_HEAD, y + GAP, t!("What it asked"));
            y = self.draw_log(g, ui, at(y), t);
        }
        if self.failed && !self.loaded {
            let text =
                t!("Which AIs are added cannot be read now: the history file cannot be used.");
            y = Self::say(g, ui, NOTE + 0x40, (at(y + GAP), SMALL, true), text, t);
        }
        self.height = y + 16.0 - r.y;
    }
}

impl Screen for AiPanel {
    fn draw(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        let part = self.glide.value();
        let shift = ((1.0 - part) * settings::WAY, 0.0);
        g.aside(shift, part, |g| self.draw_all(g, ui, r, t));
    }

    fn on_event(&mut self, ev: &Event) -> bool {
        match *ev {
            Event::Tick => {
                self.age += 1;
                self.clock = Clock::now();
                self.load();
                false
            }
            Event::Action(a) => self.act(a),
            Event::Key { vk, .. } if self.back && [VK_ESCAPE.0, VK_BACK.0].contains(&vk) => {
                self.act(BACK)
            }
            Event::Answer { tag, button: 1, .. } => {
                let client = self.clients.iter().find(|c| c.id as u32 == tag);
                let Some(id) = client.map(|c| c.id) else {
                    return false;
                };
                decide(&self.shared, Choice::Remove(id));
                self.clients.retain(|c| c.id != id);
                // An answer on its way is older than that.
                (self.gen, self.asked) = (None, None);
                self.load();
                true
            }
            _ => false,
        }
    }

    fn on_reply(&mut self, id: u64, _reply: Reply) -> bool {
        let got: Vec<Got> = self.from.try_iter().collect();
        if let Some((_, kind)) = self.adding.take_if(|a| a.0 == id) {
            let key = got.into_iter().find_map(|g| match g {
                Got::Key(key) => key,
                Got::Stored(..) => None,
            });
            self.added(kind, key);
            return true;
        }
        if self.asked.take_if(|a| *a == id).is_none() {
            return false;
        }
        self.failed = true;
        for g in got {
            match g {
                Got::Stored(clients, log) => {
                    (self.clients, self.log) = (clients, log);
                    (self.loaded, self.failed) = (true, false);
                }
                // Its reply comes later: it goes back.
                Got::Key(_) => _ = self.to.send(g),
            }
        }
        true
    }

    fn commands(&mut self) -> Vec<Cmd> {
        take(&mut self.out)
    }

    fn title(&self) -> Title {
        Title {
            icon: match self.back {
                true => TitleIcon::Back(BACK),
                false => TitleIcon::Icon("user"),
            },
            text: t!("Your AI").into(),
        }
    }

    fn height(&self) -> f32 {
        self.height
    }
}

#[cfg(test)]
mod tests;
