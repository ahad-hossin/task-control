//! How the table looks: columns and their places, the head, the rows, and the line above them.

use crate::apps::AppKind;
use crate::control::Prio;
use crate::model::*;
use crate::ui::actions::{prio_name, why_not, Verb};
use crate::ui::gfx::{Align, Font, Gfx, Rect};
use crate::ui::graph;
use crate::ui::kit::{self, edge, faded, font, rect, Look};
use crate::ui::monitor::{self, Monitor, HEADLINE, LIST_PROCS, LIST_ROWS, TWISTS};
use crate::ui::parts::{self, INDENT, SMALL};
use crate::ui::theme::{Color, Theme};
use crate::ui::timebar;
use crate::ui::widgets::{high_contrast_theme, inside, Menu, MenuItem, Role, Ui, Widget};
use crate::ui::{fmt, procs};

use super::super::{
    activity_icons, activity_width, draw_activity, draw_marks, group_name, marks_width,
    set_expanded, visible_rows, windows_text, Line, RowVm, DETAILS, DUMP, DUMP_STOP, END, PRIORITY,
    SUSPEND, WINDOWS,
};
use super::*;

/// Room for the arrow of a row that opens.
const TWIST: f32 = 18.0;
/// Between the edge of a cell and its text.
const PAD: f32 = 8.0;
/// How far a process is indented for the first ones above it, and for each further one. A name
/// far below has to be read too.
fn indent(depth: u8) -> f32 {
    f32::from(depth.min(2)) * 10.0 + f32::from(depth.clamp(2, 6) - 2) * 3.0
}

/// Height of the bar below a table that is wider than the window.
const SIDE_H: f32 = 12.0;
const APP: Font = font(13, 500);
const TOTAL: Font = font(13, 600);
/// The heading of a group.
const TYPE: Font = TOTAL;
const HEAD_NAME: Font = font(12, 400);
/// The name beside columns that the user has chosen: they are scrolled, so it need not be cut.
const NAME_BESIDE: f32 = 220.0;
/// Width of the mark of what is selected.
const MARK: f32 = 3.0;
const DASH: &str = "\u{2013}";

pub fn arrange(m: &mut Monitor, g: &mut Gfx, r: Rect) -> Rect {
    if !m.list.table.on {
        return r;
    }
    let sys = &m.sys;
    let s = &mut m.list;
    let head = rect(r.x, r.y - HEAD_H, r.w, HEAD_H);
    let fit = s.table.fit.take();
    if let Some(col) = fit {
        let w = s.widest(g, col, r, sys).clamp(WIDTHS.0, WIDTHS.1);
        s.table.cols.widths.insert(col, w);
        s.table.cols_text = s.table.cols.save();
        super::store(&m.shared, COLUMNS_KEY, &s.table.cols_text);
    }
    let t = &mut s.table;
    let saved = crate::recorder::lock(&m.shared.settings)
        .get(COLUMNS_KEY)
        .cloned()
        .unwrap_or_default();
    if saved != t.cols_text && t.drag.is_none() {
        t.cols = Cols::load(&saved);
        t.cols_text = saved;
    }
    let mut all: Vec<(Col, f32)> = (t.cols.on.iter().skip(1))
        .filter(|c| c.there())
        .map(|&c| (c, t.cols.widths.get(&c).copied()))
        .map(|(c, w)| (c, w.unwrap_or_else(|| standard_width(g, c, sys))))
        .collect();
    // The names of the groups stand in the first column too.
    let groups = [AppKind::App, AppKind::Background, AppKind::Windows].map(|k| type_text(k, 88));
    let groups = groups.map(|text| g.text_width(&text, TYPE).ceil() + 1.0);
    let names = groups.into_iter().fold(0.0, f32::max) + TWIST + PAD;
    let names = names.max(NAME_MIN);
    let own = t.cols.widths.get(&Name).copied();
    let sum = |all: &[(Col, f32)]| all.iter().map(|c| c.1).sum::<f32>();
    let mut free = NAME_BESIDE.min(r.w * 0.4);
    if t.cols.standard() {
        free = names;
        let least = own.unwrap_or(names);
        for col in LEAVE {
            if least + sum(&all) <= r.w {
                break;
            }
            all.retain(|c| c.0 != col);
        }
    }
    // Most of the time few have a status. The name gets the room that is not needed for it.
    if std::mem::take(&mut t.status_due) {
        let texts = s.lines.iter().filter_map(|line| match *line {
            Line::Row(i) => {
                let row = &s.rows[i];
                Some(t.row_text(Status, row, t.rows.get(&row.app)?))
            }
            Line::Proc(i, _) => {
                let p = s.procs.lines.get(i)?;
                Some(t.line_text(Status, p, t.at(p.key)))
            }
            _ => None,
        });
        let texts: HashSet<String> = texts.collect();
        let most = texts.iter().map(|text| g.text_width(text, SMALL));
        t.status_w = (most.fold(0.0, f32::max) + 2.0 * PAD).ceil() + 1.0;
    }
    if !t.cols.widths.contains_key(&Status) {
        let least = head_width(g, Status, sys);
        for c in all.iter_mut().filter(|c| c.0 == Status) {
            c.1 = t.status_w.clamp(least, c.1.max(least) + 40.0);
        }
    }
    let sum = sum(&all);
    let mut own = own;
    if fit == Some(Name) && own.is_some_and(|w| w <= r.w - sum) {
        // All names fit, so it takes the free room again, as if it had never been moved.
        own = None;
        t.cols.widths.remove(&Name);
        t.cols_text = t.cols.save();
        super::store(&m.shared, COLUMNS_KEY, &t.cols_text);
    }
    // The name stands still, but it leaves room for something to be scrolled.
    let most = (r.w - 120.0).max(80.0);
    t.name_w = own.unwrap_or((r.w - sum).max(free));
    if !all.is_empty() {
        t.name_w = t.name_w.min(most);
    }
    t.side_most = (t.name_w + sum - r.w).max(0.0).floor();
    let mut x = 0.0;
    t.places_x.clear();
    for (col, w) in all {
        t.places_x.push((col, x, w));
        x += w;
    }
    if let Some(&(_, x, w)) = (t.reveal.take())
        .and_then(|col| t.places_x.iter().find(|c| c.0 == col))
        .filter(|_| t.side_most > 0.0)
    {
        t.side = t.side.max(x + w - (r.w - t.name_w)).min(x);
    }
    t.side = t.side.clamp(0.0, t.side_most);
    t.head = head;
    let mut list = r;
    if t.side_most > 0.0 {
        list.h = (list.h - SIDE_H).max(0.0);
    }
    t.bar = rect(r.x + t.name_w, list.y + list.h, r.w - t.name_w, SIDE_H);
    m.layout.list = list;
    list
}

/// A long value that is common, or a width.
fn sample(col: Col) -> Result<&'static str, f32> {
    Ok(match col {
        Status => t!("Not responding"),
        Cpu | Gpu => "88.8%",
        Mem | Vram => "8888 MB",                             // lang: no
        Disk | Read | Write | Net | Down | Up => "888 MB/s", // lang: no
        Power => "88.8 W",
        Threads => "88,888",
        Handles => "888,888",
        Prio => t!("Above normal"),
        Pid => "888888",
        User => t!("Administrator"),
        Admin => t!("Yes"),
        Since => t!("Dec 28 88:88"),
        Name => return Err(NAME_MIN),
        Publisher => return Err(170.0),
        Path => return Err(260.0),
        Command => return Err(320.0),
    })
}

fn head_width(g: &mut Gfx, col: Col, sys: &SysVals) -> f32 {
    let name = g.text_width(col.name(), HEAD_NAME) + 12.0;
    let total = total(col, sys).map_or(0.0, |v| g.text_width(&v, TOTAL));
    (name.max(total) + 2.0 * PAD).ceil() + 1.0
}

fn standard_width(g: &mut Gfx, col: Col, sys: &SysVals) -> f32 {
    let own = match sample(col) {
        Ok(text) => (g.text_width(text, SMALL) + 2.0 * PAD).ceil() + 1.0,
        Err(w) => w,
    };
    // The longest total and not the one of now: with that every column would move.
    let most = match sample(col) {
        Ok(text) if total(col, sys).is_some() => {
            let about = if col == Power { "~" } else { "" };
            (g.text_width(&format!("{about}{text}"), TOTAL) + 2.0 * PAD).ceil() + 1.0
        }
        _ => 0.0,
    };
    own.max(most).max(head_width(g, col, &SysVals::default()))
}

/// What the whole PC uses, above the name of a column.
fn total(col: Col, sys: &SysVals) -> Option<String> {
    let v = |i: usize| sys.v[i];
    let both = |a, b| Some(v(a)?.saturating_add(v(b)?));
    Some(match col {
        Cpu | Mem | Gpu | Power => monitor::tab_value(col.measure()?, sys)?,
        Disk => fmt::rate(both(S_DISK_R, S_DISK_W)?),
        Read => fmt::rate(v(S_DISK_R)?),
        Write => fmt::rate(v(S_DISK_W)?),
        Net => fmt::rate(both(S_NET_RX, S_NET_TX)?),
        Down => fmt::rate(v(S_NET_RX)?),
        Up => fmt::rate(v(S_NET_TX)?),
        Vram => fmt::bytes(v(S_VRAM)?.saturating_mul(1024)),
        Threads => fmt::count(v(S_THREADS)?),
        Handles => fmt::count(v(S_HANDLES)?),
        _ => return None,
    })
}

fn value_of(col: Col, v: u64) -> String {
    match col {
        // What would be "0.0%" is not worth a digit.
        Cpu | Gpu if v < 5 => "0".into(),
        _ if v == 0 => "0".into(),
        Cpu | Gpu => fmt::pct(v),
        Mem | Vram => fmt::bytes(v.saturating_mul(1024)),
        Power => fmt::watts(v),
        Threads | Handles => fmt::count(v),
        _ => fmt::rate(v),
    }
}

/// How strongly a cell is tinted, 0 to 1: by its share of the PC, or of what is much for a disk, a
/// network or an app. Small shares can be told apart too.
pub fn tint(col: Col, v: u64, sys: &SysVals) -> f32 {
    let whole = match col {
        Cpu | Gpu => 10_000,
        Mem => sys.v[S_MEM_TOTAL].unwrap_or(0),
        Vram => sys.v[S_VRAM_TOTAL].unwrap_or(0),
        Disk | Read | Write => 200 << 20,
        Net | Down | Up => 25 << 20,
        Power => 1500,
        _ => 0,
    };
    if whole == 0 {
        return 0.0;
    }
    let part = (v as f32 / whole as f32).clamp(0.0, 1.0).sqrt();
    // In steps, so that it does not flicker, and from where it can be seen.
    let part = (part * 20.0).round() / 20.0;
    if part < 0.1 {
        0.0
    } else {
        part
    }
}

/// The most of the accent there is in a cell. Text on it has to stay readable.
pub const TINT: f32 = 0.36;

fn prio_text(prio: i32) -> &'static str {
    prio_name(match prio {
        ..=4 => Prio::Low,
        5..=6 => Prio::BelowNormal,
        7..=9 => Prio::Normal,
        10..=12 => Prio::AboveNormal,
        13..=15 => Prio::High,
        _ => return t!("Realtime"),
    })
}

/// Unix seconds of a `ProcKey::start`.
fn unix(start: i64) -> i64 {
    start / 10_000_000 - 11_644_473_600
}

impl State {
    /// The text of a row in a column that is no value.
    pub(super) fn row_text(&self, col: Col, r: &RowVm, row: &Group) -> String {
        let single = match row.procs[..] {
            [i] => Some(i),
            _ => None,
        };
        match col {
            Name => r.name.clone(),
            Status => {
                let mut all = self.status(r);
                all.extend(r.unsigned.then_some(t!("Unsigned")));
                all.join(", ")
            }
            Prio => row.prio.map_or("", prio_text).into(),
            Publisher => r.publisher.clone(),
            Path => r.path.clone(),
            Since if row.since > 0 && row.since < i64::MAX => {
                fmt::axis_time(unix(row.since), 2 * 86_400)
            }
            _ => single.map_or(String::new(), |i| self.proc_text(col, i)),
        }
    }

    /// The same for a process.
    pub(super) fn proc_text(&self, col: Col, i: usize) -> String {
        let p = &self.procs[i];
        let fact = self.facts.get(p.key).filter(|f| f.all);
        match col {
            Name => self.apps.get(&p.app).map_or(String::new(), |a| a.0.clone()),
            Status => {
                let hung = self.windows.get(&p.key.pid).is_some_and(|w| w.hung);
                let slow = self.is_slow(p).then_some(t!("Efficiency"));
                let all = hung.then_some(t!("Not responding")).into_iter().chain(slow);
                all.collect::<Vec<_>>().join(", ")
            }
            Prio => p.more.map_or("", |m| prio_text(m.prio)).into(),
            Pid => p.key.pid.to_string(),
            User => fact.map_or(String::new(), |f| f.user.clone()),
            Admin => match fact.and_then(|f| f.admin) {
                Some(true) => t!("Yes").into(),
                Some(false) => t!("No").into(),
                None => String::new(),
            },
            Command => fact.map_or(String::new(), |f| f.line.clone()),
            Since if p.key.start > 0 => fmt::axis_time(unix(p.key.start), 2 * 86_400),
            _ => String::new(),
        }
    }

    pub(super) fn width_of(&self, col: Col) -> f32 {
        if col == Name {
            return self.name_w;
        }
        let at = self.places_x.iter().find(|c| c.0 == col);
        at.map_or(WIDTHS.0, |c| c.2)
    }

    /// Where a column begins on the screen.
    fn x_of(&self, x: f32) -> f32 {
        self.head.x + self.name_w + x - self.side
    }

    /// The column whose right edge is at this place of the head.
    pub(super) fn edge_at(&self, x: f32, y: f32) -> Option<Col> {
        if !inside(rect(0.0, self.head.y, f32::MAX, self.head.h), x, y) {
            return None;
        }
        let left = self.head.x + self.name_w;
        let near = |at: f32| (x - at).abs() <= 5.0;
        if near(left) {
            return Some(Name);
        }
        let hit = |c: &&(Col, f32, f32)| near(self.x_of(c.1 + c.2)) && x > left;
        self.places_x.iter().find(hit).map(|c| c.0)
    }

    /// Left end and width of what is dragged in the bar below.
    pub(super) fn thumb(&self) -> (f32, f32) {
        let r = self.bar;
        let w = (r.w * r.w / (r.w + self.side_most)).max(32.0).min(r.w);
        let part = self.side / self.side_most.max(1.0);
        (r.x + (r.w - w) * part, w)
    }

    pub(super) fn side_to(&mut self, x: f32) {
        let (_, w) = self.thumb();
        let part = (x - self.bar.x) / (self.bar.w - w).max(1.0);
        self.side = (part.clamp(0.0, 1.0) * self.side_most).round();
    }

    pub fn dragged(&self) -> bool {
        self.drag.is_some()
    }

    /// True when a look at processes has come back.
    pub fn take_facts(&mut self) -> bool {
        self.facts.take()
    }

    /// Whether rows are ordered by what only such a look tells.
    pub fn sorts_facts(&self) -> bool {
        self.sort.col.asks() || self.sort.col == Status
    }

    /// The button for the columns, in the line of the search.
    pub(in super::super) fn draw_choice(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        kit::choice(
            g,
            ui,
            COLUMNS,
            r,
            t!("Columns"),
            t!("Choose the columns"),
            t,
        );
        let Some((col, at)) = self.menu.take() else {
            return;
        };
        self.menu_col = col;
        let mut items: Vec<MenuItem> = (ALL.into_iter().skip(1))
            .filter(|c| c.there())
            .map(|c| MenuItem::new(c.title(), SHOW + c as u32).checked(self.cols.on.contains(&c)))
            .collect();
        items.push(MenuItem::separator());
        if let Some(col) = col {
            items.push(MenuItem::new(tf!("Fit {column}", column = col.name()), FIT));
        }
        items.push(MenuItem::new(t!("Standard columns"), STANDARD));
        items.push(MenuItem::separator());
        let text = t!("Count what an app started as part of it");
        items.push(MenuItem::new(text, GROUP).checked(self.grouped));
        ui.open_menu(Menu {
            owner: col.map_or(COLUMNS, |c| HEAD + c as u32),
            anchor: at.unwrap_or(r),
            items,
        });
    }
}

impl List {
    /// The width of a column in which all is seen that is in view.
    fn widest(&self, g: &mut Gfx, col: Col, r: Rect, sys: &SysVals) -> f32 {
        let mut most = head_width(g, col, sys);
        let t = &self.table;
        for at in visible_rows(self.scroll.y, r.h, &self.tops) {
            let (text, before, font) = match self.lines[at] {
                Line::Row(i) => {
                    let row = &self.rows[i];
                    let Some(group) = t.rows.get(&row.app) else {
                        continue;
                    };
                    let text = match col.is_value() {
                        true => t
                            .value(col, &group.vals, row.app)
                            .map_or(DASH.into(), |v| value_of(col, v)),
                        false => t.row_text(col, row, group),
                    };
                    let count = if group.procs.len() > 1 { 36.0 } else { 0.0 };
                    (text, TWIST + INDENT + count, APP)
                }
                Line::Proc(i, depth) => {
                    let Some(at) = self.procs.lines.get(i).and_then(|p| t.at(p.key)) else {
                        continue;
                    };
                    let app = t.procs[at].app;
                    let text = match col.is_value() {
                        true => t
                            .value(col, &t.vals[at], app)
                            .map_or(DASH.into(), |v| value_of(col, v)),
                        false => t.proc_text(col, at),
                    };
                    (text, TWIST + INDENT + indent(depth), SMALL)
                }
                _ => continue,
            };
            let before = if col == Name { before } else { 0.0 };
            most = most.max(before + (g.text_width(&text, font) + 2.0 * PAD).ceil() + 1.0);
        }
        most
    }
}

/// The names of the columns, above `r`, with the totals of the PC. A click orders the rows.
pub fn draw_head(m: &mut Monitor, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
    let s = &m.list.table;
    if !s.on {
        return;
    }
    let head = s.head;
    let past = m.past();
    let one = |g: &mut Gfx, ui: &mut Ui, col: Col, at: Rect, seen: Rect| {
        if seen.w <= 0.0 {
            return;
        }
        let id = HEAD + col as u32;
        let on = s.sort.col == col;
        if let Some(fill) = kit::lit(ui, id, t) {
            g.rrect(
                rect(at.x + 1.0, at.y + 1.0, at.w - 2.0, at.h - 4.0),
                6.0,
                Some(fill),
                edge(t),
            );
        }
        let right = col.is_number();
        let align = if right { Align::Right } else { Align::Left };
        let pad = if col == Name { 0.0 } else { PAD };
        let total = total(col, &m.sys).filter(|_| !past);
        let line = rect(at.x + pad, at.y + 3.0, at.w - pad - PAD, 20.0);
        if let Some(total) = &total {
            g.text(total, line, TOTAL, t.text, align);
        }
        let ink = if on { t.text } else { t.text_secondary };
        let name = rect(line.x, at.y + 23.0, line.w, 16.0);
        let w = (g.text_width(col.name(), HEAD_NAME).ceil() + 1.0).min(name.w);
        let x = if right { name.x + name.w - w } else { name.x };
        let look = if on { font(12, 700) } else { HEAD_NAME };
        g.text(col.name(), name, look, ink, align);
        let down = s.is_down();
        if on {
            let x = if right { x - 13.0 } else { x + w + 4.0 };
            let y = name.y + if down { 6.0 } else { 5.0 };
            let (a, b) = if down { (y, y + 4.0) } else { (y + 4.0, y) };
            let mark = [(x + 1.0, a), (x + 5.0, b), (x + 9.0, a)];
            g.polyline(&mark, t.text, 1.4);
        }
        let mut value = total.unwrap_or_default();
        if on {
            let order = match (col.high_first(), s.sort.down) {
                (true, true) => t!("highest first"),
                (true, false) => t!("lowest first"),
                (false, true) => t!("from A to Z"),
                (false, false) => t!("from Z to A"),
            };
            let comma = if value.is_empty() { "" } else { ", " };
            value = format!("{value}{comma}{order}");
        }
        ui.add(Widget {
            action: id,
            selected: on,
            value,
            ..Widget::new(
                id,
                Role::Radio,
                seen,
                tf!("Sort by {column}", column = col.title()),
            )
        });
    };
    let name = rect(head.x, head.y, s.name_w, head.h);
    let left = name.x + name.w;
    let end = head.x + head.w;
    one(
        g,
        ui,
        Name,
        name,
        rect(name.x, name.y, name.w - 5.0, name.h),
    );
    let area = rect(left, head.y, end - left, head.h);
    g.push_clip(area);
    for &(col, x, w) in &s.places_x {
        let at = rect(s.x_of(x), head.y, w, head.h);
        let (a, b) = ((at.x + 5.0).max(left + 5.0), (at.x + w - 5.0).min(end));
        one(g, ui, col, at, rect(a, at.y, b - a, at.h));
    }
    g.pop_clip();
    // The edges, which can be dragged.
    let edges = std::iter::once((Name, left)).chain(
        (s.places_x.iter())
            .map(|c| (c.0, s.x_of(c.1 + c.2)))
            .filter(|e| e.1 > left + 10.0 && e.1 <= end + 1.0),
    );
    for (col, x) in edges {
        let id = GRIP + col as u32;
        let dragged = matches!(s.drag, Some(Drag::Edge(c, ..)) if c == col);
        let part = ui.heat(id).min(1.0).max(f32::from(u8::from(dragged)));
        let at = rect(x - 5.0, head.y + 4.0, 10.0, head.h - 8.0);
        // Seen under the pointer, or a grid would stand between the names.
        if part > 0.0 {
            let line = rect(parts::snap(g, x - 1.0), at.y, 2.0, at.h);
            g.rrect(line, 1.0, Some(faded(t.accent, part)), None);
        }
        ui.add(Widget {
            value: format!("{}", s.width_of(col).round()),
            tab: false,
            ..Widget::new(
                id,
                Role::Slider,
                at,
                tf!("Width of {column}", column = col.title()),
            )
        });
    }
    let y = parts::snap(g, r.y - 1.0);
    let part = if high_contrast_theme(t) { 1.0 } else { 0.1 };
    g.line((head.x, y), (end, y), faded(t.text, part), 1.0, false);
    if s.side_most > 0.0 {
        let (x, w) = s.thumb();
        let on = matches!(s.drag, Some(Drag::Side(_)));
        let heat = ui.heat(SIDE).min(1.0).max(f32::from(u8::from(on)));
        let h = 4.0 + 3.0 * heat;
        let at = rect(x, s.bar.y + (s.bar.h - h) / 2.0, w, h);
        let color = if high_contrast_theme(t) {
            t.text
        } else {
            faded(t.text_secondary, 0.5 + 0.5 * heat)
        };
        g.rrect(at, h / 2.0, Some(color), None);
        let part = (s.side / s.side_most * 100.0).round();
        ui.add(Widget {
            value: format!("{part}%"),
            ..Widget::new(SIDE, Role::Text, s.bar, t!("Columns scrolled sideways"))
        });
    }
}

/// What a line has in its cells.
struct Cells<'a> {
    vals: &'a Vals,
    app: u32,
    /// Text of the columns that are no value.
    text: &'a dyn Fn(Col) -> String,
    /// There is nothing to say about it any more.
    ended: bool,
    ink: Color,
}

impl State {
    fn draw_cells(&self, g: &mut Gfx, y: f32, c: &Cells, sys: &SysVals, t: &Theme) {
        let (left, end) = (self.head.x + self.name_w, self.head.x + self.head.w);
        for &(col, x, w) in &self.places_x {
            let at = rect(self.x_of(x), y, w, ROW_H);
            if at.x + at.w <= left || at.x >= end {
                continue;
            }
            let line = rect(at.x + PAD, at.y, at.w - 2.0 * PAD, at.h);
            if !col.is_value() {
                let text = (c.text)(col);
                let ink = match col {
                    Status if text == t!("Not responding") => t.text,
                    _ => t.text_secondary,
                };
                let align = if col.is_number() {
                    Align::Right
                } else {
                    Align::Left
                };
                g.text(&text, line, SMALL, ink, align);
                continue;
            }
            if c.ended {
                continue;
            }
            let Some(v) = self.value(col, c.vals, c.app) else {
                g.text(DASH, line, SMALL, t.text_secondary, Align::Right);
                continue;
            };
            let part = tint(col, v, sys);
            if part > 0.0 && !high_contrast_theme(t) {
                let cell = rect(at.x + 1.0, at.y + 1.0, at.w - 2.0, at.h - 2.0);
                g.rrect(cell, 4.0, Some(faded(t.accent, TINT * part)), None);
            }
            let text = value_of(col, v);
            let ink = if text == "0" { t.text_secondary } else { c.ink };
            g.text(&text, line, SMALL, ink, Align::Right);
        }
    }

    /// The values of a line for a screen reader.
    fn spoken(&self, c: &Cells) -> String {
        let mut out = String::new();
        for &(col, ..) in &self.places_x {
            let text = match col.is_value() {
                _ if c.ended && col != Status => continue,
                true => self
                    .value(col, c.vals, c.app)
                    .map_or(t!("unknown").into(), |v| value_of(col, v)),
                false => (c.text)(col),
            };
            if !text.is_empty() {
                out += &format!(", {} {text}", col.name());
            }
        }
        out
    }

    /// Asks for what is not known of a process in view.
    fn wish(&mut self, i: usize, all: bool) {
        let p = &self.procs[i];
        if all {
            self.facts.want(p.key, true);
        }
        if p.more.is_some_and(|m| m.prio <= 4) {
            self.facts.want(p.key, false);
        }
    }
}

/// The heading of a group.
fn type_text(kind: AppKind, n: usize) -> String {
    let name = match kind {
        AppKind::App => t!("Apps"),
        AppKind::Background => t!("Background processes"),
        AppKind::Windows => t!("Windows processes"),
    };
    format!("{name} ({n})")
}

/// The lines in view, in `r`.
pub fn draw_rows(m: &mut Monitor, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
    let sys = m.sys.clone();
    let now = m.now();
    let s = &mut m.list;
    let lines: Vec<(Line, f32)> = visible_rows(s.scroll.y, r.h, &s.tops)
        .map(|at| (s.lines[at], parts::snap(g, r.y + s.top(at) - s.scroll.y)))
        .collect();
    // What a look at the processes in view would tell.
    let all = s.table.places_x.iter().any(|c| c.0.asks());
    for (line, _) in &lines {
        let of: Vec<usize> = match *line {
            Line::Row(i) => {
                let row = s.table.rows.get(&s.rows[i].app);
                row.map_or(Vec::new(), |g| g.procs.clone())
            }
            Line::Proc(i, _) => {
                let p = s.procs.lines.get(i);
                p.and_then(|p| s.table.at(p.key)).into_iter().collect()
            }
            _ => continue,
        };
        let one = of.len() == 1;
        for i in of {
            s.table.wish(i, all && one);
        }
    }
    if s.table.sort.col.asks() {
        (0..s.table.procs.len()).for_each(|i| s.table.wish(i, true));
    }

    let tb = &s.table;
    let (left, end) = (r.x + tb.name_w, r.x + r.w);
    let status = tb.places_x.iter().any(|c| c.0 == Status);
    let query = s.search.text.trim().to_lowercase();
    let cut = |a: Rect| {
        let top = a.y.max(r.y);
        rect(a.x, top, a.w, ((a.y + a.h).min(r.y + r.h) - top).max(0.0))
    };
    g.push_clip(rect(r.x - parts::BLEED, r.y, r.w + 2.0 * parts::BLEED, r.h));
    s.draw_open_ground(g, r, t);
    // First all grounds and names, then the cells, which are cut off where the name begins.
    let mut cells: Vec<(f32, usize)> = Vec::new();
    for (n, &(line, y)) in lines.iter().enumerate() {
        let all = rect(r.x, y, r.w, ROW_H);
        let seen = cut(parts::row(all));
        if seen.h <= 0.0 {
            continue;
        }
        let mid = y + ROW_H / 2.0;
        let name_end = left - PAD;
        let ground = |g: &mut Gfx, ui: &Ui, id: u32, chosen: bool| {
            let part = match chosen {
                true => 0.1,
                false => 0.05 * ui.heat(id).min(1.0),
            };
            if part > 0.0 {
                let at = rect(all.x - parts::BLEED, y, all.w + parts::BLEED + 3.0, ROW_H);
                g.rrect(at, 6.0, Some(faded(t.text, part)), edge(t));
            }
            if chosen {
                // The same mark as before its name above, beside the buttons.
                let at = rect(all.x - parts::BLEED, y + 5.0, MARK, ROW_H - 10.0);
                g.rrect(at, MARK / 2.0, Some(t.accent), None);
            }
        };
        match line {
            Line::Row(i) => {
                let row = &s.rows[i];
                let id = LIST_ROWS.start + row.app;
                let chosen = s.selected == Some(row.app) && tb.picked.is_none();
                ground(g, ui, id, chosen);
                let none = Group::default();
                let group = tb.rows.get(&row.app).unwrap_or(&none);
                let count = group.procs.len();
                let open = s.open == Some(row.app) && count > 1;
                let ended = tb.live && count == 0;
                // From the left: arrow, icon, name, and what else there is room for.
                let words = if status { Vec::new() } else { tb.status(row) };
                let marked = s.hide
                    && row.kind == crate::apps::AppKind::Windows
                    && (!s.show_windows || !query.is_empty());
                let word = match (row.unsigned && !status, marked) {
                    (true, _) => Some(t!("Unsigned")),
                    (_, true) => Some(group_name(row.kind)),
                    _ => None,
                };
                let number = (count > 1).then(|| format!("({count})"));
                let number_w = number
                    .as_ref()
                    .map_or(0.0, |n| g.text_width(n, SMALL).ceil() + 6.0);
                let x = r.x + TWIST;
                let uses = activity_icons(&row.activity, now);
                let mut end = name_end;
                let icons = activity_width(&uses);
                let need = INDENT + g.text_width(&row.name, APP).ceil() + 1.0 + number_w;
                let marks = marks_width(g, &words) + if words.is_empty() { 0.0 } else { 8.0 };
                let tag = word.map_or(0.0, |w| parts::mark_width(g, w) + 8.0);
                // The name goes first, then marks, then icons.
                if !uses.is_empty() && x + need + marks + tag + icons <= end {
                    draw_activity(g, (end, mid), &uses, t);
                    end -= icons;
                }
                let rest = (x + need + marks + tag).min(end) - marks - tag;
                let least = x + INDENT + 60.0 + number_w;
                let word = word.filter(|_| rest >= least);
                let words_fit = rest + tag >= least;
                let room = match (word.is_some(), words_fit) {
                    (true, _) => rest,
                    (false, true) => (rest + tag).min(x + need),
                    _ => end.min(x + need),
                };
                let app = (row.app, row.path.as_str(), row.name.as_str());
                let at = rect(x, y, (room - x - number_w).max(INDENT), ROW_H);
                let ink = if ended { t.text_secondary } else { t.text };
                let mut x = parts::app(g, ui, at, app, (APP, ink), t);
                if let Some(number) = &number {
                    let at = rect(x + 5.0, y, number_w, ROW_H);
                    g.text(number, at, SMALL, t.text_secondary, Align::Left);
                    x += number_w;
                }
                if !words.is_empty() && words_fit {
                    x = draw_marks(g, (x + 8.0, mid), end, &words, t);
                }
                if let Some(word) = word {
                    x = parts::mark(g, (x + 8.0, mid), word, t);
                }
                let found = tb.found(row.app, &query);
                if let Some(found) = found.as_ref().filter(|_| end - x > 48.0) {
                    let at = rect(x + 10.0, y, end - x - 10.0, ROW_H);
                    g.text(found, at, SMALL, t.text_secondary, Align::Left);
                }

                let text = |c: Col| match ended {
                    true if c == Status => t!("Ended").into(),
                    true => String::new(),
                    false => tb.row_text(c, row, group),
                };
                let of = Cells {
                    vals: &group.vals,
                    app: row.app,
                    text: &text,
                    ended,
                    ink: t.text,
                };
                let mut value = match count {
                    0 => String::new(),
                    1 => t!("1 process").into(),
                    n if open => tf!("{n} processes, open", n = n),
                    n => tf!("{n} processes, closed", n = n),
                };
                value += &tb.spoken(&of);
                value += &super::super::spoken_marks(&Default::default(), &uses);
                for word in words.iter().chain(&word) {
                    value += &format!(", {}", super::super::lower(word));
                }
                if let Some(found) = found {
                    value += &tf!(", with {found}", found = found);
                }
                let twist = TWISTS.start + row.app;
                let turns = count > 1 && TWISTS.contains(&twist);
                ui.add(Widget {
                    // Enter: what a double click does.
                    action: id,
                    value: value.trim_start_matches(", ").into(),
                    selected: chosen,
                    ..Widget::new(id, Role::ListItem, seen, row.name.clone())
                });
                if turns {
                    // The arrow is a button of its own, on top of the row.
                    let at = rect(seen.x, y, r.x + TWIST - seen.x, ROW_H);
                    if let Some(fill) = kit::lit(ui, twist, t) {
                        g.rrect(
                            rect(r.x - 4.0, mid - 10.0, 20.0, 20.0),
                            6.0,
                            Some(fill),
                            None,
                        );
                    }
                    draw_twist(g, (r.x, mid), open, t);
                    let name = match open {
                        true => tf!(
                            "Hide the {count} processes of {app}",
                            count = count,
                            app = row.name
                        ),
                        false => tf!(
                            "Show the {count} processes of {app}",
                            count = count,
                            app = row.name
                        ),
                    };
                    ui.add(Widget {
                        action: twist,
                        tab: false,
                        ..Widget::new(twist, Role::Button, cut(at), name)
                    });
                    set_expanded(ui, open);
                }
                cells.push((y, n));
            }
            Line::Proc(i, depth) => {
                let Some(p) = s.procs.lines.get(i) else {
                    continue;
                };
                let id = LIST_PROCS.start + p.key.pid;
                let chosen = tb.picked == Some(p.key);
                ground(g, ui, id, chosen);
                let at = tb.at(p.key);
                let x = r.x + TWIST + INDENT + indent(depth);
                let word = (!status && tb.unsigned.contains(&p.key)).then_some(t!("Unsigned"));
                let mut words: Vec<&str> = Vec::new();
                if !status {
                    words.extend(p.suspended().then_some(t!("Suspended")));
                    words.extend(p.ended().then_some(t!("Ended")));
                }
                words.extend(word);
                let marks = marks_width(g, &words) + if words.is_empty() { 0.0 } else { 8.0 };
                let room = (name_end - x - marks).max(0.0);
                let w = (g.text_width(&p.name, SMALL).ceil() + 1.0).min(room);
                let ink = if p.ended() { t.text_secondary } else { t.text };
                g.text(&p.name, rect(x, y, w, ROW_H), SMALL, ink, Align::Left);
                let mut x = x + w;
                if !words.is_empty() {
                    x = draw_marks(g, (x + 8.0, mid), name_end, &words, t);
                }
                let title = tb.windows.get(&p.key.pid).map(|w| w.title.as_str());
                let title = title.filter(|title| *title != p.name && !p.ended());
                if let Some(title) = title.filter(|_| name_end - x > 48.0) {
                    let at = rect(x + 8.0, y, name_end - x - 8.0, ROW_H);
                    g.text(title, at, SMALL, t.text_secondary, Align::Left);
                }
                let zero = Vals::default();
                let text = |c: Col| tb.line_text(c, p, at);
                let of = Cells {
                    vals: at.map_or(&zero, |i| &tb.vals[i]),
                    app: p.app,
                    text: &text,
                    ended: p.ended() || at.is_none(),
                    ink: t.text,
                };
                let mut value = tb.spoken(&of);
                if let Some(title) = title {
                    value = format!(", {title}{value}");
                }
                for word in &words {
                    value += &format!(", {}", super::super::lower(word));
                }
                ui.add(Widget {
                    action: if p.ended() { 0 } else { id },
                    enabled: !p.ended(),
                    value: value.trim_start_matches(", ").into(),
                    selected: chosen,
                    ..Widget::new(
                        id,
                        Role::ListItem,
                        seen,
                        format!("{}, ID {}", p.name, p.key.pid), // lang: no
                    )
                });
                cells.push((y, n));
            }
            Line::Head(kind) => {
                let of = |l: &&Line| matches!(l, Line::Row(i) if s.rows[*i].kind == kind);
                let text = type_text(kind, s.lines.iter().filter(of).count());
                let at = rect(r.x + TWIST, y, name_end - r.x - TWIST, ROW_H);
                parts::lines(g, &text, at, TYPE, t.text_secondary);
                let id = super::super::HEAD + kind as u32;
                ui.add(Widget::new(id, Role::Text, seen, text));
            }
            Line::Windows => {
                let (count, _) = s.left_out();
                ground(g, ui, WINDOWS, ui.focus == Some(WINDOWS));
                draw_twist(g, (r.x, mid), s.show_windows, t);
                let (text, font) = match tb.by_type() {
                    true => (type_text(AppKind::Windows, count), TYPE),
                    false => (windows_text(count), APP),
                };
                let at = rect(r.x + TWIST, y, name_end - r.x - TWIST, ROW_H);
                parts::lines(g, &text, at, font, t.text_secondary);
                let vals = tb.sum(s.rows.iter().filter(|r| s.is_left_out(r)).map(|r| r.app));
                let of = Cells {
                    vals: &vals,
                    app: 0,
                    text: &|_| String::new(),
                    ended: false,
                    ink: t.text_secondary,
                };
                let value = tb.spoken(&of);
                ui.add(Widget {
                    action: WINDOWS,
                    value: value.trim_start_matches(", ").into(),
                    ..Widget::new(WINDOWS, Role::Button, seen, text)
                });
                set_expanded(ui, s.show_windows);
                cells.push((y, n));
            }
            Line::Dump => {
                if let Some(status) = &s.procs.dump {
                    let x = r.x + TWIST + INDENT;
                    let from = ui.widgets.len();
                    let at = rect(x, y, end - x - PAD, procs::DUMP_H);
                    procs::draw_dump(g, ui, (DUMP, DUMP_STOP), at, status, t);
                    for widget in &mut ui.widgets[from..] {
                        widget.rect = cut(widget.rect);
                    }
                }
            }
            _ => {}
        }
    }
    g.push_clip(rect(left, r.y, end - left, r.h));
    for (y, n) in cells {
        match lines[n].0 {
            Line::Row(i) => {
                let row = &s.rows[i];
                let none = Group::default();
                let group = tb.rows.get(&row.app).unwrap_or(&none);
                let ended = tb.live && group.procs.is_empty();
                let text = |c: Col| match ended {
                    true if c == Status => t!("Ended").into(),
                    true => String::new(),
                    false => tb.row_text(c, row, group),
                };
                let of = Cells {
                    vals: &group.vals,
                    app: row.app,
                    text: &text,
                    ended,
                    ink: t.text,
                };
                tb.draw_cells(g, y, &of, &sys, t);
            }
            Line::Proc(i, _) => {
                let p = &s.procs.lines[i];
                let at = tb.at(p.key);
                let zero = Vals::default();
                let of = Cells {
                    vals: at.map_or(&zero, |i| &tb.vals[i]),
                    app: p.app,
                    text: &|c| tb.line_text(c, p, at),
                    ended: p.ended() || at.is_none(),
                    ink: t.text,
                };
                tb.draw_cells(g, y, &of, &sys, t);
            }
            _ => {
                let vals = tb.sum(s.rows.iter().filter(|r| s.is_left_out(r)).map(|r| r.app));
                let of = Cells {
                    vals: &vals,
                    app: 0,
                    text: &|_| String::new(),
                    ended: false,
                    ink: t.text_secondary,
                };
                tb.draw_cells(g, y, &of, &sys, t);
            }
        }
    }
    g.pop_clip();
    g.pop_clip();
    facts::ask(m);
}

impl State {
    /// `proc_text` for a line, which can be of a process that has ended.
    pub(super) fn line_text(&self, col: Col, p: &procs::Proc, at: Option<usize>) -> String {
        match (col, at.filter(|_| !p.ended())) {
            (Status, None) => t!("Ended").into(),
            (Pid, None) => p.key.pid.to_string(),
            (_, None) => String::new(),
            (Status, Some(i)) => {
                let all = [
                    p.suspended().then(|| t!("Suspended").to_string()),
                    Some(self.proc_text(Status, i)).filter(|s| !s.is_empty()),
                    (self.unsigned.contains(&p.key)).then(|| t!("Unsigned").to_string()),
                ];
                all.into_iter().flatten().collect::<Vec<_>>().join(", ")
            }
            (_, Some(i)) => self.proc_text(col, i),
        }
    }
}

fn draw_twist(g: &mut Gfx, (x, mid): (f32, f32), open: bool, t: &Theme) {
    let icon = if open {
        "alt_arrow_down"
    } else {
        "alt_arrow_right"
    };
    let at = rect(x, parts::snap(g, mid - 6.0), 12.0, 12.0);
    g.icon(icon, at, t.text_secondary);
}

/// The line above the search: how many processes there are, with their graph, and what can be done
/// with the selected row. Returns what to say about a button under the pointer.
pub fn draw_line(m: &mut Monitor, g: &mut Gfx, ui: &mut Ui, t: &Theme) -> Option<(String, Rect)> {
    // The buttons are for what is selected in this second, and stand above the rows.
    super::super::update(m);
    let r = m.layout.headline;
    let folded = super::folded(m);
    let past = m.past();
    let mut end = r.x + r.w;
    let mut tip = None;
    // At its right end, always at the same place.
    let names = [
        t!("End", "verb"),
        t!("Suspend"),
        t!("Priority"),
        t!("Details"),
    ];
    let mut widths = names.map(|n| kit::button_width(g, n));
    widths[1] = widths[1].max(kit::button_width(g, t!("Resume")));
    let buttons = widths.iter().sum::<f32>() + 3.0 * 6.0;
    if m.view.pinned.is_none() {
        end -= buttons + 12.0;
    }
    if past {
        let w = timebar::return_width(g);
        timebar::draw_return(g, ui, rect(end - w, r.y, w, r.h), t);
        end -= w + 12.0;
    }

    let v = |i: usize| m.sys.v[i].map(fmt::count);
    let many = |n: Option<String>| match n.as_deref() {
        Some("1") => t!("1 process").to_string(),
        Some(n) => tf!("{n} processes", n = n),
        None => t!("Processes").into(),
    };
    let (first, mut more) = if past {
        let (value, when) = m.headline();
        (many(Some(value)), vec![when])
    } else {
        let threads = v(S_THREADS).map(|n| tf!("{n} threads", n = n));
        let handles = v(S_HANDLES).map(|n| tf!("{n} handles", n = n));
        (
            many(v(S_PROCS)),
            threads.into_iter().chain(handles).collect(),
        )
    };
    let said = format!("{first}, {}", more.join(", "));
    let big = font(14, 500);
    let first_w = g.text_width(&first, big).ceil() + 1.0;
    let arrow = 20.0;
    const GRAPH: f32 = 60.0;
    /// For the name of what is selected.
    const WHO: f32 = 96.0;
    if m.view.pinned.is_none() {
        end -= WHO;
    }
    let rest = end - r.x - first_w - arrow;
    let wide = |g: &mut Gfx, more: &[String]| match more.is_empty() {
        true => 0.0,
        false => g.text_width(&more.join(", "), SMALL).ceil() + 11.0,
    };
    // The handles go first when there is no room, then the threads, then the graph.
    let graph = if folded && rest >= GRAPH + 12.0 {
        GRAPH + 12.0
    } else {
        0.0
    };
    while wide(g, &more) + graph > rest && more.pop().is_some() {}
    let more_w = wide(g, &more);
    let all = rect(r.x, r.y + 6.0, first_w + more_w + graph + arrow, 28.0);
    if let Some(fill) = kit::lit(ui, HEADLINE, t) {
        g.rrect(
            rect(all.x - 8.0, all.y, all.w + 10.0, all.h),
            8.0,
            Some(fill),
            edge(t),
        );
    }
    g.text(
        &first,
        rect(r.x, all.y, first_w, all.h),
        big,
        t.text,
        Align::Left,
    );
    let at = rect(r.x + first_w + 10.0, all.y, more_w, all.h);
    g.text(&more.join(", "), at, SMALL, t.text_secondary, Align::Left);
    let mut x = r.x + first_w + more_w;
    if graph > 0.0 {
        let area = rect(x + 12.0, all.y + 4.0, GRAPH, 20.0);
        let pts = m.points();
        if pts.iter().any(|p| p.n > 0) {
            // Around what there is: from zero it would be a flat block.
            let known = || pts.iter().filter(|p| p.n > 0).map(|p| p.avg);
            let (low, high) = (
                known().fold(f64::MAX, f64::min),
                known().fold(0.0, f64::max),
            );
            let floor = (low - (high - low).max(8.0)).max(0.0);
            let lowered: Vec<graph::Pt> = (pts.iter())
                .map(|p| graph::Pt {
                    avg: (p.avg - floor).max(0.0),
                    peak: (p.peak - floor).max(0.0),
                    ..*p
                })
                .collect();
            let top = (high - floor) * 1.2;
            let scale = graph::Scale {
                top,
                mid: None,
                kb: None,
            };
            graph::draw(g, area, &lowered, &scale, Measure::Procs, 1, t);
        }
        x += graph;
    }
    draw_twist(g, (x + 6.0, all.y + 14.0), !folded, t);
    ui.add(Widget {
        action: FOLD,
        value: if folded {
            t!("Show the graph")
        } else {
            t!("Hide the graph")
        }
        .into(),
        ..Widget::new(HEADLINE, Role::Button, all, said)
    });
    set_expanded(ui, !folded);
    if m.view.pinned.is_none() {
        let from = all.x + all.w + 12.0;
        let at = (from, r.x + r.w - buttons, r.y + 6.0);
        tip = m.list.draw_buttons(g, ui, &m.shared, at, &widths, t);
    }
    tip
}

impl List {
    /// The name of the selected line and the buttons for it, which are gray without one. The name
    /// has the room from `from`.
    fn draw_buttons(
        &mut self,
        g: &mut Gfx,
        ui: &mut Ui,
        shared: &Shared,
        (from, x, y): (f32, f32, f32),
        widths: &[f32; 4],
        t: &Theme,
    ) -> Option<(String, Rect)> {
        let on = self.about(shared);
        let nothing = Some(t!("Select a row first").to_string());
        let none = [nothing.clone(), nothing.clone(), nothing.clone(), nothing];
        let (name, why, paused, note) = match &on {
            Some((name, why, paused, note)) => (name.as_str(), why.clone(), *paused, note),
            None => ("", none, false, &None),
        };
        let room = x - 10.0 - from - 9.0;
        if !name.is_empty() && room >= 24.0 {
            let w = (g.text_width(name, APP).ceil() + 1.0).min(room);
            let left = x - 10.0 - w;
            let mark = rect(left - 9.0, y + 6.0, MARK, 16.0);
            g.rrect(mark, MARK / 2.0, Some(t.accent), None);
            g.text(name, rect(left, y, w, 28.0), APP, t.text, Align::Left);
        }
        let names = [
            t!("End", "verb"),
            if paused { t!("Resume") } else { t!("Suspend") },
            t!("Priority"),
            t!("Details"),
        ];
        let ids = [END, SUSPEND, PRIORITY, DETAILS];
        let mut x = x;
        let mut tip = None;
        for (i, (text, why)) in names.into_iter().zip(why).enumerate() {
            let at = rect(x, y, widths[i], 28.0);
            kit::button(g, ui, ids[i], at, text, Look::Plain, why.is_none(), t);
            let note = (note.clone()).filter(|_| [SUSPEND, PRIORITY].contains(&ids[i]));
            let say = why.or(note);
            if let Some(widget) = ui.widgets.last_mut() {
                if !name.is_empty() {
                    widget.name = format!("{text}: {name}");
                }
                widget.value = say.clone().unwrap_or_default();
                if ids[i] == PRIORITY {
                    widget.expanded = Some(false);
                    self.anchor = at;
                }
            }
            if ui.hot == Some(ids[i]) {
                tip = say.map(|say| (say, at));
            }
            x += widths[i] + 6.0;
        }
        tip
    }

    /// What the buttons are for: its name, why each cannot be used, whether it is suspended, and
    /// what to say about those that are for the app alone.
    #[allow(clippy::type_complexity)]
    fn about(
        &self,
        shared: &Shared,
    ) -> Option<(String, [Option<String>; 4], bool, Option<String>)> {
        let tb = &self.table;
        let app = self.selected.filter(|_| tb.live)?;
        let ended = || Some(t!("It has ended").to_string());
        if let Some(key) = tb.picked {
            let p = self.procs.lines.iter().find(|p| p.key == key)?;
            let pause = match p.suspended() {
                true => Verb::ResumeOne(key),
                false => Verb::SuspendOne(key),
            };
            let can = |verb| match p.ended() {
                true => ended(),
                false => why_not(shared, p.app, verb),
            };
            let prio = Some(t!("A priority is for all processes of an app").to_string());
            let why = [can(Verb::KillOne(key)), can(pause), prio, None];
            let name = format!("{}, ID {}", p.name, key.pid); // lang: no
            return Some((name, why, p.suspended(), None));
        }
        let row = self.rows.iter().find(|r| r.app == app)?;
        let group = tb.rows.get(&app);
        let pause = match row.state.paused {
            true => Verb::Resume,
            false => Verb::Suspend,
        };
        let set = Verb::Priority(Some(Prio::Normal));
        let end = match group {
            Some(_) => why_not(shared, app, Verb::EndRow),
            None => ended(),
        };
        let prio = why_not(shared, app, set).filter(|_| row.state.prio.is_none());
        let why = [end, why_not(shared, app, pause), prio, None];
        let others = group.is_some_and(|g| g.others > 0);
        let note = others.then(|| tf!("Only {name}, not what it started", name = row.name));
        Some((row.name.clone(), why, row.state.paused, note))
    }
}
