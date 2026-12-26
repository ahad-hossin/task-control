//! Side panel with energy and cost of the last 31 days. P5.
//!
//! Widget IDs and actions from `0x9000_0000`, requests with owner 9: see `screens.rs`.
//!
//! One question gives everything. It takes about 0.1 s, so it runs on the thread of the database.

use std::mem::take;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::model::{S_E_CPU, S_E_GPU};
use crate::recorder::{lock, DbJob, Reply, Shared, DEV_GPU};
use crate::reg::{self, Root};
use crate::sensors::split::{self, Costs};
use crate::ui::fmt;
use crate::ui::gfx::{Align, Font, Gfx, Rect};
use crate::ui::kit::{self, card, font, heading, mix, rect, AppLine, Look};
use crate::ui::screens::{self, Cmd, Panel, Screen, Title, TitleIcon};
use crate::ui::theme::Theme;
use crate::ui::widgets::{Event, Role, Ui, Widget};

const IDS: u32 = 0x9000_0000;
const SET_PRICE: u32 = IDS + 1;
const NOTE: u32 = IDS + 2;
const ABOUT: u32 = IDS + 5;
const DAYS_HEAD: u32 = IDS + 6;
const APPS_HEAD: u32 = IDS + 7;
const TILE: u32 = IDS + 0x10;
const DAY_BAR: u32 = IDS + 0x100;
const REST: u32 = IDS + 0x200;
const OTHERS: u32 = IDS + 0x201;
const APP: u32 = IDS + 0x100_0000;

/// Local days that the question covers, with today.
const DAYS: usize = 31;
/// Apps with a row of their own.
const TOP: usize = 20;
/// Seconds until the question is asked again: after an answer, and after a failure.
const AGAIN: u32 = 300;
const RETRY: u32 = 5;

/// Reads `split::costs`. For `ask_db`.
pub fn job(from: i64, to: i64) -> DbJob {
    Box::new(move |db| Ok(Reply::Costs(split::costs(db.conn(), from, to)?)))
}

/// Unix seconds.
pub fn unix_now() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |d| d.as_secs() as i64)
}

/// Start of the local day that is `n` days before the one that starts at `day`.
fn days_before(day: i64, n: usize) -> i64 {
    // From noon a clock change does not lead into another day.
    let noon = day + 12 * 3600 - n as i64 * 86_400;
    fmt::day_start(noon).unwrap_or(noon)
}

/// 0.1 J in words.
pub fn kwh(dj: u64) -> String {
    let v = split::price(dj, 1.0);
    match v {
        _ if dj == 0 => "0 kWh".into(),
        ..0.01 => "< 0.01 kWh".into(),
        ..9.995 => format!("{v:.2} kWh"),
        ..99.95 => format!("{v:.1} kWh"),
        _ => format!("{v:.0} kWh"),
    }
}

/// The user's price per kWh, and the sign of the currency.
#[derive(Clone, PartialEq, Debug)]
struct Price {
    per_kwh: f64,
    sign: String,
}

/// A decimal number with a point or a comma. `None` also for what is no price.
fn parse_price(text: &str) -> Option<f64> {
    let v: f64 = text.trim().replace(',', ".").parse().ok()?;
    (v.is_finite() && v >= 0.0).then_some(v)
}

impl Price {
    fn read(shared: &Shared) -> Option<Price> {
        let settings = lock(&shared.settings);
        let per_kwh = parse_price(settings.get("price_kwh")?)?;
        let sign = settings.get("currency").filter(|s| !s.trim().is_empty());
        let sign = sign.map(|s| s.trim().to_string()).or_else(|| {
            let key = "Control Panel\\International";
            reg::text(Root::User, key, "sCurrency").ok().flatten()
        });
        let sign = sign.unwrap_or_default();
        Some(Price { per_kwh, sign })
    }

    fn money(&self, v: f64) -> String {
        // `CHF 1.20`, but `$1.20`.
        let word = self.sign.ends_with(char::is_alphabetic);
        let gap = if word { " " } else { "" };
        match v {
            _ if v > 0.0 && v < 0.01 => format!("< {}{gap}0.01", self.sign),
            _ => format!("{}{gap}{v:.2}", self.sign),
        }
    }

    fn of(&self, dj: u64) -> String {
        self.money(split::price(dj, self.per_kwh))
    }
}

/// With the sign for an estimate, which "less than" does without.
fn about(text: String) -> String {
    if text.starts_with('<') {
        text
    } else {
        format!("~{text}")
    }
}

/// Energy of the four periods. `None`: nothing was recorded.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Sums([Option<u64>; 4]);

const PERIODS: [&str; 4] = ["Today", "Yesterday", "This month", "Last 31 days"];

/// `days` as in `Costs`; the others are the starts of those days.
fn sums(days: &[(i64, u64)], today: i64, yesterday: i64, month: i64) -> Sums {
    let since = |from: i64, to: i64| {
        let mut known = days.iter().filter(|d| (from..to).contains(&d.0)).peekable();
        known.peek()?;
        Some(known.map(|d| d.1).sum())
    };
    Sums([
        since(today, i64::MAX),
        since(yesterday, today),
        since(month, i64::MAX),
        since(i64::MIN, i64::MAX),
    ])
}

/// What the answer says, ready to be drawn.
#[derive(Default)]
struct Known {
    sums: [Option<u64>; 4],
    /// Start of every day in the range, and its energy if it was recorded.
    days: Vec<(i64, Option<u64>)>,
    /// ID, name, path and energy.
    apps: Vec<(u32, String, String, u64)>,
    /// How many more there are, and their energy.
    others: (usize, u64),
    rest: u64,
    /// Hours that were recorded and that there were, if some are missing.
    hours: Option<(i64, i64)>,
}

fn known(shared: &Shared, costs: &Costs, from: i64, now: i64) -> Known {
    let today = fmt::day_start(now).unwrap_or(now);
    let first = fmt::axis_time(now, i64::MAX); // `2026-12-26`
    let first = first.get(..8).map(|m| format!("{m}01 00:00"));
    let month = first.and_then(|d| fmt::parse_local(&d)).unwrap_or(today);
    let days = (0..DAYS).rev().map(|n| {
        let day = days_before(today, n);
        let of = costs.days.iter().find(|d| d.0 == day);
        (day, of.map(|d| d.1))
    });
    let names = lock(&shared.apps);
    let apps = costs.apps.iter().take(TOP).map(|&(id, dj)| {
        let (name, path) = names.meta(id).map_or_else(
            || ("Unknown app".into(), String::new()),
            |a| (a.name.clone(), a.path.clone()),
        );
        (id, name, path, dj)
    });
    let sum = |apps: &[(u32, u64)]| apps.iter().map(|a| a.1).sum::<u64>();
    let more = &costs.apps[costs.apps.len().min(TOP)..];
    let hours = (i64::from(costs.secs) / 3600, (now - from) / 3600);
    Known {
        sums: sums(&costs.days, today, days_before(today, 1), month).0,
        days: days.collect(),
        apps: apps.collect(),
        others: (more.len(), sum(more)),
        rest: costs.total.saturating_sub(sum(&costs.apps)),
        hours: Some(hours).filter(|h| h.0 < h.1),
    }
}

enum Got {
    /// The first answer is on its way.
    Nothing,
    Failed,
    /// No second with a known use of the CPU.
    Empty,
    Known(Known),
}

struct Cost {
    shared: Arc<Shared>,
    got: Got,
    /// Request ID, and the range.
    asked: Option<(u64, i64, i64)>,
    /// Ticks until the next question.
    wait: u32,
    /// There is a place to enter a price.
    settings: bool,
    height: f32,
    out: Vec<Cmd>,
}

pub fn open(shared: &Arc<Shared>) -> Option<Box<dyn Screen>> {
    Some(Box::new(Cost::new(shared)))
}

impl Cost {
    fn new(shared: &Arc<Shared>) -> Cost {
        let mut c = Cost {
            shared: shared.clone(),
            got: Got::Nothing,
            asked: None,
            wait: 0,
            settings: screens::panel(&Panel::Settings, shared).is_some(),
            height: 0.0,
            out: Vec::new(),
        };
        c.ask();
        c
    }

    fn ask(&mut self) {
        let now = unix_now();
        let from = days_before(fmt::day_start(now).unwrap_or(now), DAYS - 1);
        let id = self.shared.ask_db(Panel::Cost.owner(), job(from, now));
        self.asked = id.map(|id| (id, from, now));
        self.wait = AGAIN;
        if id.is_none() {
            self.failed();
        }
    }

    /// What is known stays on the screen.
    fn failed(&mut self) {
        self.wait = RETRY;
        if !matches!(self.got, Got::Known(_)) {
            self.got = Got::Failed;
        }
    }

    /// Watts of a graphics card that nobody tells: they are missing in every sum.
    fn without_gpu(&self) -> bool {
        without_gpu(&self.shared)
    }
}

/// There is a graphics card whose watts are not known, while those of the CPU are.
pub fn without_gpu(shared: &Shared) -> bool {
    let live = lock(&shared.live);
    let card = live.details.devices.iter().any(|d| d.kind == DEV_GPU);
    let newest = live.ring.back().map(|r| &r.sys.v);
    card && newest.is_some_and(|v| v[S_E_CPU].is_some() && v[S_E_GPU].is_none())
}

const SMALL: Font = font(12, 400);
const GAP: f32 = 8.0;
const ROW: f32 = 36.0;
const BARS: f32 = 84.0;

const ESTIMATE: &str = "The CPU and NVIDIA graphics cards are measured. Memory, disks, motherboard, \
fans and the loss of the power supply are an estimate, and so is the share of each app. The monitor \
and other devices are not included.";
const REST_NAME: &str = "Idle and system";

impl Screen for Cost {
    fn title(&self) -> Title {
        Title {
            icon: TitleIcon::Icon("dollar_minimalistic"),
            text: "Energy and cost (estimate)".into(),
        }
    }

    fn height(&self) -> f32 {
        self.height
    }

    fn commands(&mut self) -> Vec<Cmd> {
        take(&mut self.out)
    }

    fn on_event(&mut self, ev: &Event) -> bool {
        match ev {
            Event::Tick if self.asked.is_none() => {
                self.wait = self.wait.saturating_sub(1);
                if self.wait == 0 {
                    self.ask();
                }
                false
            }
            Event::Action(SET_PRICE) => {
                self.out.push(Cmd::Open(Panel::Settings));
                true
            }
            _ => false,
        }
    }

    fn on_reply(&mut self, id: u64, reply: Reply) -> bool {
        let Some((_, from, now)) = self.asked.filter(|a| a.0 == id) else {
            return false;
        };
        self.asked = None;
        match reply {
            Reply::Costs(c) if c.secs == 0 => self.got = Got::Empty,
            Reply::Costs(c) => self.got = Got::Known(known(&self.shared, &c, from, now)),
            _ => self.failed(),
        }
        true
    }

    fn draw(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        let price = Price::read(&self.shared);
        let mut y = r.y + 16.0;
        let text = match &self.got {
            Got::Nothing => "Reading the history\u{2026}",
            Got::Failed => "The history cannot be read now. Trying again.",
            Got::Empty => {
                "Not measured: there is no record of the watts of the CPU in the last 31 days."
            }
            Got::Known(_) => "",
        };
        if !text.is_empty() {
            y += note(g, ui, NOTE, (r.x, y), r.w, text, t);
        }
        if let Got::Known(k) = &self.got {
            y = tiles(k, price.as_ref(), g, ui, rect(r.x, y, r.w, 72.0), t) + 12.0;
            if price.is_none() {
                let text = "Without an electricity price, only kWh are shown.";
                if self.settings {
                    let label = "Set price";
                    let w = kit::button_width(g, label);
                    let at = rect(r.x + r.w - w, y, w, 28.0);
                    let left = r.w - w - GAP;
                    let line = rect(r.x, y, left, 28.0);
                    g.text(text, line, SMALL, t.text_secondary, Align::Left);
                    ui.add(Widget::new(NOTE, Role::Text, line, text));
                    kit::button(g, ui, SET_PRICE, at, label, Look::Plain, true, t);
                    y += 36.0;
                } else {
                    y += note(g, ui, NOTE, (r.x, y), r.w, text, t);
                }
            }
            if let Some((have, all)) = k.hours {
                let text = format!("Recorded {have} of {all} hours. The rest is not counted.");
                y += note(g, ui, NOTE + 1, (r.x, y), r.w, &text, t);
            }
            if self.without_gpu() {
                let text = "Without the graphics card: its watts are not known.";
                y += note(g, ui, NOTE + 2, (r.x, y), r.w, text, t);
            }
            y = days(k, price.as_ref(), g, ui, (r.x, y + 4.0), r.w, t) + 16.0;
            y = apps(k, price.as_ref(), g, ui, (r.x, y), r.w, t) + 12.0;
            y += note(g, ui, ABOUT, (r.x, y), r.w, ESTIMATE, t);
        }
        self.height = y + 8.0 - r.y;
    }
}

/// A gray text of any length. Returns how much room it takes.
fn note(
    g: &mut Gfx,
    ui: &mut Ui,
    id: u32,
    (x, y): (f32, f32),
    w: f32,
    text: &str,
    t: &Theme,
) -> f32 {
    let h = g.paragraph(text, (x, y), w, SMALL, Some(t.text_secondary));
    ui.add(Widget::new(id, Role::Text, rect(x, y, w, h), text));
    h + GAP
}

/// Money and energy, or only energy where there is no price.
fn both(dj: u64, price: Option<&Price>) -> (Option<String>, String) {
    (price.map(|p| about(p.of(dj))), about(kwh(dj)))
}

/// The same in one line, for a screen reader.
fn spoken(dj: u64, price: Option<&Price>) -> String {
    let (money, energy) = both(dj, price);
    money.map_or(energy.clone(), |m| format!("{energy}, {m}"))
}

/// Draws the four periods and returns where they end.
fn tiles(k: &Known, price: Option<&Price>, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
    let w = (r.w - 3.0 * GAP) / 4.0;
    let h = if price.is_some() { r.h } else { r.h - 16.0 };
    for (i, (name, dj)) in PERIODS.iter().zip(k.sums).enumerate() {
        let at = rect(r.x + i as f32 * (w + GAP), r.y, w, h);
        card(g, at, t);
        let line = |y: f32, h: f32| rect(at.x + 4.0, at.y + y, at.w - 8.0, h);
        g.text(
            name,
            line(8.0, 16.0),
            SMALL,
            t.text_secondary,
            Align::Center,
        );
        let (first, second) = match dj.map(|dj| both(dj, price)) {
            Some((Some(money), energy)) => (money, energy),
            Some((None, energy)) => (energy, String::new()),
            None => ("\u{2013}".into(), String::new()),
        };
        g.text(
            &first,
            line(26.0, 20.0),
            font(15, 700),
            t.text,
            Align::Center,
        );
        g.text(
            &second,
            line(47.0, 16.0),
            SMALL,
            t.text_secondary,
            Align::Center,
        );
        let value = dj.map_or("not recorded".into(), |dj| spoken(dj, price));
        ui.add(Widget {
            value,
            ..Widget::new(TILE + i as u32, Role::Text, at, *name)
        });
    }
    r.y + h
}

/// `Dec 26`
fn day_name(t: i64) -> String {
    fmt::axis_time(t, 60 * 86_400)
}

/// Draws a bar per day and returns where they end.
fn days(
    k: &Known,
    price: Option<&Price>,
    g: &mut Gfx,
    ui: &mut Ui,
    (x, y): (f32, f32),
    w: f32,
    t: &Theme,
) -> f32 {
    let all = rect(x, y, w, 12.0 + 20.0 + 8.0 + BARS + 4.0 + 16.0 + 8.0);
    card(g, all, t);
    let head = rect(x + 16.0, y + 12.0, 110.0, 20.0);
    heading(g, ui, DAYS_HEAD, head, "Per day", t);
    let plot = rect(x + 16.0, y + 40.0, w - 32.0, BARS);
    let base = plot.y + plot.h;
    let most = k.days.iter().filter_map(|d| d.1).max().unwrap_or(0).max(1);
    let step = plot.w / k.days.len().max(1) as f32;
    let mut said = format!("Most: {}", spoken(most, price));
    for (i, &(day, dj)) in k.days.iter().enumerate() {
        let id = DAY_BAR + i as u32;
        let at = rect(plot.x + i as f32 * step, plot.y, step, plot.h);
        let value = dj.map_or("not recorded".into(), |dj| spoken(dj, price));
        let hot = ui.hot == Some(id);
        if let Some(dj) = dj {
            let h = (dj as f64 / most as f64) as f32 * plot.h;
            let h = h.max(2.0);
            let bar = rect(at.x + 1.5, base - h, step - 3.0, h);
            let color = if hot {
                mix(t.accent, t.text, 0.35)
            } else {
                t.accent
            };
            g.rrect(bar, 2.0, Some(color), None);
        } else {
            let (a, b) = (at.x + 1.5, at.x + step - 1.5);
            g.line(
                (a, base - 0.5),
                (b, base - 0.5),
                t.text_secondary,
                1.0,
                true,
            );
        }
        if hot {
            said = format!("{}: {value}", day_name(day));
        }
        ui.add(Widget {
            value,
            ..Widget::new(id, Role::Image, at, day_name(day))
        });
    }
    let line = rect(head.x + head.w, head.y, plot.w - head.w, head.h);
    g.text(&said, line, SMALL, t.text, Align::Right);
    let labels = rect(plot.x, base + 4.0, plot.w, 16.0);
    if let (Some(first), Some(last)) = (k.days.first(), k.days.last()) {
        for (day, align) in [(first.0, Align::Left), (last.0, Align::Right)] {
            g.text(&day_name(day), labels, SMALL, t.text_secondary, align);
        }
    }
    all.y + all.h
}

/// Draws a row for each app and returns where they end.
fn apps(
    k: &Known,
    price: Option<&Price>,
    g: &mut Gfx,
    ui: &mut Ui,
    (x, y): (f32, f32),
    w: f32,
    t: &Theme,
) -> f32 {
    let rows = 1 + k.apps.len() + usize::from(k.others.0 > 0);
    let all = rect(x, y, w, 12.0 + 20.0 + 4.0 + rows as f32 * ROW + 8.0);
    card(g, all, t);
    let head = rect(x + 16.0, y + 12.0, w - 32.0, 20.0);
    heading(g, ui, APPS_HEAD, head, "Apps, last 31 days", t);
    let mut y = head.y + head.h + 4.0;
    let mut row = |g: &mut Gfx, ui: &mut Ui, id: u32, app: Option<(u32, &str)>, name: &str, dj| {
        let r = rect(x + 16.0, y, w - 32.0, ROW);
        y += ROW;
        let (money, energy) = both(dj, price);
        let money_w = if money.is_some() { 84.0 } else { 0.0 };
        let right = rect(r.x + r.w - 84.0, r.y, 84.0, ROW);
        let left = rect(right.x - money_w, r.y, 84.0, ROW);
        if let Some(money) = money {
            g.text(&energy, left, SMALL, t.text_secondary, Align::Right);
            g.text(&money, right, font(13, 500), t.text, Align::Right);
        } else {
            g.text(&energy, right, font(13, 500), t.text, Align::Right);
        }
        let room = rect(r.x, r.y, left.x - r.x - GAP, ROW);
        if let Some((app, path)) = app {
            let line = AppLine {
                app,
                name,
                path,
                ..AppLine::default()
            };
            kit::app_name(g, ui, room, &line, t);
        } else {
            let icon = if id == REST { "monitor" } else { "widget_2" };
            let at = rect(r.x, r.y + ROW / 2.0 - 8.0, 16.0, 16.0);
            g.icon(icon, at, t.text_secondary);
            let at = rect(r.x + 24.0, r.y, room.w - 24.0, ROW);
            g.text(name, at, font(14, 500), t.text, Align::Left);
        }
        ui.add(Widget {
            value: spoken(dj, price),
            ..Widget::new(id, Role::Text, r, name)
        });
    };
    row(g, ui, REST, None, REST_NAME, k.rest);
    for (id, name, path, dj) in &k.apps {
        row(g, ui, APP + id, Some((*id, path)), name, *dj);
    }
    if k.others.0 > 0 {
        let name = match k.others.0 {
            1 => "1 other app".into(),
            n => format!("{n} other apps"),
        };
        row(g, ui, OTHERS, None, &name, k.others.1);
    }
    all.y + all.h
}
