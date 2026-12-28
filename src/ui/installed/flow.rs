//! An app is being uninstalled: what happens now, what comes next, and what it left behind.

use crate::ui::apps::unix_now;
use crate::ui::dialog::Look;
use crate::ui::gfx::{Align, Font};
use crate::ui::kit::font;
use crate::ui::notifications::part::Line;
use crate::ui::parts::{LABEL, NAME, SMALL, TEXT};
use crate::ui::widgets::{rule, Widget};
use crate::uninstall::{Find, How, Notes};

use super::words::Sum;
use super::*;

const DISC: f32 = 44.0;
/// Where the text beside the disc begins.
pub(super) const STATUS_X: f32 = DISC + 16.0;
/// Where the name of a find begins, after its check box and icon.
pub(super) const NAME_X: f32 = 58.0;
const ICON_X: f32 = 30.0;
const TITLE: Font = font(20, 600);
/// The name of the app and the steps.
const HEAD_H: f32 = 84.0;
const FOOT_H: f32 = 60.0;

const STEPS_NAMES: [&str; 4] = [
    n!("Uninstall"),
    n!("Look for leftovers"),
    n!("You choose"),
    n!("Remove"),
];

/// The steps that there are for this app: from which, and how many. Without an uninstaller the first
/// is left out, and where nothing was found there is nothing to choose.
fn steps(flow: &Flow) -> std::ops::Range<usize> {
    let from = usize::from(flow.app.how == How::Missing);
    match &flow.step {
        Step::Finds(all, _) if all.is_empty() => from..2,
        _ => from..4,
    }
}

/// Which step this is, and whether all of it is behind.
fn step_of(step: &Step) -> (usize, bool) {
    match step {
        Step::Preparing | Step::Running { .. } | Step::StillInstalled(_) | Step::Failed(_) => {
            (0, false)
        }
        Step::Searching => (1, false),
        Step::Finds(all, _) if all.is_empty() => (1, true),
        Step::Finds(..) => (2, false),
        Step::Removing { .. } => (3, false),
        Step::Done(_) => (3, true),
    }
}

pub(super) fn status_height(g: &mut Gfx, title: &str, text: &str, w: f32) -> f32 {
    let w = (w - STATUS_X).max(40.0);
    let text = match text {
        "" => 0.0,
        _ => g.paragraph(text, (0.0, 0.0), w.min(620.0), TEXT, None) + 4.0,
    };
    (g.paragraph(title, (0.0, 0.0), w, TITLE, None) + text + 4.0).max(DISC + 4.0)
}

impl Installed {
    fn finds(&self) -> &[Find] {
        match self.flow.as_ref().map(|f| &f.step) {
            Some(Step::Finds(all, _)) => all,
            _ => &[],
        }
    }

    fn group(&self, class: Class) -> impl Iterator<Item = usize> + '_ {
        let all = self.finds();
        let mine = move |i: &usize| all.get(*i).is_some_and(|f| f.class == class);
        self.order.iter().copied().filter(mine)
    }

    // --- Actions ---

    /// Ticks in `Shared` too: they have to be right when the window was closed meanwhile.
    fn tick(&mut self, which: impl Fn(usize, &Find) -> bool, on: bool) {
        let mut shared = lock(&self.shared.uninstall);
        for flow in [&mut *shared, &mut self.flow] {
            if let Some(Flow {
                step: Step::Finds(all, _),
                ..
            }) = flow
            {
                for (i, f) in all.iter_mut().enumerate() {
                    if which(i, f) {
                        f.ticked = on;
                    }
                }
            }
        }
    }

    pub(super) fn act_flow(&mut self, a: u32) -> bool {
        let Some(flow) = self.flow.clone() else {
            return false;
        };
        match (a, flow.step) {
            (BACK, _) => self.send(Order::Close),
            (AGAIN | FORCE, Step::StillInstalled(_) | Step::Failed(_)) => {
                // Without its uninstaller is only possible from here.
                if a == AGAIN {
                    self.send(Order::Close);
                }
                let forced = a == FORCE || flow.app.how == How::Missing;
                self.wish(flow.app, forced);
            }
            (STOP, Step::Running { .. } | Step::Removing { .. }) => {
                self.stopping = true;
                self.send(Order::StopWaiting);
            }
            (REMOVE, Step::Finds(all, _)) => {
                if all.iter().any(|f| f.ticked) {
                    let (title, text) = words::question(&flow.app, &all);
                    self.ask(ASK_REMOVE, title, text, &[(t!("Remove"), Look::Main)]);
                }
            }
            (KEPT_AGAIN, Step::Done(o)) => {
                self.send(Order::Remove(o.kept.into_iter().map(|k| k.0).collect()));
            }
            (PUT_BACK, Step::Done(o)) => {
                if let Some(file) = o.backup.filter(|_| !self.puts_back()) {
                    self.put_back(Backup {
                        file,
                        app: flow.app.name,
                        time: unix_now(),
                    });
                }
            }
            (SHOW, Step::Finds(all, _)) => {
                let what = self.find.and_then(|i| all.get(i)).map(|f| &f.what);
                if let Some(path) = what.and_then(|w| words::describe(&flow.app, w).path) {
                    self.message.clear();
                    self.reveal(path);
                }
            }
            (_, Step::Finds(all, _)) => match a {
                FINDS..TICKS => {
                    let i = (a - FINDS) as usize;
                    self.find = (self.find != Some(i)).then_some(i);
                    self.reveal = Some(a);
                }
                TICKS..END => {
                    let i = (a - TICKS) as usize;
                    let on = all.get(i).is_some_and(|f| f.ticked);
                    self.tick(|at, _| at == i, !on);
                }
                _ => {
                    for class in [Class::Sure, Class::Probably] {
                        if a == GROUPS + class as u32 && class == Class::Probably {
                            self.unsure = !self.unsure;
                            self.reveal = Some(a);
                        } else if a == GROUP_TICKS + class as u32 {
                            let of = |f: &Find| f.class == class;
                            let every = all.iter().filter(|f| of(f)).all(|f| f.ticked);
                            self.tick(|_, f| of(f), !every);
                        }
                    }
                }
            },
            _ => return false,
        }
        true
    }

    fn puts_back(&self) -> bool {
        self.asked.iter().any(|a| matches!(a.1, Ask::PutBack(_)))
    }

    /// Removes what is ticked. The user has said yes to exactly that.
    pub(super) fn remove(&mut self) {
        let ticked = self.finds().iter().filter(|f| f.ticked);
        let ticked: Vec<What> = ticked.map(|f| f.what.clone()).collect();
        if !ticked.is_empty() {
            self.send(Order::Remove(ticked));
        }
    }

    // --- What is said ---

    pub(super) fn flow_items(&self, flow: &Flow) -> Vec<(Item, Vec<Part>)> {
        let name = &flow.app.name;
        let store = matches!(flow.app.how, How::Package(_));
        let status = |icon, title: String, text: &str| Item::Status(icon, title, text.into());
        let buttons = |all: Vec<Vec<Button>>| Part::Buttons(all, Line::Full);
        let back = |main| button(BACK, t!("Back to the list"), main);
        let mut stop = match flow.step {
            Step::Removing { .. } => button(STOP, t!("Stop after this one"), false),
            _ => button(STOP, t!("Stop waiting"), false),
        };
        stop.enabled = !self.stopping;
        match &flow.step {
            Step::Preparing => vec![(
                status(
                    "magnifier",
                    t!("Getting ready").into(),
                    &tf!("Task Control notes what belongs to {app}, to find it again later.", app = name),
                ),
                vec![],
            )],
            Step::Running { .. } if store => vec![(
                status(
                    "restart",
                    tf!("Windows is removing {app}", app = name),
                    t!("This takes a moment."),
                ),
                vec![buttons(vec![vec![stop]])],
            )],
            Step::Running { since } => {
                let minutes = (unix_now() - since).max(0) / 60;
                let open = match minutes {
                    0 => t!("Its window is open next to this one.").into(),
                    n => tf!("Its window has been open for {n} min.", n = n),
                };
                vec![(
                    status(
                        "monitor",
                        t!("Follow the steps of the uninstaller").into(),
                        &format!(
                            "{open} {}",
                            t!(
                                "If Windows asks for permission, that is part of it. This page \
                                 goes on by itself when it is through."
                            )
                        ),
                    ),
                    vec![
                        buttons(vec![vec![stop]]),
                        Part::Hint(
                            t!(
                                "Use it only if that window has closed and nothing happens here. Task \
                                 Control then checks whether the app is gone."
                            )
                                .into(),
                        ),
                    ],
                )]
            }
            Step::StillInstalled(why) => {
                let mut all = vec![vec![button(AGAIN, t!("Try again"), true), back(false)]];
                let mut parts = Vec::new();
                let force = uninstall::may_force(&self.shared);
                if force {
                    all.push(vec![button(FORCE, t!("Remove without uninstaller"), false)]);
                }
                parts.push(buttons(all));
                if force {
                    parts.push(Part::Hint(
                        t!(
                            "Without the uninstaller, Task Control looks for its files and settings \
                             and shows them to you. Nothing is removed before you have said yes."
                        )
                            .into(),
                    ));
                }
                let title = tf!("{app} is still installed", app = name);
                vec![(status("info_circle", title, why), parts)]
            }
            Step::Failed(why) => {
                let all = vec![vec![button(AGAIN, t!("Try again"), true), back(false)]];
                let title = t!("This did not work").to_string();
                vec![(status("danger_triangle", title, why), vec![buttons(all)])]
            }
            Step::Searching => vec![(
                status(
                    "magnifier",
                    tf!("Looking for what {app} left behind", app = name),
                    t!(
                        "Files, settings and shortcuts, in the places where apps keep them. This only \
                         looks. Then you see what was found, and choose."
                    ),
                ),
                vec![],
            )],
            Step::Finds(all, notes) => self.found_items(flow, all, notes),
            Step::Removing { done, of } => {
                let text = t!("Files go to the Recycle Bin. Registry entries were saved before.");
                let title = tf!("Removing what {app} left", app = name);
                vec![
                    (status("restart", title, text), vec![]),
                    (Item::Progress(*done, *of), vec![buttons(vec![vec![stop]])]),
                ]
            }
            Step::Done(o) => {
                let (title, text) = words::outcome(o);
                let mut first = vec![back(true)];
                if !o.kept.is_empty() {
                    first.push(button(KEPT_AGAIN, t!("Try the rest again"), false));
                }
                let mut all = vec![first];
                if o.backup.is_some() && !self.restored {
                    let mut put = button(PUT_BACK, t!("Put registry entries back"), false);
                    put.enabled = !self.puts_back();
                    all.push(vec![put]);
                }
                let icon = if o.files + o.entries > 0 {
                    "check"
                } else {
                    "info_circle"
                };
                let mut parts = vec![buttons(all)];
                if !o.kept.is_empty() {
                    let text = tn!(
                        n = o.kept.len(),
                        "{n} thing is still there",
                        "{n} things are still there"
                    );
                    parts.push(Part::Space(12.0));
                    parts.push(Part::Verdict(text, false));
                }
                let mut out = vec![(status(icon, title, &text), parts)];
                out.extend((0..o.kept.len()).map(|i| (Item::Kept(i), vec![])));
                out
            }
        }
    }

    fn found_items(&self, flow: &Flow, all: &[Find], notes: &Notes) -> Vec<(Item, Vec<Part>)> {
        let name = &flow.app.name;
        let forced = words::forced(&flow.app, all);
        let mut parts = Vec::new();
        if notes.restart {
            let text =
                t!("Restart the PC to finish. What goes with the restart is not listed here.");
            parts.push(Part::Verdict(text.into(), false));
        }
        if !notes.not_searched.is_empty() {
            let places = notes.not_searched.join(", ");
            parts.push(Part::Hint(tf!(
                "Not everything was searched: {places}.",
                places = places
            )));
        }
        if all.is_empty() {
            let title = match forced {
                true => tf!("Nothing of {app} was found", app = name),
                false => tf!("{app} is gone and left nothing behind", app = name),
            };
            let back = vec![vec![button(BACK, t!("Back to the list"), true)]];
            parts.push(Part::Buttons(back, Line::Full));
            let text = t!("There is nothing more to do.");
            return vec![(Item::Status("check", title, text.into()), parts)];
        }
        let sum = Sum::of(all.iter()).words();
        let title = match forced {
            true => tf!("{app}: {things} found", app = name, things = sum),
            false => tf!("{app} is gone. It left {things}.", app = name, things = sum),
        };
        let text = t!(
            "They do no harm if they stay. What you remove can be brought back: files from \
             the Recycle Bin, registry entries from here."
        );
        let mut out = vec![(Item::Status("check", title, text.into()), parts)];
        for class in [Class::Sure, Class::Probably] {
            if self.group(class).next().is_none() {
                continue;
            }
            out.push((Item::Group(class), vec![]));
            if class == Class::Probably && !self.unsure {
                continue;
            }
            out.extend(self.group(class).map(|i| {
                let mut parts = Vec::new();
                if self.find == Some(i) {
                    let named = words::describe(&flow.app, &all[i].what);
                    if named.full != named.place {
                        parts.push(Part::Hint(named.full));
                    }
                    if named.path.is_some() {
                        let show = button(SHOW, t!("Show in Explorer"), false);
                        parts.push(Part::Buttons(vec![vec![show]], Line::Quiet));
                    }
                }
                (Item::Find(i), parts)
            }));
        }
        out
    }

    // --- Drawing ---

    pub(super) fn draw_flow(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, flow: &Flow, t: &Theme) {
        self.draw_flow_head(g, ui, rect(r.x, r.y + 12.0, r.w, HEAD_H), flow, t);
        let y = self.draw_message(g, ui, (r.x, r.y + 12.0 + HEAD_H, r.w), t);
        let chooses = !self.finds().is_empty();
        let foot = if chooses { FOOT_H } else { 0.0 };
        self.view = rect(r.x, y, r.w, (r.y + r.h - y - foot).max(0.0));
        self.draw_items(g, ui, t);
        if chooses {
            self.draw_foot(g, ui, rect(r.x, r.y + r.h - foot, r.w, foot), t);
        }
    }

    /// The app, and where in the whole we are.
    fn draw_flow_head(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, flow: &Flow, t: &Theme) {
        let a = &flow.app;
        let icon = a
            .icon
            .as_ref()
            .map_or(String::new(), |p| p.display().to_string());
        let line = rect(r.x, r.y, r.w, 28.0);
        let n = self.nums.get(&a.id).copied().unwrap_or(0xFFFF);
        let app = (ICONS + n, icon.as_str(), a.name.as_str());
        parts::app(g, ui, line, app, (font(16, 600), t.text), t);
        ui.add(Widget::new(HEAD, Role::Text, line, a.name.clone()));

        let (now, over) = step_of(&flow.step);
        let mut widths = STEPS_NAMES.map(|s| 28.0 + g.text_width(lang::get(s), LABEL).ceil() + 1.0);
        let all = steps(flow);
        // Where there is no room for all names, only the step of now has its own.
        let only = widths[all.clone()].iter().map(|w| w + 20.0).sum::<f32>() - 20.0 > r.w;
        for i in all.clone().filter(|i| only && *i != now) {
            widths[i] = 20.0;
        }
        let gap = (r.w - widths.iter().sum::<f32>()) / 3.0 - 16.0;
        let gap = gap.clamp(4.0, 40.0);
        let (mut x, y) = (r.x, r.y + 36.0);
        for i in all.clone() {
            let name = lang::get(STEPS_NAMES[i]);
            let done = i < now || i == now && over;
            let current = i == now && !over;
            let disc = rect(x, y + 4.0, 20.0, 20.0);
            let ink = if current { t.text } else { t.text_secondary };
            if done {
                g.rrect(disc, 10.0, Some(faded(t.accent, 0.16)), edge(t));
                g.icon("check", rect(x + 3.0, y + 7.0, 14.0, 14.0), t.accent);
            } else {
                let fill = current.then_some(t.accent);
                let line = (!current).then_some((faded(t.text_secondary, 0.6), 1.0));
                g.rrect(disc, 10.0, fill, line);
                let ink = if current { t.on_accent } else { ink };
                g.text(
                    &(i + 1 - all.start).to_string(),
                    disc,
                    font(12, 600),
                    ink,
                    Align::Center,
                );
            }
            let at = rect(x + 28.0, y, widths[i] - 28.0, 28.0);
            let look = if current { font(13, 600) } else { LABEL };
            if at.w > 0.0 {
                g.text(name, at, look, ink, Align::Left);
            }
            x += widths[i] + 8.0;
            if i + 1 < all.end {
                let mid = parts::snap(g, y + 14.0);
                g.line((x, mid), (x + gap, mid), rule(t), 1.0, false);
            }
            x += gap + 8.0;
        }
        let n = (now + 1).saturating_sub(all.start).max(1);
        let (of, step) = (all.len(), lang::get(STEPS_NAMES[now]));
        let text = match over {
            true => tf!(
                "Step {n} of {of}: {step}, done",
                n = n,
                of = of,
                step = step
            ),
            false => tf!("Step {n} of {of}: {step}, now", n = n, of = of, step = step),
        };
        ui.add(Widget::new(
            STEPS,
            Role::Text,
            rect(r.x, y, r.w, 28.0),
            text,
        ));
    }

    /// What is ticked, and the two ways on. It stays in place however many finds there are.
    fn draw_foot(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        g.line((r.x, r.y), (r.x + r.w, r.y), rule(t), 1.0, false);
        let sum = Sum::of(self.finds().iter().filter(|f| f.ticked));
        let (y, h) = (r.y + 14.0, 32.0);
        let n = sum.n();
        let label = if n == 0 {
            t!("Remove").to_string()
        } else {
            tf!("Remove {n}", n = n)
        };
        let w = kit::button_width(g, &label);
        let at = rect(r.x + r.w - w, y, w, h);
        let leave = t!("Leave everything");
        let leave_w = kit::button_width(g, leave);
        let left = rect(at.x - 8.0 - leave_w, y, leave_w, h);
        let line = rect(r.x, y, (left.x - 12.0 - r.x).max(0.0), h);
        let of = self.order.len();
        let text = match (n, sum.size()) {
            (0, _) => t!("Nothing is ticked").into(),
            (n, s) if s.is_empty() => tf!("{n} of {of} ticked", n = n, of = of),
            (n, s) => tf!("{n} of {of} ticked, {size}", n = n, of = of, size = s),
        };
        parts::lines(g, &text, line, NAME, t.text);
        ui.add(Widget::new(TICKED, Role::Text, line, text));
        kit::button(g, ui, BACK, left, leave, kit::Look::Plain, true, t);
        kit::button(g, ui, REMOVE, at, &label, kit::Look::Main, n > 0, t);
    }

    pub(super) fn draw_flow_item(
        &self,
        g: &mut Gfx,
        ui: &mut Ui,
        r: Rect,
        item: &Item,
        open: bool,
        t: &Theme,
    ) {
        match item {
            Item::App(_) => {}
            Item::Status(icon, title, text) => {
                let disc = rect(r.x, r.y + 2.0, DISC, DISC);
                g.rrect(disc, DISC / 2.0, Some(faded(t.accent, 0.16)), edge(t));
                let at = rect(disc.x + 11.0, disc.y + 11.0, 22.0, 22.0);
                g.icon(icon, at, t.accent);
                let w = (r.w - STATUS_X).max(40.0);
                let x = r.x + STATUS_X;
                let h = g.paragraph(title, (x, r.y), w, TITLE, Some(t.text));
                g.paragraph(
                    text,
                    (x, r.y + h + 4.0),
                    w.min(620.0),
                    TEXT,
                    Some(t.text_secondary),
                );
                let all = format!("{title}. {text}");
                ui.add(Widget::new(
                    STATUS,
                    Role::Text,
                    rect(r.x, r.y, r.w, r.h),
                    all,
                ));
                // Told once, when it changes.
                ui.strip.clone_from(title);
            }
            Item::Progress(done, of) => {
                let (x, w) = (r.x + STATUS_X, r.w - STATUS_X);
                let text = tf!("{done} of {of}", done = done, of = of);
                let text_w = g.text_width(&text, SMALL).ceil() + 1.0;
                let at = rect(x + w - text_w, r.y + 8.0, text_w, 20.0);
                g.text(&text, at, SMALL, t.text, Align::Right);
                let bar = rect(x, r.y + 15.0, (w - text_w - 12.0).max(0.0), 6.0);
                g.rrect(bar, 3.0, Some(faded(t.text, 0.10)), edge(t));
                let part = *done as f32 / (*of).max(1) as f32;
                let full = rect(bar.x, bar.y, (bar.w * part.min(1.0)).max(6.0), bar.h);
                g.rrect(full, 3.0, Some(t.accent), None);
                let at = rect(x, r.y + 8.0, w, 20.0);
                ui.add(Widget::new(
                    PROGRESS,
                    Role::Image,
                    at,
                    tf!("{done} of {of} removed", done = done, of = of),
                ));
            }
            Item::Group(class) => self.draw_group(g, ui, r, *class, t),
            Item::Find(i) => {
                if let Some(f) = self.finds().get(*i) {
                    self.draw_find(g, ui, r, (*i, f), open, t);
                }
            }
            Item::Kept(i) => {
                let Some(flow) = &self.flow else { return };
                let Step::Done(o) = &flow.step else { return };
                let Some((what, why)) = o.kept.get(*i) else {
                    return;
                };
                let named = words::describe(&flow.app, what);
                let r = rect(r.x + STATUS_X, r.y, r.w - STATUS_X, r.h);
                let end = r.x + r.w;
                draw_lines(g, (&named.place, why), (r.x + 28.0, r.y, end), t);
                g.icon(
                    named.icon,
                    rect(r.x, r.y + 8.0, 16.0, 16.0),
                    t.text_secondary,
                );
                let text = format!("{}. {why}", named.place);
                ui.add(Widget::new(KEPT + *i as u32, Role::Text, r, text));
            }
        }
    }

    fn draw_group(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, class: Class, t: &Theme) {
        let all = self.finds();
        let sum = Sum::of(self.group(class).map(|i| &all[i]));
        let ticked = self.group(class).filter(|i| all[*i].ticked).count();
        let (name, text) = match class {
            Class::Sure => (
                t!("Surely its own"),
                t!("They were in its folder or have exactly its name."),
            ),
            Class::Probably => (
                t!("Maybe not its own"),
                t!("The name is only similar. Look at each one before you tick it."),
            ),
        };
        let id = GROUPS + class as u32;
        let folds = class == Class::Probably;
        let shown = !folds || self.unsure;
        let r = rect(r.x, r.y, r.w, TWO_LINES);
        let line = rect(r.x + ICON_X, r.y + 4.0, r.w - ICON_X - 28.0, 22.0);
        if folds {
            parts::ground(g, ui, id, r, false, t);
            let icon = if shown {
                "alt_arrow_down"
            } else {
                "alt_arrow_right"
            };
            let at = rect(r.x + r.w - 16.0, r.y + 16.0, 16.0, 16.0);
            g.icon(icon, at, t.text_secondary);
        }
        let look = font(15, 600);
        let w = g.text_width(name, look).ceil() + 1.0;
        g.text(name, line, look, t.text, Align::Left);
        let count = rect(
            line.x + w + 10.0,
            line.y,
            (line.w - w - 10.0).max(0.0),
            line.h,
        );
        let many = match (shown, ticked) {
            (false, 0) => tf!("{things}, not ticked", things = sum.words()),
            _ => sum.words(),
        };
        g.text(&many, count, SMALL, t.text_secondary, Align::Left);
        let below = rect(line.x, r.y + 25.0, line.w, 20.0);
        parts::lines(g, text, below, SMALL, t.text_secondary);
        let value = tf!("{things}, {n} ticked.", things = sum.words(), n = ticked);
        let value = format!("{value} {text}");
        ui.add(Widget {
            action: if folds { id } else { 0 },
            value,
            ..Widget::new(id, if folds { Role::Button } else { Role::Text }, r, name)
        });
        if let Some(w) = ui.widgets.last_mut().filter(|_| folds) {
            w.expanded = Some(shown);
        }
        if shown {
            let on = match ticked {
                0 => Some(false),
                n if n == sum.n() => Some(true),
                _ => None,
            };
            let tick = GROUP_TICKS + class as u32;
            let at = parts::snap(g, r.y + 6.0);
            kit::tick(g, ui, tick, (r.x, at), on, t);
            ui.add(Widget {
                action: tick,
                selected: on == Some(true),
                value: tf!("{done} of {of}", done = ticked, of = sum.n()),
                ..Widget::new(
                    tick,
                    Role::Switch,
                    rect(r.x - 5.0, r.y + 1.0, 28.0, 28.0),
                    tf!("Tick all: {name}", name = name),
                )
            });
        }
    }

    fn draw_find(
        &self,
        g: &mut Gfx,
        ui: &mut Ui,
        r: Rect,
        (i, f): (usize, &Find),
        open: bool,
        t: &Theme,
    ) {
        let Some(flow) = &self.flow else { return };
        let (id, tick) = (FINDS + i as u32, TICKS + i as u32);
        if !open {
            parts::ground(g, ui, id, r, false, t);
        }
        let named = words::describe(&flow.app, &f.what);
        let sized = Sum::of(std::iter::once(f)).size();
        let w = match sized.as_str() {
            "" => 0.0,
            s => g.text_width(s, SMALL).ceil() + 1.0,
        };
        let at = rect(r.x + r.w - w, r.y + 5.0, w, 20.0);
        g.text(&sized, at, SMALL, t.text, Align::Right);
        let at = rect(r.x + ICON_X, parts::snap(g, r.y + 7.0), 16.0, 16.0);
        g.icon(named.icon, at, t.text_secondary);
        let end = r.x + r.w - w - 12.0;
        draw_lines(g, (&f.why, &named.place), (r.x + NAME_X, r.y, end), t);
        let ticked = if f.ticked {
            t!("Ticked")
        } else {
            t!("Not ticked")
        };
        ui.add(Widget {
            action: id,
            selected: f.ticked,
            value: format!("{ticked}. {}. {sized}", named.place),
            ..Widget::new(id, Role::ListItem, parts::row(r), f.why.clone())
        });
        if let Some(w) = ui.widgets.last_mut() {
            w.expanded = Some(open);
        }
        let y = parts::snap(g, r.y + 6.0);
        kit::tick(g, ui, tick, (r.x, y), Some(f.ticked), t);
        ui.add(Widget {
            action: tick,
            selected: f.ticked,
            tab: false, // Space on the row does the same
            ..Widget::new(
                tick,
                Role::Switch,
                rect(r.x - 5.0, r.y + 1.0, 28.0, 28.0),
                tf!("Remove {what}", what = named.place),
            )
        });
    }
}

/// What is said of a thing, and below it the rest. From `x` to `end`.
fn draw_lines(g: &mut Gfx, (first, second): (&str, &str), (x, y, end): (f32, f32, f32), t: &Theme) {
    let w = (end - x).max(0.0);
    g.text(first, rect(x, y + 5.0, w, 20.0), NAME, t.text, Align::Left);
    let below = rect(x, y + 24.0, w, 20.0);
    g.text(second, below, SMALL, t.text_secondary, Align::Left);
}
