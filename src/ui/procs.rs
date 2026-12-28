//! The processes of an app, as lines: in the open row of a list and in the details.
//!
//! What an app has started stands below it, indented, also when it is of another app. Only what has
//! a row of its own in the table is left out, by the same rule: a browser is not the launcher. A
//! line of the app itself has a menu; one of another app leads to the details of that app.

use std::cmp::Reverse;

use crate::apps::Registry;
use crate::dump::{self, Status};
use crate::model::{self, Measure, ProcKey, ProcNow};
use crate::recorder::{lock, Shared};
use crate::ui::actions::Verb;
use crate::ui::fmt;
use crate::ui::gfx::{Align, Gfx, Rect};
use crate::ui::kit::{self, edge, faded, rect, Look};
use crate::ui::list::draw_marks;
use crate::ui::list::table::group;
use crate::ui::parts::{COUNT, SMALL};
use crate::ui::screens::{Cmd, Panel};
use crate::ui::theme::Theme;
use crate::ui::timebar::app_text;
use crate::ui::widgets::{Role, Ui, Widget};

/// Height of a line.
pub const LINE_H: f32 = 24.0;
/// Height of `draw_dump`.
pub const DUMP_H: f32 = 36.0;
/// So many are shown until all are asked for.
pub const FEW: usize = 5;
const INDENT: f32 = 16.0;

#[derive(Clone, PartialEq, Debug)]
pub struct Proc {
    pub key: ProcKey,
    pub app: u32,
    pub name: String,
    pub depth: u8,
    /// It is of the app whose processes these are.
    pub own: bool,
    cpu: u16,
    mem_kb: u64,
    suspended: bool,
    /// It has ended while the lines had to stay where they are.
    ended: bool,
}

#[derive(Default)]
pub struct Procs {
    pub lines: Vec<Proc>,
    /// The memory of one of them is being saved.
    pub dump: Option<Status>,
}

impl Procs {
    /// Takes the values of now. With `hold`, every line stays where it is. True when something
    /// has changed.
    pub fn update(&mut self, shared: &Shared, app: u32, hold: bool) -> bool {
        let mut now = lock(&shared.live).proc_now.clone();
        let old = self.lines.clone();
        if hold && !old.is_empty() {
            self.keep_places(shared, &now);
        } else {
            // What uses much comes first. In coarse steps, or the lines would never rest.
            now.sort_by_key(|p| (Reverse((p.cpu / 100, p.mem_kb >> 14)), p.key.pid));
            let apart = group::apart(shared, &now);
            let apps = lock(&shared.apps);
            let line = |l: model::TreeLine| Proc::new(&apps, &now[l.at], l.depth, l.own);
            self.lines = model::tree(&now, app, &apart)
                .into_iter()
                .map(line)
                .collect();
        }
        self.finish(shared) || self.lines != old
    }

    /// Shows these processes, each with how far it is indented.
    pub fn show(&mut self, shared: &Shared, all: &[(ProcNow, u8)]) {
        {
            let apps = lock(&shared.apps);
            let line = |(p, depth): &(ProcNow, u8)| Proc::new(&apps, p, *depth, true);
            self.lines = all.iter().map(line).collect();
        }
        self.finish(shared);
    }

    /// Takes the values of `now` while every line stays where it is.
    pub fn keep_places(&mut self, shared: &Shared, now: &[ProcNow]) {
        for line in &mut self.lines {
            let found = now.iter().find(|p| p.key == line.key);
            line.ended = found.is_none();
            if let Some(p) = found {
                (line.cpu, line.mem_kb) = (p.cpu, p.mem_kb);
            }
        }
        self.finish(shared);
    }

    /// True when there is something new about a memory dump.
    fn finish(&mut self, shared: &Shared) -> bool {
        self.mark(shared);
        let mine = |s: &Status| self.lines.iter().any(|p| p.own && p.key.pid == s.pid);
        let new = dump::now().filter(mine);
        std::mem::replace(&mut self.dump, new) != self.dump
    }

    /// Takes which of them are suspended.
    pub fn mark(&mut self, shared: &Shared) {
        let rules = lock(&shared.rules);
        for line in &mut self.lines {
            let state = rules.apps.get(&line.app);
            line.suspended = state.is_some_and(|s| s.frozen.contains(&line.key));
        }
    }

    /// Places in `lines` and depths. What has started the app is only in the list of all.
    pub fn shown(&self, all: bool) -> Vec<(usize, u8)> {
        let mut up = 0;
        let mut out = Vec::with_capacity(self.lines.len());
        for (i, line) in self.lines.iter().enumerate() {
            if line.depth == 0 {
                up = u8::from(!line.own && !all);
                if up > 0 {
                    continue;
                }
            }
            out.push((i, line.depth - up));
        }
        out
    }

    pub fn find(&self, pid: u32) -> Option<&Proc> {
        self.lines.iter().find(|p| p.key.pid == pid)
    }
}

impl Proc {
    fn new(apps: &Registry, p: &ProcNow, depth: u8, own: bool) -> Proc {
        Proc {
            key: p.key,
            app: p.app,
            name: apps.meta(p.app).map_or(String::new(), |m| m.name.clone()),
            depth,
            own,
            cpu: p.cpu,
            mem_kb: p.mem_kb,
            suspended: false,
            ended: false,
        }
    }

    pub fn ended(&self) -> bool {
        self.ended
    }

    pub fn suspended(&self) -> bool {
        self.suspended
    }

    /// What a click on the line does, or its menu key.
    pub fn open(&self, owner: u32, anchor: Rect) -> Option<Cmd> {
        match (self.ended, self.own) {
            (true, _) => None,
            (_, false) => Some(Cmd::Open(Panel::App(self.app))),
            _ => Some(Cmd::ProcMenu {
                app: self.app,
                key: self.key,
                owner,
                anchor,
            }),
        }
    }

    /// What the Delete key does: with Shift, for everything it has started too.
    pub fn end(&self, shift: bool) -> Option<Cmd> {
        let verb = match shift {
            true => Verb::KillTree(self.key),
            false => Verb::KillOne(self.key),
        };
        (self.own && !self.ended).then_some(Cmd::Act(self.app, verb))
    }
}

/// Draws how far a memory dump is, with a button to stop it. `ids` are of the text and of the
/// button. Like `draw`, but `DUMP_H` high.
pub fn draw_dump(g: &mut Gfx, ui: &mut Ui, ids: (u32, u32), r: Rect, s: &Status, t: &Theme) {
    let w = kit::button_width(g, t!("Cancel"));
    let at = rect(r.x + r.w - w, r.y + 4.0, w, 28.0);
    kit::button(g, ui, ids.1, at, t!("Cancel"), Look::Plain, true, t);
    if let Some(w) = ui.widgets.last_mut() {
        w.name = t!("Cancel the memory dump").into();
    }
    let text = tf!("Saving the memory of ID {id}", id = s.pid);
    let (done, all) = (fmt::bytes(s.written), fmt::bytes(s.expected));
    let of = tf!("{done} of about {all}", done = done, all = all);
    let line = rect(r.x, r.y + 4.0, r.w - w - 16.0, 18.0);
    g.text(&text, line, SMALL, t.text, Align::Left);
    // How much it will be shows the bar too.
    let both = g.text_width(&text, SMALL) + g.text_width(&of, SMALL) + 8.0;
    let shown = if both > line.w { &done } else { &of };
    g.text(shown, line, SMALL, t.text_secondary, Align::Right);
    let track = rect(line.x, r.y + 26.0, line.w, 4.0);
    g.rrect(track, 2.0, Some(faded(t.text, 0.08)), edge(t));
    let part = (s.written as f32 / s.expected.max(1) as f32).clamp(0.0, 1.0);
    let fill = rect(track.x, track.y, (track.w * part).max(4.0), 4.0);
    g.rrect(fill, 2.0, Some(t.accent), None);
    let all = rect(r.x, r.y, line.w, r.h);
    ui.add(Widget {
        value: of,
        ..Widget::new(ids.0, Role::Text, all, text)
    });
}

/// Where the button of a line is, below which its menu opens. `r` is what `draw` gets.
pub fn button(r: Rect) -> Rect {
    rect(r.x + r.w - 220.0, r.y, 28.0, LINE_H)
}

/// Draws a line into `r`, of which `seen` is in view. `last` is the measure the list is about:
/// its values stand at the right end. `admin`: the process has administrator rights.
#[allow(clippy::too_many_arguments)]
pub fn draw(
    g: &mut Gfx,
    ui: &mut Ui,
    id: u32,
    (r, seen): (Rect, Rect),
    (p, depth): (&Proc, u8),
    (last, admin): (Measure, bool),
    t: &Theme,
) {
    let lit = !p.ended && (ui.hot == Some(id) || ui.focus == Some(id));
    if lit {
        let ground = rect(r.x - 8.0, r.y, r.w + 16.0, r.h);
        g.rrect(ground, 6.0, Some(faded(t.text, 0.06)), edge(t));
    }
    let end = r.x + r.w;
    let (cpu, mem) = (
        app_text(Measure::Cpu, p.cpu.into()),
        app_text(Measure::Mem, p.mem_kb),
    );
    let quiet = t.text_secondary;
    if p.ended {
        let at = rect(end - 160.0, r.y, 160.0, r.h);
        g.text(t!("Ended"), at, SMALL, quiet, Align::Right);
    } else {
        let two = match last {
            Measure::Mem => [&mem, &cpu],
            _ => [&cpu, &mem],
        };
        for (text, right) in two.into_iter().zip([end, end - 60.0]) {
            let at = rect(right - 56.0, r.y, 56.0, r.h);
            g.text(text, at, SMALL, quiet, Align::Right);
        }
    }
    let number = format!("ID {}", p.key.pid); // lang: no
    let at = rect(end - 192.0, r.y, 72.0, r.h);
    g.text(&number, at, COUNT, quiet, Align::Right);

    let button = button(r);
    if lit && p.own {
        let at = rect(button.x + 6.0, r.y + 4.0, 16.0, 16.0);
        g.icon("menu_dots", at, t.text);
    }
    let marks: Vec<&str> = [
        p.suspended.then_some(t!("Suspended")),
        admin.then_some(t!("Administrator")),
    ]
    .into_iter()
    .flatten()
    .collect();
    let x = r.x + f32::from(depth) * INDENT;
    let room = button.x - 4.0 - x;
    let marks_w = match marks.len() {
        0 => 0.0,
        _ => (crate::ui::list::marks_width(g, &marks) + 8.0).min(room * 0.6),
    };
    let ink = if p.own && !p.ended { t.text } else { quiet };
    let w = (g.text_width(&p.name, SMALL).ceil() + 1.0).min((room - marks_w).max(0.0));
    g.text(&p.name, rect(x, r.y, w, r.h), SMALL, ink, Align::Left);
    draw_marks(g, (x + w + 8.0, r.y + r.h / 2.0), button.x, &marks, t);

    let mut value = match p.ended {
        true => t!("ended").into(),
        false => tf!("CPU {cpu}, memory {mem}", cpu = cpu, mem = mem),
    };
    for mark in marks {
        value = format!("{value}, {}", crate::ui::list::lower(mark));
    }
    if !p.own {
        value += t!(", of another app: opens its details");
    }
    ui.add(Widget {
        action: if p.ended { 0 } else { id },
        enabled: !p.ended,
        value,
        expanded: p.own.then_some(false),
        ..Widget::new(id, Role::ListItem, seen, format!("{}, {number}", p.name))
    });
}
