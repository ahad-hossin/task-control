//! Side panel with energy and cost of the last 31 days. P5.
//!
//! Widget IDs and actions from `0x9000_0000`, requests with owner 9: see `screens.rs`.
//!
//! One question gives everything. It takes about 0.1 s, so it runs on the thread of the database.

use std::mem::take;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::lang;
use crate::model::{S_E_CPU, S_E_GPU};
use crate::recorder::{lock, DbJob, Reply, Shared, DEV_GPU};
use crate::reg::{self, Root};
use crate::sensors::split::{self, Costs};
use crate::ui::gfx::{Align, Gfx, Rect};
use crate::ui::kit::{self, faded, font, heading, rect, Look};
use crate::ui::parts::{self, INDENT, NAME, SMALL};
use crate::ui::screens::{Cmd, Panel, Screen, Title, TitleIcon};
use crate::ui::theme::Theme;
use crate::ui::widgets::{Event, Role, Ui, Widget};
use crate::ui::{fmt, settings};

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

/// Start of the range that ends at `now`.
fn first_day(now: i64) -> i64 {
    days_before(fmt::day_start(now).unwrap_or(now), DAYS - 1)
}

/// 0.1 J in words.
pub fn kwh(dj: u64) -> String {
    let v = split::price(dj, 1.0);
    match v {
        _ if dj == 0 => "0 kWh".into(),                       // lang: no
        ..0.01 => format!("< {} kWh", fmt::decimal(0.01, 2)), // lang: no
        ..9.995 => format!("{} kWh", fmt::decimal(v, 2)),     // lang: no
        ..99.95 => format!("{} kWh", fmt::decimal(v, 1)),     // lang: no
        _ => format!("{} kWh", fmt::decimal(v, 0)),           // lang: no
    }
}

/// The user's price per kWh, and the sign of the currency.
#[derive(Clone, PartialEq, Debug)]
pub struct Price {
    per_kwh: f64,
    sign: String,
}

/// The sign of the user's currency, as set in Windows.
pub fn system_sign() -> String {
    let sign = reg::text(Root::User, "Control Panel\\International", "sCurrency");
    sign.ok().flatten().unwrap_or_default()
}

/// A decimal number with a point or a comma. `None` also for what is no price.
fn parse_price(text: &str) -> Option<f64> {
    let v: f64 = text.trim().replace(',', ".").parse().ok()?;
    (v.is_finite() && v >= 0.0).then_some(v)
}

impl Price {
    fn read(shared: &Shared) -> Option<Price> {
        let settings = lock(&shared.settings);
        let sign = settings.get("currency").map_or("", |s| s);
        Price::new(settings.get("price_kwh")?, sign, system_sign)
    }

    /// From what the user has typed. An empty `sign` means `or`.
    pub fn new(price: &str, sign: &str, or: impl FnOnce() -> String) -> Option<Price> {
        let per_kwh = parse_price(price)?;
        let sign = match sign.trim() {
            "" => or(),
            sign => sign.into(),
        };
        Some(Price { per_kwh, sign })
    }

    fn signed(&self, v: &str) -> String {
        // `CHF 1.20`, but `$1.20`.
        let word = self.sign.ends_with(char::is_alphabetic);
        format!("{}{}{v}", self.sign, if word { " " } else { "" })
    }

    pub fn money(&self, v: f64) -> String {
        match v {
            _ if v > 0.0 && v < 0.01 => format!("< {}", self.signed(&fmt::decimal(0.01, 2))),
            _ => self.signed(&fmt::decimal(v, 2)),
        }
    }

    /// That of one kWh, with all its digits.
    pub fn exact(&self) -> String {
        let (short, all) = (format!("{:.2}", self.per_kwh), self.per_kwh.to_string());
        let places = match all.split_once('.') {
            Some((_, part)) if short.len() < all.len() => part.len(),
            _ => 2,
        };
        self.signed(&fmt::decimal(self.per_kwh, places))
    }

    /// What so many 0.1 J cost.
    pub fn of(&self, dj: u64) -> String {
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

const PERIODS: [&str; 4] = [
    n!("Today"),
    n!("Yesterday"),
    n!("This month"),
    n!("Last 31 days"),
];

/// Energy of the four periods; `None`: nothing was recorded. `days` as in `Costs`; the others are
/// the starts of those days.
fn sums(days: &[(i64, u64)], today: i64, yesterday: i64, month: i64) -> [Option<u64>; 4] {
    let since = |from: i64, to: i64| {
        let mut known = days.iter().filter(|d| (from..to).contains(&d.0)).peekable();
        known.peek()?;
        Some(known.map(|d| d.1).sum())
    };
    [
        since(today, i64::MAX),
        since(yesterday, today),
        since(month, i64::MAX),
        since(i64::MIN, i64::MAX),
    ]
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
    // Days before the first record take no room, but a few bars do not fill it either.
    let mut days: Vec<_> = days.collect();
    let before = days.iter().take_while(|d| d.1.is_none()).count();
    days.drain(..before.min(DAYS - 7));
    let names = lock(&shared.apps);
    let apps = costs.apps.iter().take(TOP).map(|&(id, dj)| {
        let (name, path) = names.meta(id).map_or_else(
            || (t!("Unknown app").into(), String::new()),
            |a| (a.name.clone(), a.path.clone()),
        );
        (id, name, path, dj)
    });
    let sum = |apps: &[(u32, u64)]| apps.iter().map(|a| a.1).sum::<u64>();
    let more = &costs.apps[costs.apps.len().min(TOP)..];
    let hours = (i64::from(costs.secs) / 3600, (now - from) / 3600);
    Known {
        sums: sums(&costs.days, today, days_before(today, 1), month),
        days,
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
            height: 0.0,
            out: Vec::new(),
        };
        c.ask();
        c
    }

    fn ask(&mut self) {
        let now = unix_now();
        let from = first_day(now);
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
}

/// There is a graphics card whose watts are not known, while those of the CPU are.
pub fn without_gpu(shared: &Shared) -> bool {
    let live = lock(&shared.live);
    let card = live.details.devices.iter().any(|d| d.kind == DEV_GPU);
    let newest = live.ring.back().map(|r| &r.sys.v);
    card && newest.is_some_and(|v| v[S_E_CPU].is_some() && v[S_E_GPU].is_none())
}

const GAP: f32 = 8.0;
const ROW: f32 = 36.0;
const BARS: f32 = 84.0;

const ESTIMATE: &str = n!("The CPU and NVIDIA graphics cards are measured. Memory, disks, motherboard, \
fans and the loss of the power supply are an estimate, and so is the share of each app. The monitor \
and other devices are not included.");
const REST_NAME: &str = n!("Idle and system");

impl Screen for Cost {
    fn title(&self) -> Title {
        Title {
            icon: TitleIcon::Icon("dollar_minimalistic"),
            text: t!("Energy and cost (estimate)").into(),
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
                self.out
                    .push(Cmd::Open(Panel::Setting(settings::Row::Price)));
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
        let state = match &self.got {
            Got::Nothing => Some((t!("Reading the history\u{2026}"), "")),
            Got::Failed => Some((
                t!("The history cannot be read now"),
                t!("It is tried again by itself."),
            )),
            Got::Empty => Some((
                t!("No cost to show yet"),
                t!("The watts of the CPU were not recorded in the last 31 days."),
            )),
            Got::Known(_) => None,
        };
        if let Some(state) = state {
            let at = rect(r.x, y, r.w, 160.0);
            parts::say(g, ui, NOTE, at, state, None, t);
            y += at.h;
        }
        if let Got::Known(k) = &self.got {
            y = tiles(k, price.as_ref(), g, ui, rect(r.x, y, r.w, 60.0), t) + 12.0;
            if price.is_none() {
                let text = t!("Without an electricity price, only kWh are shown.");
                let label = t!("Set price");
                let w = kit::button_width(g, label);
                let at = rect(r.x + r.w - w, y, w, 28.0);
                let line = rect(r.x, y, r.w - w - GAP, 28.0);
                g.text(text, line, SMALL, t.text_secondary, Align::Left);
                ui.add(Widget::new(NOTE, Role::Text, line, text));
                kit::button(g, ui, SET_PRICE, at, label, Look::Plain, true, t);
                y += 36.0;
            }
            if let Some((have, all)) = k.hours {
                let text = tf!(
                    "Recorded {have} of {all} hours. The rest is not counted.",
                    have = have,
                    all = all
                );
                y += note(g, ui, NOTE + 1, (r.x, y), r.w, &text, t);
            }
            if without_gpu(&self.shared) {
                let text = t!("Without the graphics card: its watts are not known.");
                y += note(g, ui, NOTE + 2, (r.x, y), r.w, text, t);
            }
            y = days(k, price.as_ref(), g, ui, (r.x, y + 4.0), r.w, t) + 16.0;
            y = apps(k, price.as_ref(), g, ui, (r.x, y), r.w, t) + 12.0;
            y += note(g, ui, ABOUT, (r.x, y), r.w, lang::get(ESTIMATE), t);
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
    let w = r.w / 4.0;
    let h = if price.is_some() { r.h } else { r.h - 18.0 };
    for (i, (name, dj)) in PERIODS.iter().zip(k.sums).enumerate() {
        let at = rect(r.x + i as f32 * w, r.y, w, h);
        let line = |y: f32, h: f32| rect(at.x, at.y + y, at.w - 8.0, h);
        let gray = t.text_secondary;
        let name = lang::get(name);
        g.text(name, line(0.0, 16.0), font(12, 400), gray, Align::Left);
        let (first, second, ink) = match dj.map(|dj| both(dj, price)) {
            Some((Some(money), energy)) => (money, energy, t.text),
            Some((None, energy)) => (energy, String::new(), t.text),
            None => (t!("Not known").into(), String::new(), gray),
        };
        g.text(&first, line(16.0, 22.0), font(16, 500), ink, Align::Left);
        g.text(&second, line(38.0, 18.0), SMALL, gray, Align::Left);
        let value = dj.map_or(t!("not recorded").into(), |dj| spoken(dj, price));
        ui.add(Widget {
            value,
            ..Widget::new(TILE + i as u32, Role::Text, at, name)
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
    let all = rect(x, y, w, 20.0 + 8.0 + BARS + 4.0 + 16.0);
    let head = rect(x, y, 110.0, 20.0);
    heading(g, ui, DAYS_HEAD, head, t!("Per day"), t);
    let plot = rect(x, y + 28.0, w, BARS);
    let base = plot.y + plot.h;
    let most = k.days.iter().filter_map(|d| d.1).max().unwrap_or(0).max(1);
    let step = plot.w / k.days.len().max(1) as f32;
    let mut said = tf!("Most: {value}", value = spoken(most, price));
    for (i, &(day, dj)) in k.days.iter().enumerate() {
        let id = DAY_BAR + i as u32;
        let at = rect(plot.x + i as f32 * step, plot.y, step, plot.h);
        let value = dj.map_or(t!("not recorded").into(), |dj| spoken(dj, price));
        let hot = ui.hot == Some(id);
        if let Some(dj) = dj {
            let h = (dj as f64 / most as f64) as f32 * plot.h;
            let h = h.max(2.0);
            let bar = rect(at.x + 1.5, base - h, step - 3.0, h);
            let color = if hot { t.accent } else { faded(t.accent, 0.7) };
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
    let all = rect(x, y, w, 20.0 + 4.0 + rows as f32 * ROW);
    let head = rect(x, y, w, 20.0);
    heading(g, ui, APPS_HEAD, head, t!("Apps, last 31 days"), t);
    let mut y = head.y + head.h + 4.0;
    let mut row = |g: &mut Gfx, ui: &mut Ui, id: u32, app: Option<(u32, &str)>, name: &str, dj| {
        let r = rect(x, y, w, ROW);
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
            parts::app(g, ui, room, (app, path, name), (NAME, t.text), t);
        } else {
            let icon = if id == REST { "monitor" } else { "widget_2" };
            let at = rect(r.x + 2.0, r.y + ROW / 2.0 - 8.0, 16.0, 16.0);
            g.icon(icon, at, t.text_secondary);
            let at = rect(r.x + INDENT, r.y, room.w - INDENT, ROW);
            g.text(name, at, NAME, t.text, Align::Left);
        }
        ui.add(Widget {
            value: spoken(dj, price),
            ..Widget::new(id, Role::Text, r, name)
        });
    };
    row(g, ui, REST, None, lang::get(REST_NAME), k.rest);
    for (id, name, path, dj) in &k.apps {
        row(g, ui, APP + id, Some((*id, path)), name, *dj);
    }
    if k.others.0 > 0 {
        let name = tn!(n = k.others.0, "{n} other app", "{n} other apps");
        row(g, ui, OTHERS, None, &name, k.others.1);
    }
    all.y + all.h
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;
    use crate::recorder::WriterMsg;
    use crate::ui::gfx::testutil::out_dir;
    use crate::ui::monitor::tests::contrast;
    use crate::ui::theme::{resolve, Accent, Mode};

    const KWH: u64 = 36_000_000;

    #[test]
    fn prices_with_point_and_comma() {
        assert_eq!(parse_price("0.30"), Some(0.3));
        assert_eq!(parse_price(" 0,30 "), Some(0.3));
        for text in ["", "abc", "-1", "NaN", "inf", "1.000,50"] {
            assert_eq!(parse_price(text), None, "{text}");
        }
    }

    #[test]
    fn small_and_large_amounts() {
        let p = Price {
            per_kwh: 0.3,
            sign: "$".into(),
        };
        assert_eq!(p.of(0), "$0.00");
        assert_eq!(p.of(KWH / 100), "< $0.01");
        assert_eq!(about(p.of(KWH / 100)), "< $0.01");
        assert_eq!(about(p.of(2 * KWH)), "~$0.60");
        let francs = Price {
            sign: "CHF".into(),
            ..p
        };
        assert_eq!(francs.of(10 * KWH), "CHF 3.00");
        for (dj, text) in [
            (0, "0 kWh"),
            (KWH / 200, "< 0.01 kWh"),
            (KWH * 19 / 10, "1.90 kWh"),
            (KWH * 9_999 / 1000, "10.0 kWh"),
            (KWH * 250, "250 kWh"),
        ] {
            assert_eq!(kwh(dj), text);
        }
    }

    #[test]
    fn a_period_without_a_record_is_unknown() {
        let days = [(100, 5), (300, 7), (400, 11)];
        let all = [Some(11), Some(7), Some(18), Some(23)];
        assert_eq!(sums(&days, 400, 300, 300), all);
        assert_eq!(sums(&days, 500, 400, 500), [None, Some(11), None, Some(23)]);
        assert_eq!(sums(&[], 500, 400, 100), [None; 4]);
    }

    /// 26 apps, a day without a record, and a rest.
    fn costs(now: i64) -> Costs {
        let today = fmt::day_start(now).unwrap();
        let days = (0..DAYS).rev().filter(|n| *n != 9);
        let days: Vec<_> = days
            .map(|n| {
                let some = (n as u64 * 7 % 11) * KWH / 5;
                (days_before(today, n), KWH + some)
            })
            .collect();
        let total = days.iter().map(|d| d.1).sum();
        Costs {
            days,
            apps: (1..=26)
                .map(|i| (i, total / 6 / u64::from(i * i)))
                .collect(),
            total,
            secs: 700 * 3600,
        }
    }

    fn with_apps() -> Arc<Shared> {
        let shared = Shared::new(None);
        let mut names = lock(&shared.apps);
        for id in 1..=26 {
            names.intern(&format!("C:\\Apps\\app{id}.exe"));
            names.set_info(id, &format!("App number {id}"), "Some Company");
        }
        drop(names);
        shared
    }

    #[test]
    fn rows_add_up_to_the_total() {
        let now = unix_now();
        let from = first_day(now);
        let c = costs(now);
        let k = known(&with_apps(), &c, from, now);
        let listed: u64 = k.apps.iter().map(|a| a.3).sum();
        assert_eq!(listed + k.others.1 + k.rest, c.total);
        assert_eq!((k.apps.len(), k.others.0), (TOP, 6));
        assert_eq!((k.days.len(), k.days[0].0), (DAYS, from));
        let sum: u64 = k.days.iter().filter_map(|d| d.1).sum();
        assert_eq!(sum, c.total);
        assert_eq!(k.days[DAYS - 10].1, None, "not zero");
        assert_eq!(k.sums[3], Some(c.total));
        assert!(k.hours.is_some_and(|h| h.0 == 700 && h.1 > 700));
        let all = Costs {
            secs: (now - from) as u32,
            ..c
        };
        assert_eq!(known(&with_apps(), &all, from, now).hours, None);
        // The days before the first record are left out, but for a week.
        let of = |n: usize| {
            let days = all.days[all.days.len() - n..].to_vec();
            let k = known(
                &with_apps(),
                &Costs {
                    days,
                    ..Costs::default()
                },
                from,
                now,
            );
            (
                k.days.len(),
                k.days.iter().filter(|d| d.1.is_some()).count(),
            )
        };
        assert_eq!(
            (of(2), of(15)),
            ((7, 2), (16, 15)),
            "and one unknown between"
        );
    }

    #[test]
    fn asks_and_asks_again() {
        let shared = Shared::new(None);
        let mut c = Cost::new(&shared);
        assert!(matches!(c.got, Got::Failed), "there is no writer");
        let (tx, rx) = channel();
        shared.writer.set(tx).ok().unwrap();
        let asked = || match rx.try_recv() {
            Ok(WriterMsg::Db(_, id)) => Some(id),
            _ => None,
        };
        for _ in 0..RETRY {
            c.on_event(&Event::Tick);
        }
        let id = asked().unwrap();
        assert!(!c.on_reply(id + 1, Reply::Failed), "of a panel before");
        assert!(c.on_reply(id, Reply::Costs(Costs::default())));
        assert!(matches!(c.got, Got::Empty));
        for _ in 0..AGAIN - 1 {
            c.on_event(&Event::Tick);
        }
        assert_eq!(asked(), None);
        c.on_event(&Event::Tick);
        c.on_reply(asked().unwrap(), Reply::Costs(costs(unix_now())));
        assert!(matches!(c.got, Got::Known(_)));
        c.failed();
        assert!(matches!(c.got, Got::Known(_)), "what is known stays");
        c.on_event(&Event::Action(SET_PRICE));
        assert_eq!(
            c.commands(),
            [Cmd::Open(Panel::Setting(settings::Row::Price))]
        );
    }

    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn cost_visual() {
        let light = resolve(Mode::Light, Accent::Teal);
        let dark = resolve(Mode::Dark, Accent::Teal);
        let now = unix_now();
        let shot = |name: &str, price: &str, got: Option<Costs>, zoom: u32, t: &Theme| {
            let shared = with_apps();
            if !price.is_empty() {
                let mut settings = lock(&shared.settings);
                settings.insert("price_kwh".into(), price.into());
            }
            let mut c = Cost::new(&shared);
            if let Some(got) = got {
                c.asked = Some((1, first_day(now), now));
                c.on_reply(1, Reply::Costs(got));
            }
            let s = zoom as f32 / 100.0;
            let (w, h) = (500.0, 1400.0);
            let mut g = Gfx::offscreen((w * s) as u32, (h * s) as u32, 96.0 * s).expect("gfx");
            let mut ui = Ui::default();
            ui.hot = Some(DAY_BAR + 20);
            for _ in 0..2 {
                g.begin(t.panel);
                ui.begin();
                c.draw(&mut g, &mut ui, rect(16.0, 0.0, 468.0, 800.0), t);
                assert!(!g.end(), "lost target");
            }
            assert!(c.height() < h, "{}", c.height());
            for (i, a) in ui.widgets.iter().enumerate() {
                assert!(!a.name.is_empty());
                assert!(a.rect.y + a.rect.h <= c.height(), "{a:?}");
                assert!(ui.widgets[i + 1..].iter().all(|b| b.id != a.id), "{a:?}");
            }
            let path = out_dir().join(format!("cost-{name}.bmp"));
            g.save_bmp(&path);
            println!("{}", path.display());
        };
        let all = || Some(costs(now));
        for (t, name) in [
            (&light, "light"),
            (&dark, "dark"),
            (&contrast(), "contrast"),
        ] {
            shot(&format!("{name}-100"), "0,30", all(), 100, t);
            shot(&format!("{name}-150"), "0,30", all(), 150, t);
            shot(&format!("{name}-no-price"), "", all(), 100, t);
        }
        shot("empty", "", Some(Costs::default()), 100, &light);
        shot("failed", "", None, 100, &light);
    }
}
