//! Side panel that starts a program, and restarts Explorer.
//!
//! Widget IDs and actions from `0xA000_0000`, requests with owner 10: see `screens.rs`.
//!
//! What will start is looked up while the user types and shown with its full path. Exactly that
//! is started, and nothing whose path was not shown gets administrator rights.

use std::mem::take;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_RETURN};

use crate::apps::windows_dir;
use crate::lang;
use crate::launch::{self, Found, Rights};
use crate::recorder::{lock, Reply, Shared};
use crate::ui::actions::Verb;
use crate::ui::gfx::{Align, Gfx, Rect};
use crate::ui::kit::{self, edge, rect, Look};
use crate::ui::parts::{self, NAME, SMALL, TEXT};
use crate::ui::screens::{Cmd, Screen, Title, TitleIcon};
use crate::ui::theme::Theme;
use crate::ui::widgets::{Event, Role, TextBox, Ui, Widget};

const OWNER: u8 = 10;
const IDS: u32 = (OWNER as u32) << 28;
const COMMAND: u32 = IDS + 1;
const CLEAR: u32 = IDS + 2;
const BROWSE: u32 = IDS + 3;
const ADMIN: u32 = IDS + 4;
const RUN: u32 = IDS + 5;
const RESTART: u32 = IDS + 6;
/// What is only text.
const TARGET: u32 = IDS + 0x10;
const ABOUT: u32 = IDS + 0x11;
const WARNING: u32 = IDS + 0x12;
const NOTE: u32 = IDS + 0x13;
const STUCK: u32 = IDS + 0x14;

const HINT: &str = n!("Type the name of a program, such as notepad, or its full path.");
const NOT_FOUND: &str =
    n!("No program has this name or path. Documents and web addresses cannot be opened here.");
const WRITABLE: &str = n!(
    "Other programs could have changed this file, and they would get these rights too. Run it \
     only if you trust it."
);

type Answer = Result<Found, String>;
type Start = fn(&Found, bool, &[u32]) -> Result<(u32, Rights), String>;

pub fn open(shared: &Arc<Shared>) -> Option<Box<dyn Screen>> {
    Some(Box::new(Run::new(shared)))
}

struct Run {
    shared: Arc<Shared>,
    text: TextBox,
    focus: Option<u32>,
    /// The box gets the focus in the next frame.
    grab: bool,
    admin: bool,
    /// What a command means, and that command.
    known: Option<(String, Answer)>,
    /// One look at a time: a slow drive must not pile them up.
    looking: Option<(u64, String, Receiver<Answer>)>,
    /// Enter was pressed before the answer was there.
    eager: bool,
    browsing: Option<(u64, Receiver<Option<String>>)>,
    starting: Option<(u64, Receiver<Result<Rights, String>>)>,
    note: Option<String>,
    start: Start,
    height: f32,
    commands: Vec<Cmd>,
}

impl Run {
    fn new(shared: &Arc<Shared>) -> Run {
        Run {
            shared: shared.clone(),
            text: TextBox::default(),
            focus: None,
            grab: true,
            admin: false,
            known: None,
            looking: None,
            eager: false,
            browsing: None,
            starting: None,
            note: None,
            start: launch::run,
            height: 0.0,
            commands: Vec::new(),
        }
    }

    /// Runs `job` on a thread of its own. Its answer is in the channel once the reply is there.
    fn work<T: Send + 'static>(
        &self,
        job: impl FnOnce() -> T + Send + 'static,
    ) -> (u64, Receiver<T>) {
        let (id, (tx, rx)) = (Shared::new_id(OWNER), channel());
        self.shared.work(id, move || {
            let _ = tx.send(job());
            Reply::Done
        });
        (id, rx)
    }

    /// The program the text means, if that is known.
    fn found(&self) -> Option<&Found> {
        let (command, found) = self.known.as_ref()?;
        found.as_ref().ok().filter(|_| *command == self.text.text)
    }

    /// The text has changed: finds out what it means.
    fn look(&mut self) {
        let command = self.text.text.clone();
        let known = self.known.as_ref().is_some_and(|k| k.0 == command);
        if known || self.looking.is_some() || command.trim().is_empty() {
            return;
        }
        let of = command.clone();
        let (id, rx) = self.work(move || launch::find(&of));
        self.looking = Some((id, command, rx));
    }

    fn edited(&mut self) {
        self.note = None;
        self.eager = false;
        self.look();
    }

    fn run(&mut self) {
        if self.starting.is_some() || self.text.text.trim().is_empty() {
            return;
        }
        let Some(found) = self.found().cloned() else {
            // It starts, or says why not, once it is known.
            self.eager = self.looking.is_some();
            if !self.eager {
                self.note = Some(lang::get(NOT_FOUND).into());
            }
            return;
        };
        self.note = None;
        let (start, admin, donors) = (self.start, self.admin, donors(&self.shared));
        self.starting = Some(self.work(move || start(&found, admin, &donors).map(|r| r.1)));
    }
}

/// Processes with the rights of the desktop user, best first.
pub(super) fn donors(shared: &Shared) -> Vec<u32> {
    let path = format!(r"{}\System32\sihost.exe", windows_dir());
    let live: Vec<(u32, u32)> = {
        let live = lock(&shared.live);
        live.procs.iter().map(|(k, app)| (k.pid, *app)).collect()
    };
    let apps = lock(&shared.apps);
    let sihost = live.into_iter().filter(|(_, app)| {
        let meta = apps.meta(*app);
        meta.is_some_and(|m| m.path.eq_ignore_ascii_case(&path))
    });
    launch::shell_pid()
        .into_iter()
        .chain(sihost.map(|p| p.0))
        .collect()
}

/// The arguments the program gets.
fn arguments(found: &Found) -> &str {
    let rest = found.line.get(found.path.len() + 2..);
    rest.unwrap_or_default().trim()
}

impl Screen for Run {
    fn draw(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        if take(&mut self.grab) {
            ui.focus = Some(COMMAND);
        }
        let (x, w) = (r.x, r.w);
        let mut y = r.y + 16.0;
        let say = |g: &mut Gfx, ui: &mut Ui, id, y: f32, text: &str, ink| {
            let h = g.paragraph(text, (x, y), w, SMALL, Some(ink));
            ui.add(Widget::new(id, Role::Text, rect(x, y, w, h), text));
            h
        };

        let browse_w = kit::button_width(g, t!("Browse"));
        let at = rect(x, y, w - browse_w - 8.0, 32.0);
        let words = ("magnifier", t!("Program"), t!("Program to run"));
        parts::field(g, ui, COMMAND, at, &self.text, words, CLEAR, t);
        if let Some(clear) = ui.widgets.last_mut().filter(|w| w.id == CLEAR) {
            clear.name = t!("Clear", "verb").into();
        }
        let at = rect(x + w - browse_w, y + 2.0, browse_w, 28.0);
        let free = self.browsing.is_none();
        kit::button(g, ui, BROWSE, at, t!("Browse"), Look::Plain, free, t);
        y += 32.0 + 12.0;

        // The room for the usual path is always there, so that nothing jumps while typing.
        let top = y;
        if let Some(found) = self.found() {
            let line = rect(x, y, w, 18.0);
            g.text(t!("Will start"), line, SMALL, t.text_secondary, Align::Left);
            y += 20.0;
            y += g.paragraph(&found.path, (x, y), w, TEXT, Some(t.text));
            let mut said = tf!("Will start: {path}", path = found.path);
            let with = arguments(found);
            if !with.is_empty() {
                let with = tf!("With {with}", with = with);
                y += g.paragraph(&with, (x, y + 2.0), w, SMALL, Some(t.text_secondary)) + 2.0;
                said = format!("{said}. {with}");
            }
            let at = rect(x, top, w, y - top);
            ui.add(Widget::new(TARGET, Role::Text, at, said));
        } else {
            y += say(g, ui, TARGET, y, lang::get(HINT), t.text_secondary);
        }
        y = y.max(top + 40.0) + 16.0;

        g.icon("shield", rect(x, y + 8.0, 20.0, 20.0), t.text);
        let row = rect(x, y, w, 36.0);
        let name = t!("Run as administrator");
        let label = rect(x + 28.0, y, w - 76.0, 36.0);
        g.text(name, label, NAME, t.text, Align::Left);
        kit::switch(g, ui, ADMIN, row, name, self.admin, true, t);
        y += 36.0;
        let about = t!("It can then change everything on this PC.");
        let h = g.paragraph(
            about,
            (x + 28.0, y),
            w - 76.0,
            SMALL,
            Some(t.text_secondary),
        );
        let at = rect(x + 28.0, y, w - 76.0, h);
        ui.add(Widget::new(ABOUT, Role::Text, at, about));
        y += h + 16.0;

        if self.admin && self.found().is_some_and(|f| f.writable) {
            let h = g.paragraph(lang::get(WRITABLE), (0.0, 0.0), w - 56.0, SMALL, None);
            let card = rect(x, y, w, h + 24.0);
            g.rrect(card, 8.0, Some(t.unsigned), edge(t));
            let icon = rect(x + 12.0, y + 11.0, 20.0, 20.0);
            g.icon("danger_triangle", icon, t.on_unsigned);
            let at = (x + 44.0, y + 12.0);
            g.paragraph(
                lang::get(WRITABLE),
                at,
                w - 56.0,
                SMALL,
                Some(t.on_unsigned),
            );
            ui.add(Widget::new(WARNING, Role::Text, card, lang::get(WRITABLE)));
            y += card.h + 16.0;
        }

        let run_w = kit::button_width(g, t!("Run")).max(88.0);
        let ready = self.found().is_some() && self.starting.is_none();
        let at = rect(x, y, run_w, 32.0);
        kit::button(g, ui, RUN, at, t!("Run"), Look::Main, ready, t);
        y += 32.0;
        if let Some(note) = &self.note {
            y += 12.0 + say(g, ui, NOTE, y + 12.0, note, t.text);
        }

        y += 40.0;
        let head = rect(x, y, w, 20.0);
        kit::heading(g, ui, STUCK, head, t!("Taskbar or desktop stuck?"), t);
        y += 24.0;
        let text = t!("Explorer shows both. A restart usually brings them back.");
        y += say(g, ui, STUCK + 1, y, text, t.text_secondary) + 12.0;
        let text = t!("Restart Explorer");
        let at = rect(x, y, kit::button_width(g, text), 28.0);
        kit::button(g, ui, RESTART, at, text, Look::Plain, true, t);
        self.height = y + 28.0 + 24.0 - r.y;
    }

    fn on_event(&mut self, ev: &Event) -> bool {
        match *ev {
            Event::Focus(id) => {
                self.focus = id;
                false
            }
            Event::Action(CLEAR) => {
                self.text.clear();
                self.grab = true;
                self.edited();
                true
            }
            Event::Action(BROWSE) => {
                if self.browsing.is_none() {
                    self.browsing = Some(self.work(launch::browse));
                }
                true
            }
            Event::Action(ADMIN) => {
                self.admin = !self.admin;
                true
            }
            Event::Action(RUN) => {
                self.run();
                true
            }
            Event::Action(RESTART) => {
                self.commands.push(Cmd::Act(0, Verb::RestartShell));
                true
            }
            Event::Key { vk, .. } if self.focus == Some(COMMAND) => {
                if VIRTUAL_KEY(vk) == VK_RETURN {
                    self.run();
                    return true;
                }
                self.typed(ev)
            }
            Event::Char(_) => self.typed(ev),
            _ => false,
        }
    }

    fn on_reply(&mut self, id: u64, _: Reply) -> bool {
        if let Some((_, command, rx)) = self.looking.take_if(|l| l.0 == id) {
            let found = rx
                .try_recv()
                .unwrap_or_else(|_| Err(lang::get(NOT_FOUND).into()));
            self.known = Some((command, found));
            if self.known.as_ref().is_some_and(|k| k.0 != self.text.text) {
                self.look(); // the text has gone on
            } else if take(&mut self.eager) {
                // This path has not been seen yet.
                let asks = self.admin && self.found().is_some_and(|f| f.writable);
                if !asks {
                    self.run();
                }
            }
            return true;
        }
        if let Some((_, rx)) = self.browsing.take_if(|b| b.0 == id) {
            if let Ok(Some(path)) = rx.try_recv() {
                self.text.clear();
                self.text.caret = path.chars().count();
                self.text.text = path;
                self.edited();
            }
            self.grab = true;
            return true;
        }
        if let Some((_, rx)) = self.starting.take_if(|s| s.0 == id) {
            match rx.try_recv() {
                Ok(Ok(Rights::User | Rights::Admin)) => self.commands.push(Cmd::Close),
                Ok(Ok(Rights::Reduced(account))) => {
                    self.note = Some(tf!(
                        "Started with reduced rights of {account}.",
                        account = account
                    ));
                }
                Ok(Err(why)) => self.note = Some(tf!("It was not started. {why}", why = why)),
                Err(_) => self.note = Some(t!("It is not known whether it was started.").into()),
            }
            return true;
        }
        false
    }

    fn commands(&mut self) -> Vec<Cmd> {
        take(&mut self.commands)
    }

    fn title(&self) -> Title {
        Title {
            icon: TitleIcon::Icon("play"),
            text: t!("Run a program").into(),
        }
    }

    fn height(&self) -> f32 {
        self.height
    }
}

impl Run {
    fn typed(&mut self, ev: &Event) -> bool {
        let before = self.text.text.clone();
        let used = self.text.on_event(ev);
        if self.text.text != before {
            self.edited();
        }
        used
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::ui::apps::tests::contrast;
    use crate::ui::gallery::{frame, DEFAULT, SMALLEST};
    use crate::ui::screens::Page;
    use crate::ui::theme::{resolve, Accent, Mode};

    fn found(path: &str, writable: bool) -> Found {
        Found {
            path: path.into(),
            line: format!("\"{path}\" --new window"),
            writable,
        }
    }

    fn panel(start: Start) -> Run {
        let mut p = Run::new(&Shared::new(None));
        p.start = start;
        p.on_event(&Event::Focus(Some(COMMAND)));
        p
    }

    fn typed(p: &mut Run, text: &str) {
        for c in text.chars() {
            p.on_event(&Event::Char(c));
        }
    }

    /// Hands over the next answers until `done`.
    fn wait(p: &mut Run, done: impl Fn(&Run) -> bool) {
        let begun = Instant::now();
        while !done(p) {
            assert!(begun.elapsed() < Duration::from_secs(10), "no answer");
            let all = take(&mut *lock(&p.shared.replies));
            for (id, reply) in all {
                p.on_reply(id, reply);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn enter(p: &mut Run) {
        let (ctrl, shift) = (false, false);
        let vk = VK_RETURN.0;
        assert!(p.on_event(&Event::Key { vk, ctrl, shift }));
    }

    #[test]
    fn what_is_typed_last_is_what_starts() {
        fn start(f: &Found, admin: bool, _: &[u32]) -> Result<(u32, Rights), String> {
            assert!(f.path.to_lowercase().ends_with(r"\system32\cmd.exe") && !admin);
            assert_eq!(arguments(f), "/c exit");
            Ok((1, Rights::User))
        }
        let mut p = panel(start);
        enter(&mut p);
        assert!(p.note.is_none() && p.starting.is_none(), "an empty box");
        // Enter comes before the answer about the last letter.
        typed(&mut p, "cmd /c exit");
        enter(&mut p);
        wait(&mut p, |p| !p.commands.is_empty());
        assert_eq!(p.commands(), [Cmd::Close]);
    }

    #[test]
    fn what_is_not_a_program_is_said_after_enter() {
        fn never(_: &Found, _: bool, _: &[u32]) -> Result<(u32, Rights), String> {
            panic!("nothing was found")
        }
        let mut p = panel(never);
        typed(&mut p, "https://example.com");
        wait(&mut p, |p| p.looking.is_none());
        assert!(p.found().is_none() && p.note.is_none());
        enter(&mut p);
        assert_eq!(p.note.as_deref(), Some(NOT_FOUND));
        typed(&mut p, "x");
        assert!(p.note.is_none());
    }

    #[test]
    fn a_path_that_others_can_change_is_shown_before_it_gets_rights() {
        fn start(_: &Found, admin: bool, _: &[u32]) -> Result<(u32, Rights), String> {
            assert!(admin);
            Err("No".into())
        }
        let mut p = panel(start);
        p.on_event(&Event::Action(ADMIN));
        p.text.text = "tool".into();
        let (tx, rx) = channel();
        p.looking = Some((7, "tool".into(), rx));
        enter(&mut p);
        tx.send(Ok(found(r"C:\Users\Me\tool.exe", true))).unwrap();
        assert!(p.on_reply(7, Reply::Done));
        assert!(p.starting.is_none() && p.found().is_some(), "only shown");
        enter(&mut p);
        wait(&mut p, |p| p.note.is_some());
        assert_eq!(p.note.as_deref(), Some("It was not started. No"));
        assert!(p.commands().is_empty());
    }

    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn run_visual() {
        let shared = crate::ui::gallery::desk(true);
        let mut page = crate::ui::apps::open(&shared).unwrap();
        page.on_event(&Event::Tick);
        let long = r"C:\Users\Somebody\AppData\Local\Programs\Harbor Browser Preview\Application\140.0.1234.56789\harbor_with_a_long_name.exe";
        for (theme, t) in [
            ("light", resolve(Mode::Light, Accent::Teal)),
            ("dark", resolve(Mode::Dark, Accent::Teal)),
            ("contrast", contrast()),
        ] {
            for (name, path, admin, note) in [
                ("empty", "", false, None),
                ("found", r"C:\Windows\System32\notepad.exe", false, None),
                (
                    "warning",
                    long,
                    true,
                    Some("It was not started. Access is denied."),
                ),
            ] {
                let mut p = Run::new(&shared);
                p.text.text = path.rsplit('\\').next().unwrap().into();
                p.text.caret = p.text.text.len();
                if !path.is_empty() {
                    p.known = Some((p.text.text.clone(), Ok(found(path, admin))));
                }
                (p.admin, p.note) = (admin, note.map(String::from));
                let mut p: Box<dyn Screen> = Box::new(p);
                for (size, zoom, end) in [(DEFAULT, 100, ""), (SMALLEST, 150, "-small")] {
                    let name = format!("run-{name}-{theme}{end}");
                    frame(&name, Page::Apps, &mut *page, Some(&mut p), size, zoom, &t);
                }
            }
        }
    }
}
