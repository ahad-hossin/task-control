//! Badges of events above the graph. E8.
//!
//! A part of the Monitor screen: how the parts work together is in `monitor.rs`. Widget IDs and
//! actions from `monitor::BADGE_IDS`.
//!
//! The marks are asked for once for a view, a width and a state of the events. Between answers
//! they only move with the graph, and a move of the mouse does not come here at all.

use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_LEFT, VK_RIGHT};

use std::sync::atomic::Ordering::Relaxed;

use crate::events::store::{self, Filter};
use crate::events::{Mark, Stored};
use crate::recorder::{lock, Reply};
use crate::ui::events::{sign, subject};
use crate::ui::fmt;
use crate::ui::gfx::{Align, Gfx, Rect};
use crate::ui::graph::plot_rect;
use crate::ui::kit::{faded, font, rect};
use crate::ui::monitor::{Monitor, Part, View, BADGE_IDS};
use crate::ui::screens::{Cmd, Page, Panel};
use crate::ui::theme::Theme;
use crate::ui::timebar::Range;
use crate::ui::widgets::{Event, Menu, MenuItem, Role, Ui, Widget};

/// Actions of the menu of a badge: its events, and the page with all.
const PICK: u32 = BADGE_IDS.start + 1;
const ALL: u32 = BADGE_IDS.start + 0x20;
/// A badge has this plus the ID of its newest event, as far as there are numbers.
const BADGES: u32 = BADGE_IDS.start + 0x100;

/// Badges closer than this become one. It is also the width of a bucket in the database.
const NEAR: f32 = 26.0;
const WIDE: f32 = 24.0;
/// Most events a menu names.
const NAMED: usize = 10;
/// How far a live view is asked ahead: an event can be newer than the newest row.
const AHEAD: i64 = 60;
const DAY: i64 = 86_400;

/// Range, buckets and `events_gen`.
type Key = (Range, u32, u32);

#[derive(Default)]
pub struct State {
    /// In time order.
    marks: Vec<Mark>,
    /// What `marks` are the answer to, and what is on its way.
    have: Option<Key>,
    asked: Option<(u64, Key)>,
    /// Those of the last frame, from left to right.
    seen: Vec<Badge>,
    /// Request for the events of a badge, for the menu.
    named: Option<(u64, Badge)>,
    /// Events in the menu.
    picks: Vec<i64>,
    /// Gets the focus in the next frame.
    grab: Option<u32>,
}

/// One or more marks at one place. `mark` is the newest, with the events of all.
#[derive(Clone, PartialEq, Debug)]
struct Badge {
    id: u32,
    mark: Mark,
    rect: Rect,
}

/// `m.view` has changed from `old`.
pub fn view_changed(_m: &mut Monitor, _old: &View) {} // `draw` looks for itself

/// Asks for the marks if those there are do not fit what is shown.
fn load(m: &mut Monitor, wide: f32) {
    let gen = m.shared.events_gen.load(Relaxed);
    let buckets = (wide / NEAR).max(1.0) as u32;
    let key = (m.view.range, buckets, gen);
    if m.badges.asked.is_some() || m.badges.have == Some(key) {
        return;
    }
    let (from, mut to) = m.visible();
    let mut parts = buckets;
    if let Range::Live(_) = key.0 {
        let secs = to.saturating_sub(from).max(1);
        parts += (AHEAD * i64::from(buckets) / secs) as u32 + 1;
        to = to.saturating_add(secs * i64::from(parts - buckets) / i64::from(buckets));
    }
    let job = Box::new(move |db: &mut crate::db::Db| {
        store::marks(db.conn(), from, to, parts).map(Reply::Marks)
    });
    m.badges.asked = m.ask_db(Part::Badges, job).map(|id| (id, key));
}

/// Joins what is too close, from the newest on, so that they stay together while the graph moves.
/// `x` is where a time is. Gives them from left to right.
fn join(marks: &[Mark], x: impl Fn(i64) -> f32) -> Vec<(f32, Mark)> {
    let mut out: Vec<(f32, Mark)> = Vec::new();
    for m in marks.iter().rev() {
        let at = x(m.t);
        match out.last_mut() {
            Some((right, all)) if *right - at < NEAR => all.n = all.n.saturating_add(m.n),
            _ => out.push((at, m.clone())),
        }
    }
    out.reverse();
    out
}

/// `t` as short as the visible `span` of seconds allows.
fn time_text(t: i64, span: i64) -> String {
    if span > 366 * DAY {
        fmt::axis_time(t, span)
    } else {
        fmt::axis_time(t, span.clamp(601, 30 * DAY))
    }
}

fn span(m: &Monitor) -> i64 {
    let (from, to) = m.visible();
    to.saturating_sub(from)
}

/// True when the screen must be redrawn. For a `Key`, also that nobody else shall use it.
pub fn on_event(m: &mut Monitor, ev: &Event) -> bool {
    match *ev {
        Event::Action(ALL) => m.commands.push(Cmd::Go(Page::Events)),
        Event::Action(a @ PICK..ALL) => {
            let Some(&id) = m.badges.picks.get((a - PICK) as usize) else {
                return false;
            };
            m.commands.push(Cmd::Open(Panel::Event(id)));
        }
        Event::Action(a) => {
            let Some(badge) = m.badges.seen.iter().find(|b| b.id == a).cloned() else {
                return false;
            };
            let (t, id) = (badge.mark.t, badge.mark.id);
            if badge.mark.n == 1 {
                m.commands.push(Cmd::Open(Panel::Event(id)));
                return true;
            }
            // Starts and sleep are between them, which `marks` does not count.
            let limit = 4 * NAMED as u32;
            let job = Box::new(move |db: &mut crate::db::Db| {
                let before = Some((t, id.saturating_add(1)));
                store::page(db.conn(), &Filter::default(), before, limit).map(Reply::Events)
            });
            m.badges.named = m.ask_db(Part::Badges, job).map(|id| (id, badge));
        }
        // The user has gone on, maybe to another page: no menu.
        Event::Focus(id) => {
            m.badges.named.take_if(|n| Some(n.1.id) != id);
            return false;
        }
        // Tab stops at one badge only; from there it goes on with the arrows.
        Event::Key { vk, .. } => {
            let seen = &m.badges.seen;
            let Some(at) = seen.iter().position(|b| Some(b.id) == m.focus) else {
                return false;
            };
            let to = match VIRTUAL_KEY(vk) {
                VK_LEFT => at.saturating_sub(1),
                VK_RIGHT => (at + 1).min(seen.len() - 1),
                _ => return false,
            };
            m.badges.grab = Some(seen[to].id);
        }
        _ => return false,
    }
    true
}

/// The answer to a request of this file. True when the screen must be redrawn.
pub fn on_reply(m: &mut Monitor, id: u64, reply: Reply) -> bool {
    if let Some((_, key)) = m.badges.asked.take_if(|a| a.0 == id) {
        let Reply::Marks(marks) = reply else {
            // Unknown. The next frame asks again; this must not cause one.
            m.badges.marks.clear();
            m.badges.have = None;
            return false;
        };
        m.badges.marks = marks;
        m.badges.have = Some(key);
        return true;
    }
    let Some((_, badge)) = m.badges.named.take_if(|n| n.0 == id) else {
        return false;
    };
    let Reply::Events(mut all) = reply else {
        return false;
    };
    all.retain(|s| !s.ev.kind.quiet());
    all.truncate(NAMED.min(badge.mark.n as usize));
    m.badges.picks = all.iter().map(|s| s.id).collect();
    let menu = menu(m, &badge, &all);
    m.commands.push(Cmd::Menu(menu));
    true
}

fn menu(m: &Monitor, badge: &Badge, all: &[Stored]) -> Menu {
    let (names, span) = (lock(&m.shared.apps), span(m));
    let item = |(s, action): (&Stored, u32)| {
        let (time, title) = (time_text(s.ev.t, span), s.ev.kind.title());
        let text = match subject(&names, s).name {
            name if name.is_empty() => format!("{time}  {title}"),
            name => format!("{time}  {title}: {name}"),
        };
        MenuItem::new(text, action).icon(s.ev.kind.icon())
    };
    let mut items: Vec<_> = all.iter().zip(PICK..).map(item).collect();
    let more = badge.mark.n as usize - all.len();
    if more > 0 {
        items.push(MenuItem::note(format!("And {more} more")));
    }
    items.push(MenuItem::separator());
    items.push(MenuItem::new("All events", ALL));
    // Where it is by now.
    let now = m.badges.seen.iter().find(|b| b.id == badge.id);
    Menu {
        owner: badge.id,
        anchor: now.unwrap_or(badge).rect,
        items,
    }
}

/// Whether the row has a place on the screen. Always, so that the graph does not jump when the
/// first event comes.
pub fn shown(_m: &Monitor) -> bool {
    true
}

/// Draws into `Layout::badges`, after the graph and not in the per-core view.
pub fn draw(m: &mut Monitor, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
    let plot = plot_rect(m.layout.graph);
    load(m, plot.w);
    if let Some(id) = m.badges.grab.take() {
        ui.focus = Some(id);
    }
    // Times and places are those of the graph, which may still wait for its points.
    let on = |mark: &Mark| (plot.x..=plot.x + plot.w).contains(&m.x_at(mark.t));
    let first = m.badges.marks.partition_point(|k| m.x_at(k.t) < plot.x);
    let marks = &m.badges.marks[first..];
    let marks = &marks[..marks.partition_point(on)];
    let span = span(m);
    let mut seen: Vec<Badge> = Vec::new();
    for (x, mark) in join(marks, |t| m.x_at(t)) {
        let mut id = BADGES + mark.id.rem_euclid(i64::from(BADGE_IDS.end - BADGES)) as u32;
        while seen.iter().any(|b| b.id == id) {
            id = if id + 1 < BADGE_IDS.end { id + 1 } else { BADGES };
        }
        let rect = rect(x - WIDE / 2.0, r.y, WIDE, r.h);
        seen.push(Badge { id, mark, rect });
    }
    // The one place where Tab stops.
    let stop = seen.iter().find(|b| Some(b.id) == ui.focus);
    let stop = stop.or(seen.last()).map(|b| b.id);
    for b in &seen {
        let (n, mid) = (b.mark.n, b.rect.x + WIDE / 2.0);
        // On whole pixels, or it would be wide and pale.
        let x = ((mid * g.scale()).floor() + 0.5) / g.scale();
        let color = faded(t.event_badge, 0.6);
        let (top, bottom) = (r.y + r.h, plot.y + plot.h);
        g.line((x, top), (x, bottom), color, 1.0, false);
        let what = if n == 1 {
            sign(g, b.mark.kind, b.rect, t);
            b.mark.kind.title().to_string()
        } else {
            let text = match n {
                100.. => "99+".into(),
                n => n.to_string(),
            };
            g.rrect(b.rect, 5.0, Some(t.event_badge), None);
            let font = font(if n < 100 { 12 } else { 11 }, 700);
            g.text(&text, b.rect, font, t.on_badge, Align::Center);
            format!("{n} events")
        };
        if ui.hot == Some(b.id) {
            g.rrect(b.rect, 5.0, None, Some((t.text, 1.0)));
        }
        ui.add(Widget {
            action: b.id,
            expanded: (n > 1).then_some(false),
            tab: stop == Some(b.id),
            ..Widget::new(
                b.id,
                Role::Button,
                b.rect,
                format!("{what}, {}", time_text(b.mark.t, span)),
            )
        });
    }
    m.badges.seen = seen;
}
