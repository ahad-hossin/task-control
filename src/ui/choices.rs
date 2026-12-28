//! What Settings and the setup at the first start have in common: what is chosen by seeing it, and
//! the choosing of a folder.

use crate::db;
use crate::lang;
use crate::place::{self, Place, Plan};
use crate::recorder::Shared;
use crate::system::locks;
use crate::ui::cost::Price;
use crate::ui::gfx::{Align, Gfx, Rect};
use crate::ui::kit::{edge, faded, font, lit, rect};
use crate::ui::parts::{self, INDENT, NAME, SMALL, TEXT};
use crate::ui::theme::{self, Mode, Theme};
use crate::ui::widgets::{Role, TextBox, Ui, Widget};
use crate::ui::window;

/// The question before the driver is installed.
pub const DRIVER: &str = n!("Windows does not tell programs the CPU temperature. To read it, Task Control installs PawnIO, a small signed driver that comes with Task Control.\n\nIt is removed again when you switch this off or uninstall Task Control. If another program has installed PawnIO already, that one is used and stays.");

/// What a text box takes. Empty is always right and means the default.
#[derive(Clone, Copy)]
pub enum Takes {
    Whole(u32, u32),
    /// From 0 up to this.
    Decimal(u32),
    /// So many characters.
    Text(usize),
}

/// The text to store, or why it is refused.
pub fn check(takes: Takes, text: &str) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(String::new());
    }
    match takes {
        Takes::Whole(min, max) => {
            let v = text.parse().ok().filter(|v| (min..=max).contains(v));
            v.map(|v: u32| v.to_string()).ok_or(tf!(
                "Enter a whole number from {min} to {max}.",
                min = min,
                max = max
            ))
        }
        Takes::Decimal(max) => {
            let v = text.replace(',', ".").parse().ok();
            v.filter(|v| (0.0..=f64::from(max)).contains(v))
                .map(|v| v.to_string())
                .ok_or(tf!("Enter a number from 0 to {max}.", max = max))
        }
        Takes::Text(most) if text.chars().count() > most => {
            Err(tf!("Enter up to {most} characters.", most = most))
        }
        Takes::Text(_) => Ok(text.into()),
    }
}

/// The themes as small windows, side by side, with IDs from `id`. Returns where they end.
pub fn themes(g: &mut Gfx, ui: &mut Ui, id: u32, r: Rect, t: &Theme) -> f32 {
    const GAP: f32 = 12.0;
    let chosen = window::chosen(t).0;
    let w = ((r.w - 2.0 * GAP) / 3.0).floor();
    let h = (w * 0.66).round();
    let of = |mode| {
        theme::resolve(
            mode,
            window::chosen(&theme::resolve(mode, theme::Accent::Teal)).1,
        )
    };
    let (light, dark) = (of(Mode::Light), of(Mode::Dark));
    for (i, (_, name, mode)) in window::MODES.iter().enumerate() {
        let id = id + i as u32;
        let at = rect(r.x + i as f32 * (w + GAP), r.y + 3.0, w, h);
        let heat = ui.heat(id).min(1.0);
        match mode {
            Mode::Light => preview(g, at, &light, heat),
            Mode::Dark => preview(g, at, &dark, heat),
            Mode::System => {
                // By day and by night.
                let half = (w / 2.0).round();
                for (x, w, theme) in [(at.x, half, &light), (at.x + half, w - half, &dark)] {
                    g.push_clip(rect(x, at.y, w, at.h));
                    preview(g, at, theme, heat);
                    g.pop_clip();
                }
            }
        }
        let on = *mode == chosen;
        let line = match on {
            true => (t.accent, 2.0),
            false => (faded(t.text, 0.16 + 0.3 * heat), 1.0),
        };
        let out = if on { 3.0 } else { 0.0 };
        let ring = rect(at.x - out, at.y - out, w + 2.0 * out, h + 2.0 * out);
        g.rrect(ring, 8.0 + out, None, Some(line));
        let name = if *mode == Mode::System {
            t!("Like Windows")
        } else {
            lang::get(name)
        };
        let ink = if on { t.text } else { t.text_secondary };
        let label = rect(at.x, at.y + h + 7.0, w, 20.0);
        let weight = if on { 600 } else { 400 };
        g.text(name, label, font(13, weight), ink, Align::Center);
        let all = rect(at.x, at.y, w, h + 28.0);
        ui.add(Widget {
            action: window::THEME + i as u32,
            selected: on,
            ..Widget::new(id, Role::Radio, all, tf!("Theme: {name}", name = name))
        });
    }
    r.y + h + 34.0
}

/// The accent colors as dots, the same way.
pub fn accents(g: &mut Gfx, ui: &mut Ui, id: u32, r: Rect, t: &Theme) -> f32 {
    let chosen = window::chosen(t).1;
    let shade = if t.dark { Mode::Dark } else { Mode::Light };
    let w = r.w / window::ACCENTS.len() as f32;
    // A name of two words that is too long stands in two lines.
    let words = window::ACCENTS.map(|(_, name, _)| {
        let name = lang::get(name);
        let long = g.text_width(name, font(12, 600)).ceil() > w;
        name.split_once(' ').filter(|_| long).unwrap_or((name, ""))
    });
    let two = words.iter().any(|w| !w.1.is_empty());
    let more = if two { 15.0 } else { 0.0 };
    for (i, (_, name, accent)) in window::ACCENTS.iter().enumerate() {
        let id = id + i as u32;
        let all = rect(r.x + i as f32 * w, r.y, w, 62.0 + more);
        let of = theme::resolve(shade, *accent);
        let on = *accent == chosen;
        // The dot of the chosen one keeps its distance from the ring.
        let pick = ui.eased(id, f32::from(u8::from(on)));
        let size = 30.0 + 3.0 * ui.heat(id).min(1.0) - 4.0 * pick;
        let mid = (all.x + w / 2.0, all.y + 20.0);
        let dot = rect(mid.0 - size / 2.0, mid.1 - size / 2.0, size, size);
        g.rrect(dot, size / 2.0, Some(of.accent), edge(t));
        if pick > 0.0 {
            let ring = rect(mid.0 - 18.0, mid.1 - 18.0, 36.0, 36.0);
            g.rrect(ring, 18.0, None, Some((faded(of.accent, pick), 2.0)));
            let tick = rect(mid.0 - 8.0, mid.1 - 8.0, 16.0, 16.0);
            g.icon("check", tick, faded(of.on_accent, pick));
        }
        let name = lang::get(name);
        let ink = if on { t.text } else { t.text_secondary };
        let look = font(12, if on { 600 } else { 400 });
        let label = rect(all.x, all.y + 42.0, w, 18.0);
        g.text(words[i].0, label, look, ink, Align::Center);
        if !words[i].1.is_empty() {
            let label = rect(all.x, label.y + 15.0, w, 18.0);
            g.text(words[i].1, label, look, ink, Align::Center);
        }
        ui.add(Widget {
            action: window::ACCENT + i as u32,
            selected: on,
            ..Widget::new(
                id,
                Role::Radio,
                all,
                tf!("Accent color: {name}", name = name),
            )
        });
    }
    r.y + 64.0 + more
}

/// A small window in the colors of a theme. Under the pointer its graph gets lively.
pub fn preview(g: &mut Gfx, r: Rect, t: &Theme, heat: f32) {
    let at = |x: f32, y: f32, w: f32, h: f32| rect(r.x + x * r.w, r.y + y * r.h, w * r.w, h * r.h);
    g.rrect(r, 8.0, Some(t.bg_top), None);
    g.rrect(at(0.05, 0.08, 0.1, 0.84), 4.0, Some(t.nav), None);
    for (i, y) in [0.15, 0.28, 0.41].into_iter().enumerate() {
        let ink = if i == 0 { t.accent } else { faded(t.text, 0.3) };
        g.rrect(at(0.08, y, 0.04, 0.06), 2.0, Some(ink), None);
    }
    g.rrect(
        at(0.21, 0.12, 0.26, 0.08),
        2.0,
        Some(faded(t.text, 0.85)),
        None,
    );
    g.rrect(
        at(0.52, 0.13, 0.16, 0.05),
        2.0,
        Some(faded(t.text, 0.3)),
        None,
    );
    const LINE: [f32; 9] = [0.2, 0.35, 0.28, 0.62, 0.5, 0.78, 0.55, 0.68, 0.5];
    let (left, low, wide, high) = (0.21, 0.6, 0.72, 0.3);
    let point = |(i, v): (usize, f32)| {
        // Every other point goes up, the rest down.
        let v = v + heat * if i % 2 == 0 { -0.12 } else { 0.16 };
        let x = left + wide * i as f32 / (LINE.len() - 1) as f32;
        (r.x + x * r.w, r.y + (low - v * high) * r.h)
    };
    let line: Vec<(f32, f32)> = LINE.into_iter().enumerate().map(point).collect();
    let mut under = line.clone();
    under.extend([
        (r.x + (left + wide) * r.w, r.y + low * r.h),
        (r.x + left * r.w, r.y + low * r.h),
    ]);
    g.gradient_fill(&under, faded(t.accent, 0.35), faded(t.accent, 0.05));
    g.polyline(&line, t.accent, 1.5);
    for (y, w) in [(0.7, 0.34), (0.81, 0.18)] {
        g.rrect(at(0.21, y, 0.05, 0.06), 2.0, Some(faded(t.text, 0.4)), None);
        g.rrect(
            at(0.29, y + 0.01, 0.22, 0.04),
            1.5,
            Some(faded(t.text, 0.55)),
            None,
        );
        g.rrect(
            at(0.57, y + 0.01, 0.36, 0.04),
            1.5,
            Some(faded(t.text, 0.12)),
            None,
        );
        g.rrect(at(0.57, y + 0.01, w * 0.8, 0.04), 1.5, Some(t.accent), None);
    }
}

/// What a price means in two sentences. `hour` is what this PC has used, in 0.1 J, and the seconds
/// of it that are known.
pub fn example(price: Option<&Price>, hour: Option<(u64, u32)>) -> (String, String) {
    let Some(price) = price else {
        return (
            t!("What does this PC cost?").into(),
            t!("Enter the price of one kWh, and you see it here.").into(),
        );
    };
    // 100 W for an hour, in 0.1 J.
    const USUAL: u64 = 100 * 3600 * 10;
    let first = match hour {
        Some((dj, secs)) => {
            let cost = price.of((dj as f64 * 3600.0 / f64::from(secs)) as u64);
            match secs {
                3000.. => tf!(
                    "At this price the last hour cost about {cost}.",
                    cost = cost
                ),
                _ => tf!(
                    "At this price an hour like now costs about {cost}.",
                    cost = cost
                ),
            }
        }
        None => tf!(
            "A PC that takes 100 W costs about {cost} an hour.",
            cost = price.of(USUAL)
        ),
    };
    let dj = hour.map_or(USUAL, |(dj, secs)| {
        (dj as f64 * 3600.0 / f64::from(secs)) as u64
    });
    let month = price.of(dj * 8 * 30);
    (
        first,
        tf!(
            "On for 8 hours a day, that is about {month} a month.",
            month = month
        ),
    )
}

/// `example` on a card from `r.y` down. Returns where it ends.
pub fn draw_example(
    g: &mut Gfx,
    ui: &mut Ui,
    id: u32,
    r: Rect,
    (first, second): (String, String),
    t: &Theme,
) -> f32 {
    let (x, w) = (r.x + 14.0 + INDENT, r.w - 28.0 - INDENT);
    let h1 = g.paragraph(&first, (0.0, 0.0), w, NAME, None);
    let h2 = g.paragraph(&second, (0.0, 0.0), w, SMALL, None);
    let card = rect(r.x, r.y, r.w, h1 + h2 + 30.0);
    g.rrect(card, 12.0, Some(t.card), edge(t));
    g.icon("bolt", rect(r.x + 14.0, r.y + 13.0, 20.0, 20.0), t.accent);
    g.paragraph(&first, (x, r.y + 13.0), w, NAME, Some(t.text));
    g.paragraph(
        &second,
        (x, r.y + 17.0 + h1),
        w,
        SMALL,
        Some(t.text_secondary),
    );
    ui.add(Widget::new(
        id,
        Role::Text,
        card,
        format!("{first} {second}"),
    ));
    card.y + card.h
}

/// How long history is kept. The letters are those of the setting `db::KEEP`.
pub const SPANS: [(char, &str); 2] = [('d', n!("Days")), ('m', n!("Months"))];

/// The number and the unit of `db::KEEP`. No number: everything is kept.
pub fn split_keep(setting: &str) -> (String, char) {
    match db::keep_seconds(setting) {
        Some(_) => {
            let (n, unit) = setting.split_at(setting.len() - 1);
            (n.into(), if unit == "m" { 'm' } else { 'd' })
        }
        None => (String::new(), 'd'),
    }
}

pub fn join_keep((n, unit): &(String, char)) -> String {
    match n.as_str() {
        "" => String::new(),
        n => format!("{n}{unit}"),
    }
}

/// "30 days".
pub fn span(n: &str, unit: char) -> String {
    let count: u64 = if n == "1" { 1 } else { 2 };
    match unit {
        'm' => tn!(n = count, "{value} month", "{value} months", value = n),
        _ => tn!(n = count, "{value} day", "{value} days", value = n),
    }
}

/// The choice of the unit, with the right end at `end`. Returns where it begins.
pub fn draw_spans(
    g: &mut Gfx,
    ui: &mut Ui,
    first: u32,
    unit: char,
    end: (f32, f32),
    t: &Theme,
) -> f32 {
    let chosen = SPANS.iter().position(|s| s.0 == unit).unwrap_or(0);
    let names = SPANS.map(|(_, name)| (lang::get(name), lang::get(name)));
    segments(g, ui, first, (names, chosen, 66.0, f32::MAX), end, t)
}

/// Choices side by side, each `w` wide or more, with the right end at `end`. All are as wide as the
/// widest, unless they would take more than `most` together. Each is what it shows and what it is
/// called, with the IDs from `first` on. Returns where they begin.
pub fn segments<const N: usize>(
    g: &mut Gfx,
    ui: &mut Ui,
    first: u32,
    (names, chosen, w, most): ([(&str, &str); N], usize, f32, f32),
    (end, y): (f32, f32),
    t: &Theme,
) -> f32 {
    let n = N as f32;
    let needs = names.map(|(text, _)| g.text_width(text, font(13, 500)).ceil() + 17.0);
    let widest = needs.into_iter().fold(w, f32::max);
    let widths = match widest * n <= most {
        true => [widest; N],
        false => {
            let free = (most - needs.iter().sum::<f32>()) / n;
            needs.map(|need| need + free)
        }
    };
    let total: f32 = widths.iter().sum();
    let all = rect(end - total, y, total, 28.0);
    g.rrect(all, 14.0, Some(t.period_button), edge(t));
    let left = |i: usize| all.x + widths[..i].iter().sum::<f32>();
    // On its way the mark is between two of them, and as wide as between them.
    let at = ui.eased(first + N as u32 + 1, chosen as f32);
    let from = (at.max(0.0) as usize).min(N - 1);
    let (to, part) = ((from + 1).min(N - 1), at - from as f32);
    let between = |a: f32, b: f32| a + (b - a) * part;
    let mark = rect(
        between(left(from), left(to)) + 2.0,
        y + 2.0,
        between(widths[from], widths[to]) - 4.0,
        24.0,
    );
    g.rrect(mark, 12.0, Some(t.accent), None);
    for (i, (text, name)) in names.into_iter().enumerate() {
        let id = first + i as u32;
        let w = widths[i];
        let at = rect(left(i), y, w, 28.0);
        let on = i == chosen;
        if let Some(fill) = lit(ui, id, t).filter(|_| !on) {
            let at = rect(at.x + 2.0, y + 2.0, w - 4.0, 24.0);
            g.rrect(at, 12.0, Some(fill), None);
        }
        let ink = if on { t.on_accent } else { t.text };
        g.text(text, at, font(13, 500), ink, Align::Center);
        ui.add(Widget {
            action: id,
            selected: on,
            ..Widget::new(id, Role::Radio, at, name)
        });
    }
    all.x
}

/// A box to type into, with its name for the screen reader and what counts while it is empty.
#[allow(clippy::too_many_arguments)]
pub fn field(
    g: &mut Gfx,
    ui: &mut Ui,
    id: u32,
    r: Rect,
    (name, hint): (&str, &str),
    text: &TextBox,
    focused: bool,
    t: &Theme,
) {
    let line = match ui.hot == Some(id) {
        true => t.text,
        false => t.text_secondary,
    };
    g.rrect(r, 6.0, Some(t.search), Some((line, 1.0)));
    let inner = rect(r.x + 10.0, r.y, r.w - 18.0, r.h);
    if focused {
        text.draw(g, inner, hint, true, t);
    } else {
        // Without a caret, a long text shows its beginning.
        let (words, ink) = match text.text.as_str() {
            "" => (hint, t.text_secondary),
            words => (words, t.text),
        };
        parts::lines(g, words, inner, TEXT, ink);
    }
    ui.add(Widget {
        value: text.text.clone(),
        ..Widget::new(id, Role::Edit, r, name)
    });
}

/// The data folder of this run.
pub fn place(shared: &Shared) -> Place {
    shared.place.get().cloned().unwrap_or_else(|| Place {
        dir: shared.data_dir.clone().unwrap_or_default(),
        given: false,
        standard: true,
        trouble: None,
    })
}

/// Lets the user choose another data folder and looks at it. Blocks until that is done. `None`: the
/// user has closed the window. Nothing is changed.
pub(crate) fn pick_folder(shared: &Shared, place: &Place) -> Result<Option<Plan>, String> {
    place::nothing_suspended(shared)?;
    let plan = match place.trouble {
        None => place::plan,
        Some(_) => place::plan_without,
    };
    let chosen = locks::pick(true);
    chosen.map(|dir| plan(&dir, &place.dir)).transpose()
}
