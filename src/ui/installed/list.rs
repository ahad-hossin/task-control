//! The list of installed apps, and the way from it into an uninstallation.

use crate::control::{self, Job};
use crate::ui::apps::unix_now;
use crate::ui::dialog::{Dialog, Look};
use crate::ui::gfx::Align;
use crate::ui::notifications::part::{fact, Line};
use crate::ui::parts::{COUNT, NAME, ROW_H, SMALL};
use crate::ui::widgets::{Menu, MenuItem, Widget};
use crate::uninstall::How;

use super::*;

/// The least width of a column.
const COLUMN: f32 = 88.0;
const HEAD_H: f32 = 28.0;
/// What the names keep when all columns are there.
const NAMES: f32 = 332.0;

/// The columns with values, each `w` wide, with their right ends for a list as wide as `r`.
fn columns(r: Rect, w: f32) -> Vec<(Sort, f32)> {
    let all = [Sort::Size, Sort::Used, Sort::Installed];
    let n = if narrow(r.w, w) { 2 } else { 3 };
    let end = |(i, c)| (c, r.x + r.w - i as f32 * (w + 8.0));
    all.into_iter().take(n).enumerate().map(end).collect()
}

/// The day of the installation is only in the open row.
fn narrow(list: f32, column: f32) -> bool {
    list < NAMES + 3.0 * (column + 8.0)
}

/// Room for each head with its arrow and for the longest values.
fn column_width(g: &mut Gfx) -> f32 {
    let heads = [Sort::Size, Sort::Used, Sort::Installed];
    let heads = heads.map(|s| g.text_width(s.name(), COUNT) + 23.0);
    let cells = words::longest(unix_now()).map(|c| g.text_width(&c, SMALL) + 1.0);
    heads
        .into_iter()
        .chain(cells)
        .fold(COLUMN, |a, w| a.max(w.ceil()))
}

impl Installed {
    pub(super) fn num(&self, at: usize) -> u32 {
        self.nums.get(&self.all[at].id).copied().unwrap_or(0)
    }

    /// Puts both lists together.
    pub(super) fn merge(&mut self) {
        let both = [&self.registry, &self.store];
        let known = both.into_iter().flatten().flatten().flatten();
        self.all = known.cloned().collect();
        for a in &self.all {
            let next = self.nums.len() as u32;
            self.nums.entry(a.id.clone()).or_insert(next);
        }
        self.relist();
    }

    /// Makes the lines from the search and the order.
    pub(super) fn relist(&mut self) {
        let query = self.search.text.trim().to_lowercase();
        let hit = |i: &usize| {
            let a = &self.all[*i];
            [&a.name, &a.publisher]
                .iter()
                .any(|s| s.to_lowercase().contains(&query))
        };
        let mut lines: Vec<usize> = (0..self.all.len()).filter(hit).collect();
        let (sort, back) = self.sort;
        lines.sort_by(|a, b| words::compare(&self.all[*a], &self.all[*b], sort, back));
        self.lines = lines;
    }

    pub(super) fn searched(&mut self) {
        self.scroll.y = 0.0;
        self.open = None;
        self.relist();
    }

    pub(super) fn typed(&mut self, ev: &Event) -> bool {
        let before = self.search.text.clone();
        let used = self.search.on_event(ev);
        if self.search.text != before {
            self.searched();
        }
        used
    }

    fn opened(&self) -> Option<&App> {
        let id = self.open.as_ref()?;
        self.all.iter().find(|a| a.id == *id)
    }

    // --- Actions ---

    pub(super) fn act_list(&mut self, a: u32) {
        match a {
            CLEAR | RESET => {
                self.search.clear();
                self.grab = Some((SEARCH_ID, true));
                self.searched();
            }
            EARLIER => {
                let anchor = self.earlier;
                let now = unix_now();
                let mut items = vec![MenuItem::note(t!("Put registry entries back"))];
                let all = self.backups.iter().take(EARLIER_MAX).enumerate();
                items.extend(all.map(|(i, b)| {
                    MenuItem::new(&b.app, PUT + i as u32).value(words::ago(b.time, now))
                }));
                items.push(MenuItem::separator());
                items.push(MenuItem::note(t!("Files are in the Recycle Bin")));
                self.out.push(Cmd::Menu(Menu {
                    owner: EARLIER,
                    anchor,
                    items,
                }));
            }
            PUT..TEXTS => {
                let Some(b) = self.backups.get((a - PUT) as usize).cloned() else {
                    return;
                };
                let text = t!(
                    "Its settings in the registry are then as they were before you removed \
                     them. This does not install the app again."
                );
                self.ask(
                    ASK_PUT_BACK,
                    tf!("Put the registry entries of {app} back?", app = b.app),
                    text.into(),
                    &[(t!("Put back"), Look::Main)],
                );
                self.putting = Some(b);
            }
            UNINSTALL | FORCE => {
                if let Some(app) = self.opened().cloned() {
                    self.wish(app, a == FORCE);
                }
            }
            FOLDER => {
                if let Some(folder) = self.opened().and_then(|a| a.folder.clone()) {
                    self.message.clear();
                    self.reveal(folder);
                }
            }
            ROWS..FINDS => {
                let app = self
                    .all
                    .iter()
                    .find(|x| self.nums.get(&x.id) == Some(&(a - ROWS)));
                let id = app.map(|a| a.id.clone());
                self.message.clear();
                self.open = if self.open == id { None } else { id };
                self.reveal = Some(a);
            }
            _ => {
                let Some(sort) = Sort::ALL.get((a - SORT) as usize).copied() else {
                    return;
                };
                self.sort = (sort, self.sort == (sort, false));
                self.scroll.y = 0.0;
                self.relist();
            }
        }
    }

    pub(super) fn ask(&mut self, tag: u32, title: String, text: String, yes: &[(&str, Look)]) {
        let yes = yes.iter().map(|(label, look)| (label.to_string(), *look));
        self.out.push(Cmd::Ask(Dialog {
            owner: OWNER,
            tag,
            title,
            text,
            check: None,
            buttons: [(t!("Cancel").to_string(), Look::Plain)]
                .into_iter()
                .chain(yes)
                .collect(),
        }));
    }

    /// What runs out of the folder of `app`.
    fn running(&self, app: &App) -> Vec<(u32, String)> {
        let Some(folder) = app.folder.as_ref().map(|f| f.display().to_string()) else {
            return Vec::new();
        };
        let mut live: Vec<u32> = lock(&self.shared.live).procs.values().copied().collect();
        live.sort_unstable();
        live.dedup();
        let reg = lock(&self.shared.apps);
        let name = |id: u32| {
            let meta = reg
                .meta(id)
                .filter(|m| crate::apps::under(&m.path, &folder))?;
            Some((id, meta.name.clone()))
        };
        live.into_iter().filter_map(name).collect()
    }

    /// Uninstalls `app`, after a question where something would be lost at once.
    pub(super) fn wish(&mut self, app: App, forced: bool) {
        self.message.clear();
        let running = self.running(&app);
        let store = matches!(app.how, How::Package(_));
        let lost = t!(
            "Windows removes it together with its settings and what it saved on this PC. \
             That does not go to the Recycle Bin."
        );
        if !running.is_empty() {
            let mut text =
                t!("Save your work in it first. When it is ended, what is not saved is lost.")
                    .to_string();
            let others: Vec<&str> = running
                .iter()
                .map(|r| r.1.as_str())
                .filter(|n| *n != app.name)
                .collect();
            if !others.is_empty() {
                text = format!(
                    "{text}\n\n{}",
                    tf!("Running now: {apps}.", apps = others.join(", "))
                );
            }
            if store {
                text = format!("{text}\n\n{lost}");
            }
            let title = tf!("{app} is running", app = app.name);
            let yes = [
                (t!("Uninstall anyway"), Look::Plain),
                (t!("End and uninstall"), Look::Danger),
            ];
            self.ask(ASK_RUNNING, title, text, &yes);
        } else if store {
            let title = tf!("Uninstall {app}?", app = app.name);
            self.ask(
                ASK_STORE,
                title,
                lost.into(),
                &[(t!("Uninstall"), Look::Danger)],
            );
        } else {
            self.send(Order::Begin(app.into(), forced));
            return;
        }
        self.wish = Some(Wish {
            app,
            forced,
            running,
        });
    }

    pub(super) fn answered(&mut self, tag: u32, button: u8) -> bool {
        match (tag, button) {
            (ASK_RUNNING | ASK_STORE, 0) => self.wish = None,
            (ASK_RUNNING, 2) => {
                let running = self.wish.as_ref().map(|w| w.running.clone());
                for (app, name) in running.unwrap_or_default() {
                    let job = Job::Kill { app, only: None };
                    match control::ask(&self.shared, OWNER, job) {
                        Some(id) => self.asked.push((id, Ask::End(name))),
                        None => self.ended(&name, Reply::Failed),
                    }
                }
            }
            (ASK_RUNNING | ASK_STORE, _) => self.go(),
            (ASK_PUT_BACK, 1) => {
                if let Some(b) = self.putting.take() {
                    self.put_back(b);
                }
            }
            (ASK_REMOVE, 1) => self.remove(),
            _ => return false,
        }
        true
    }

    fn go(&mut self) {
        if let Some(w) = self.wish.take() {
            self.send(Order::Begin(w.app.into(), w.forced));
        }
    }

    /// The program `name` was to be ended. Once all are, the uninstallation begins.
    pub(super) fn ended(&mut self, name: &str, reply: Reply) {
        let why = match reply {
            Reply::Action(r) => r.failed.into_iter().next().map(|f| f.1),
            _ => Some(t!("this did not work").into()),
        };
        if let Some(why) = why {
            let failed = tf!("{app} could not be ended: {why}.", app = name, why = why);
            let then = tf!(
                "Close it yourself, or choose \"{button}\".",
                button = t!("Uninstall anyway")
            );
            self.message = format!("{failed} {then}");
            self.wish = None;
        } else if !self.asked.iter().any(|a| matches!(a.1, Ask::End(_))) {
            self.go();
        }
    }

    // --- Drawing ---

    /// What stands at the right end of the line with the tabs, `r`.
    pub(super) fn draw_tools(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        if self.flow.is_some() {
            return;
        }
        let at = rect(r.x + r.w - 32.0, r.y, 32.0, 32.0);
        if !self.backups.is_empty() {
            let text = t!("Removed earlier");
            let w = parts::plain_width(g, text);
            self.earlier = rect(at.x - w - 4.0, r.y + 2.0, w, 28.0);
            parts::plain(g, ui, EARLIER, self.earlier, text, None, text, t);
            if let Some(w) = ui.widgets.last_mut() {
                w.expanded = Some(ui.menu.as_ref().is_some_and(|m| m.owner == EARLIER));
            }
        }
        kit::icon_button(g, ui, REFRESH, at, ("refresh", 18.0), t!("Read again"), t);
    }

    pub(super) fn list_items(&self) -> Vec<(Item, Vec<Part>)> {
        let card = |i: &usize| {
            let a = &self.all[*i];
            match self.open.as_ref() == Some(&a.id) {
                true => card(a, unix_now(), narrow(self.view.w, self.column)),
                false => Vec::new(),
            }
        };
        self.lines
            .iter()
            .map(|i| (Item::App(*i), card(i)))
            .collect()
    }

    pub(super) fn draw_list(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        let mut y = r.y + parts::TOP;
        let line = rect(r.x, y, r.w, parts::SEARCH_H);
        let hint = match self.all.len() {
            0 => t!("Search").into(),
            n => tn!(n, "Search {n} app", "Search {n} apps"),
        };
        let words = ("magnifier", hint.as_str(), t!("Search installed apps"));
        parts::field(g, ui, SEARCH_ID, line, &self.search, words, CLEAR, t);
        y += line.h + 8.0;
        if !self.lines.is_empty() {
            let text = t!("Click an app to uninstall it or to see more about it.");
            let at = rect(r.x, y, r.w, 20.0);
            g.text(text, at, SMALL, t.text_secondary, Align::Left);
            ui.add(Widget::new(HELP, Role::Text, at, text));
            y += 24.0;
        }
        y = self.draw_message(g, ui, (r.x, y, r.w), t);
        if let (Some(Ok(_)), Some(Err(_))) = (&self.registry, &self.store) {
            let text = t!("Apps from the Store could not be read. Press F5 to try again.");
            let at = rect(r.x, y, r.w, 20.0);
            g.text(text, at, SMALL, t.text_secondary, Align::Left);
            ui.add(Widget::new(STORE, Role::Text, at, text));
            y += 24.0;
        }
        self.view = rect(r.x, y, r.w, (r.y + r.h - y).max(0.0));
        let query = tf!(
            "Nothing matches \u{201C}{query}\u{201D}",
            query = self.search.text.trim()
        );
        let note = match &self.registry {
            None => Some((t!("Reading installed apps\u{2026}"), "", None)),
            Some(Err(why)) => {
                let title = t!("Installed apps cannot be read now");
                Some((title, why.as_str(), Some((RETRY, t!("Try again")))))
            }
            Some(Ok(_)) if self.all.is_empty() => {
                Some((t!("Windows lists no installed apps"), "", None))
            }
            Some(Ok(_)) if self.lines.is_empty() => {
                Some((query.as_str(), "", Some((RESET, t!("Clear search")))))
            }
            _ => None,
        };
        if let Some((title, text, button)) = note {
            self.scroll.set(self.view, 0.0);
            parts::say(g, ui, NOTE, self.view, (title, text), button, t);
            return;
        }
        self.column = column_width(g);
        self.draw_heads(g, ui, rect(r.x, y, r.w, HEAD_H), t);
        self.view.y += HEAD_H;
        self.view.h = (self.view.h - HEAD_H).max(0.0);
        self.draw_items(g, ui, t);
    }

    /// The names of the columns. A click sorts, another one the other way round.
    fn draw_heads(&self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        let all = columns(r, self.column);
        for (i, sort) in Sort::ALL.into_iter().enumerate() {
            let end = all.iter().find(|c| c.0 == sort).map(|c| c.1);
            if end.is_none() && sort != Sort::Name {
                continue;
            }
            let id = SORT + i as u32;
            let on = self.sort.0 == sort;
            let text_w = g.text_width(sort.name(), COUNT).ceil() + 1.0;
            let w = text_w + 16.0;
            // The text stands over the values, the arrow on the side away from the edge.
            let at = match end {
                Some(end) => rect(end + 8.0 - w - 14.0, r.y, w + 14.0, r.h),
                None => rect(r.x + INDENT - 8.0, r.y, w + 14.0, r.h),
            };
            let heat = ui.heat(id).min(1.0);
            if heat > 0.0 {
                g.rrect(at, 8.0, Some(faded(t.text, 0.06 * heat)), edge(t));
            }
            let ink = if on || ui.hot == Some(id) {
                t.text
            } else {
                t.text_secondary
            };
            let (left, align) = match end {
                Some(end) => (end - text_w, Align::Right),
                None => (at.x + 8.0, Align::Left),
            };
            g.text(sort.name(), rect(left, r.y, text_w, r.h), COUNT, ink, align);
            if on {
                let x = if end.is_some() {
                    at.x + 13.0
                } else {
                    left + text_w + 7.0
                };
                let y = r.y + r.h / 2.0;
                let d = if sort.down(self.sort.1) { 2.0 } else { -2.0 };
                g.polyline(&[(x - 4.0, y - d), (x, y + d), (x + 4.0, y - d)], ink, 1.5);
            }
            let next = sort.order(on && !self.sort.1);
            let now = if on { sort.order(self.sort.1) } else { "" };
            ui.add(Widget {
                action: id,
                selected: on,
                value: now.into(),
                ..Widget::new(
                    id,
                    Role::Button,
                    at,
                    tf!(
                        "Sort by {column}, {order}",
                        column = sort.name(),
                        order = next
                    ),
                )
            });
        }
    }

    pub(super) fn draw_app(
        &self,
        g: &mut Gfx,
        ui: &mut Ui,
        r: Rect,
        i: usize,
        open: bool,
        t: &Theme,
    ) {
        let (a, n) = (&self.all[i], self.num(i));
        let id = ROWS + n;
        if !open {
            parts::ground(g, ui, id, r, false, t);
        }
        let now = unix_now();
        let mut end = r.x + r.w;
        let mut said = Vec::new();
        for (column, right) in columns(r, self.column) {
            // What it is sorted by is what one compares.
            let ink = if self.sort.0 == column {
                t.text
            } else {
                t.text_secondary
            };
            let at = rect(right - self.column, r.y, self.column, r.h);
            g.text(&words::cell(a, column, now), at, SMALL, ink, Align::Right);
            end = at.x - 8.0;
            said.insert(
                0,
                format!("{} {}", column.name(), words::fact(a, column, now)),
            );
        }
        let mark = match a.how {
            How::Missing => t!("Uninstaller gone"),
            _ => "",
        };
        let mark_w = if mark.is_empty() {
            0.0
        } else {
            parts::mark_width(g, mark) + 10.0
        };
        let icon = a
            .icon
            .as_ref()
            .map_or(String::new(), |p| p.display().to_string());
        let line = rect(r.x, r.y, (end - r.x - mark_w).max(60.0), ROW_H);
        let app = (ICONS + n, icon.as_str(), a.name.as_str());
        let x = parts::app(g, ui, line, app, (NAME, t.text), t);
        if !mark.is_empty() {
            parts::mark(g, (x + 10.0, r.y + r.h / 2.0), mark, t);
            said.push(mark.into());
        }
        ui.add(Widget {
            action: id,
            selected: open,
            value: said.join(", "),
            ..Widget::new(id, Role::ListItem, parts::row(r), a.name.clone())
        });
        if let Some(w) = ui.widgets.last_mut() {
            w.expanded = Some(open); // `add` takes it for that of a menu
        }
    }
}

/// What the open row of an app says and offers.
fn card(a: &App, now: i64, narrow: bool) -> Vec<Part> {
    let mut out = Vec::new();
    let mut buttons = Vec::new();
    let hint = match &a.how {
        How::Refused(why) => {
            out.push(Part::Verdict(
                format!(
                    "{} {}.",
                    t!("It cannot be uninstalled here."),
                    lang::get(why)
                ),
                false,
            ));
            ""
        }
        How::Missing => {
            out.push(Part::Verdict(
                t!("Its uninstaller is gone, so Windows cannot remove it.").into(),
                false,
            ));
            buttons.push(vec![button(FORCE, t!("Remove without uninstaller"), true)]);
            t!(
                "Looks for its files and settings and shows them to you. Nothing is removed before you \
                 have seen it and said yes."
            )
        }
        How::Package(_) => {
            buttons.push(vec![button(UNINSTALL, t!("Uninstall"), true)]);
            t!("Asks first. Then you see what is left of it, and decide what goes.")
        }
        How::Msi(_) | How::Command(_) => {
            buttons.push(vec![button(UNINSTALL, t!("Uninstall"), true)]);
            t!(
                "Opens its own uninstaller; Windows may ask for permission. Then you see what it left \
                 behind, and decide what goes."
            )
        }
    };
    if a.folder.is_some() {
        buttons.push(vec![button(FOLDER, t!("Show folder"), false)]);
    }
    if !buttons.is_empty() {
        out.push(Part::Buttons(buttons, Line::Full));
    }
    if !hint.is_empty() {
        out.push(Part::Hint(hint.into()));
    }
    out.push(Part::Space(12.0));
    for (label, value) in [(t!("Publisher"), &a.publisher), (t!("Version"), &a.version)] {
        if !value.is_empty() {
            out.push(fact(label, value, None));
        }
    }
    // What the row says already is not said again.
    if narrow {
        let day = words::fact(a, Sort::Installed, now);
        out.push(fact(Sort::Installed.name(), day, None));
    }
    if a.last_used.is_none() {
        out.push(fact(
            Sort::Used.name(),
            words::fact(a, Sort::Used, now),
            None,
        ));
    }
    if let Some(folder) = &a.folder {
        out.push(fact(t!("Folder"), folder.display().to_string(), None));
    }
    out
}
