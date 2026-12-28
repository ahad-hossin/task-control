//! The game that is played, as one line on the GPU tab of Monitor with its frame rate. A click opens
//! its details, whose card "Frame rate" has the words and the numbers: see `details::frames`.

use std::time::Duration;

use crate::frames::Live;
use crate::lang;
use crate::model::Measure;
use crate::recorder::{lock, Shared};
use crate::ui::details::frames::{mean, now, trouble, WAITING};
use crate::ui::details::DASH;
use crate::ui::gfx::{Align, Font, Gfx, Rect};
use crate::ui::kit::{font, rect};
use crate::ui::monitor::{span_text, Monitor};
use crate::ui::parts;
use crate::ui::screens::{Cmd, Panel};
use crate::ui::theme::Theme;
use crate::ui::widgets::{Role, Ui, Widget};

/// Height of the line with the space below it.
pub const STEP: f32 = 52.0 + parts::GAP;
/// The line, in the numbers of Monitor.
pub const OPEN: u32 = 0x109;

const PAD: f32 = 12.0;
const LABEL: Font = font(12, 400);
const NUMBER: Font = font(15, 500);
/// "Average" leaves before the name has less than this.
const NAME_MIN: f32 = 140.0;
/// "Average" is that of all frames of this play, "Slowest 1%" that of `frames::Sum`. Only "Now" is of
/// the last second.
const LABELS: [&str; 3] = [n!("Now"), n!("Average"), n!("Slowest 1%")];

/// Below the name while the game runs and is not in front, so that nothing is measured.
const BEHIND: &str = n!("In the background");

/// After either of them: "12 stutters". Nothing without any.
fn stutters(n: u32) -> String {
    match n {
        0 => String::new(),
        n => tn!(n, ", {n} stutter", ", {n} stutters"),
    }
}

#[derive(Clone, PartialEq, Debug)]
struct Card {
    app: u32,
    name: String,
    path: String,
    /// Below the name: since when its frames are measured, or why they are not.
    note: String,
    /// How often it stuttered, which follows if there is room.
    more: String,
    /// As in `LABELS`. `None` when there can be none.
    numbers: Option<[String; 3]>,
    /// For the screen reader.
    said: String,
}

/// As it was at the last tick.
#[derive(Default)]
pub struct State(Option<Card>);

fn playing(time: Duration) -> String {
    match time.as_secs() {
        0..60 => t!("Just started").into(),
        s => tf!("Playing for {time}", time = span_text(s)),
    }
}

fn read(shared: &Shared) -> Option<Card> {
    let live = lock(&shared.frames).clone();
    let play = *lock(&shared.play);
    let app = match &live {
        // It still runs, and the user is elsewhere: here, for example.
        Live::Off => play?.app,
        Live::Waiting(app) | Live::NoFrames(app) | Live::Failed(app, _) => *app,
        Live::Now(sec) => sec.app,
    };
    let (name, path) = {
        let apps = lock(&shared.apps);
        let meta = apps.meta(app)?;
        (meta.name.clone(), meta.path.clone())
    };
    let since = play.map_or(String::new(), |p| playing(p.since.elapsed()));
    let mut more = play.map_or(String::new(), |p| stutters(p.stutters.count));
    let (note, numbers, said) = match &live {
        Live::Now(sec) => {
            let [now, _] = now(sec);
            let [all, slow] = play.map_or([DASH.into(), DASH.into()], |p| mean(&p.sum));
            let said = tf!(
                "Now {now}, average {all}, slowest 1% {slow}. {since}{more}",
                now = now,
                all = all,
                slow = slow,
                since = since,
                more = more
            );
            (since, Some([now, all, slow]), said)
        }
        Live::Waiting(_) => {
            let said = format!("{} {since}{more}", lang::get(WAITING));
            (since, Some([DASH; 3].map(String::from)), said)
        }
        Live::Off => {
            let [all, slow] = mean(&play?.sum);
            let behind = lang::get(BEHIND);
            let said = tf!(
                "{behind}{more}. Average {all}, slowest 1% {slow}.",
                behind = behind,
                more = more,
                all = all,
                slow = slow
            );
            (behind.into(), Some([DASH.into(), all, slow]), said)
        }
        _ => {
            let why = trouble(&live)?;
            more.clear();
            (why.clone(), None, why)
        }
    };
    Some(Card {
        app,
        name,
        path,
        note,
        more,
        numbers,
        said,
    })
}

/// True when the screen must be redrawn.
pub fn tick(m: &mut Monitor) -> bool {
    let card = read(&m.shared);
    let new = card != m.game.0;
    let was = shown(m);
    m.game.0 = card;
    new && (was || shown(m))
}

/// Whether the line is on the screen: it says nothing about the past.
pub fn shown(m: &Monitor) -> bool {
    m.game.0.is_some() && m.view.measure == Measure::Gpu && !m.past()
}

/// For a click: the details of the game.
pub fn open(m: &Monitor) -> Option<Cmd> {
    Some(Cmd::Open(Panel::App(m.game.0.as_ref()?.app)))
}

pub fn draw(m: &Monitor, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
    let Some(card) = m.game.0.as_ref().filter(|_| shown(m)) else {
        return;
    };
    parts::tab_card(g, ui, OPEN, r, false, t);
    let mut end = r.x + r.w - PAD - 14.0;
    let y = parts::snap(g, r.y + (r.h - 14.0) / 2.0);
    let arrow = rect(end, y, 14.0, 14.0);
    g.icon("alt_arrow_right", arrow, t.text_secondary);
    end -= PAD;

    let left = r.x + PAD;
    let x = left + parts::INDENT + 4.0;
    if let Some(numbers) = &card.numbers {
        let mut all = Vec::new();
        for (label, number) in LABELS.into_iter().map(lang::get).zip(numbers) {
            // Kept free for a long one, so that nothing moves with the numbers.
            let texts = [(label, LABEL), ("8888 FPS", NUMBER), (number, NUMBER)]; // lang: no
            let wide = texts.map(|(text, font)| g.text_width(text, font).ceil() + 1.0);
            all.push((label, number, wide.into_iter().fold(0.0, f32::max)));
        }
        const APART: f32 = 20.0;
        let room =
            |all: &[(&str, &String, f32)]| end - x - all.iter().map(|n| n.2 + APART).sum::<f32>();
        if room(&all) < NAME_MIN {
            all.remove(1);
        }
        for (label, number, w) in all.into_iter().rev() {
            let line = |y: f32, h: f32| rect(end - w, r.y + y, w, h);
            g.text(
                label,
                line(8.0, 16.0),
                LABEL,
                t.text_secondary,
                Align::Right,
            );
            g.text(number, line(24.0, 20.0), NUMBER, t.text, Align::Right);
            end -= w + APART;
        }
    }

    let w = (end - x).max(0.0);
    let icon = rect(left, r.y, parts::INDENT, r.h);
    parts::app(
        g,
        ui,
        icon,
        (card.app, &card.path, ""),
        (parts::NAME, t.text),
        t,
    );
    // Why there is no number is worth a part of the words. The time is there as a whole or not at all,
    // and so are the stutters after it.
    let mut fits = |text: &str| g.text_width(text, LABEL).ceil() <= w;
    let whole = format!("{}{}", card.note, card.more);
    let note = match (fits(&whole), card.numbers.is_none() || fits(&card.note)) {
        (true, _) => &whole,
        (_, true) => &card.note,
        _ => "",
    };
    // Two lines of words leave the name a little less.
    let (name, words) = match g.text_width(note, LABEL).ceil() <= w {
        true => ((7.0, 20.0), (27.0, 16.0)),
        false => ((2.0, 20.0), (18.0, 32.0)),
    };
    let line = |(y, h): (f32, f32)| rect(x, r.y + y, w, h);
    let ink = t.text_secondary;
    g.text(&card.name, line(name), parts::NAME, t.text, Align::Left);
    parts::lines(g, note, line(words), LABEL, ink);
    ui.add(Widget {
        action: OPEN,
        value: card.said.clone(),
        ..Widget::new(
            OPEN,
            Role::Button,
            r,
            tf!("{name}, open details", name = card.name),
        )
    });
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use super::*;
    use crate::frames::{Play, Sec, Sum};
    use crate::model::ProcKey;
    use crate::ui::gallery::{desk, APPS};
    use crate::ui::monitor::tests::{open, row, tick, T0};
    use crate::ui::monitor::{View, GRAPH, LIVE};
    use crate::ui::theme::{resolve, Accent, Mode};
    use crate::ui::timebar::Range;
    use crate::ui::widgets::{Event, SEARCH_ID};

    const GAME: u32 = 2;
    const LONG: u32 = 12;

    fn play(shared: &Shared, app: u32, mins: u64) {
        let mut sum = Sum::default();
        sum.add(138, 1e6, 1e6 / 92.0);
        let since = Instant::now().checked_sub(Duration::from_secs(mins * 60));
        *lock(&shared.play) = since.map(|since| Play {
            app,
            key: ProcKey { pid: 8, start: 1 },
            since,
            left: None,
            sum,
            stutters: Default::default(),
        });
        *lock(&shared.frames) = Live::Now(Sec {
            app,
            frames: 144,
            us: 1_000_000,
            slow_us: 12_500,
        });
    }

    fn stuttered(shared: &Shared, count: u32) {
        let mut play = lock(&shared.play);
        play.as_mut().unwrap().stutters.count = count;
    }

    fn gpu(shared: &Arc<Shared>) -> Monitor {
        let mut m = Monitor::new(shared.clone());
        open(&mut m, Measure::Gpu);
        m
    }

    /// The widgets of the page in `w` by 800.
    fn drawn(m: &mut Monitor, w: f32) -> Ui {
        let t = resolve(Mode::Dark, Accent::Teal);
        let mut g = Gfx::offscreen(w as u32, 800, 96.0).unwrap();
        let mut ui = Ui::default();
        g.begin(t.bg_top);
        ui.begin();
        m.draw(&mut g, &mut ui, rect(0.0, 0.0, w, 800.0), &t);
        assert!(!g.end());
        ui
    }

    fn said(m: &mut Monitor) -> Option<String> {
        drawn(m, 800.0).get(OPEN).map(|w| w.value.clone())
    }

    #[test]
    fn it_is_there_while_a_game_is_played_and_only_for_now() {
        let shared = desk(true);
        let mut m = gpu(&shared);
        assert_eq!((said(&mut m), m.layout.game.h), (None, 0.0));
        let list = m.layout.list;

        play(&shared, GAME, 24);
        assert!(super::tick(&mut m));
        let want = "Now 144 FPS, average 138 FPS, slowest 1% 92 FPS. Playing for 24 min";
        assert_eq!(said(&mut m).as_deref(), Some(want));
        assert_eq!(m.layout.list.y, list.y + STEP);
        // The same again is nothing new.
        assert!(!super::tick(&mut m));

        let live = m.view;
        let pinned = Some(T0 + 200);
        let range = Range::Fixed(T0, T0 + 100);
        for (view, there) in [
            (View { pinned, ..live }, false),
            (View { range, ..live }, false),
            (
                View {
                    device: Some(3),
                    ..live
                },
                true,
            ),
            (
                View {
                    measure: Measure::Cpu,
                    ..live
                },
                false,
            ),
            (live, true),
        ] {
            m.set_view(view);
            assert_eq!(said(&mut m).is_some(), there, "{view:?}");
        }
        assert_eq!(m.view.range, LIVE);

        // How often it stuttered follows the time.
        for (n, words) in [(1, "24 min, 1 stutter"), (12, "24 min, 12 stutters")] {
            stuttered(&shared, n);
            assert!(super::tick(&mut m));
            assert!(said(&mut m).unwrap().ends_with(words));
        }
        *lock(&shared.frames) = Live::Off;
        assert!(super::tick(&mut m));
        let want = "In the background, 12 stutters. Average 138 FPS, slowest 1% 92 FPS.";
        assert_eq!(said(&mut m).as_deref(), Some(want));
        stuttered(&shared, 0);

        // The user looks at us and not at the game: the figures of the play stay until it is closed.
        assert!(super::tick(&mut m));
        let text = said(&mut m).unwrap();
        assert_eq!(
            text,
            "In the background. Average 138 FPS, slowest 1% 92 FPS."
        );
        *lock(&shared.play) = None;
        assert!(super::tick(&mut m));
        assert_eq!(said(&mut m), None);
        assert_eq!(m.layout.list, list);
    }

    #[test]
    fn each_state_is_said_as_in_the_details() {
        let shared = desk(true);
        play(&shared, GAME, 0);
        let mut m = gpu(&shared);
        // A window that opens later has it at once.
        assert!(said(&mut m).unwrap().ends_with("Just started"));
        for (live, words, numbers) in [
            (Live::Waiting(GAME), "Waiting for the next frames.", true),
            (
                Live::NoFrames(GAME),
                "This game does not tell its frame rate.",
                false,
            ),
            (
                Live::Failed(GAME, "Why.".into()),
                "The frame rate cannot be read. Why.",
                false,
            ),
        ] {
            *lock(&shared.frames) = live;
            tick(&mut m, row(T0 + 400, 1000));
            let text = said(&mut m).unwrap();
            assert!(text.starts_with(words), "{text}");
            let card = m.game.0.as_ref().unwrap();
            assert_eq!(card.numbers, numbers.then(|| [DASH; 3].map(String::from)));
            assert!(!text.contains("0 FPS"));
        }
    }

    #[test]
    fn a_click_opens_the_details_of_the_game() {
        let shared = desk(true);
        play(&shared, GAME, 24);
        let mut m = gpu(&shared);
        let ui = drawn(&mut m, 800.0);
        let place = |id| ui.widgets.iter().position(|w| w.id == id).unwrap();
        assert!(place(GRAPH) < place(OPEN) && place(OPEN) < place(SEARCH_ID));
        let w = ui.get(OPEN).unwrap();
        assert!(w.focusable() && w.role == Role::Button && w.rect.h >= 28.0);
        assert!(w.name.starts_with(APPS[GAME as usize - 1].0));
        assert!(m.on_event(&Event::Action(w.action)));
        assert_eq!(m.commands, [Cmd::Open(Panel::App(GAME))]);
    }

    /// The states, in both themes, narrow and large. For `gallery_monitor_visual`.
    pub(crate) fn pictures() {
        use crate::ui::gallery::{frame, frame_with, themes, Front, DEFAULT, SMALLEST};
        use crate::ui::monitor::tests::contrast;
        use crate::ui::screens::Page;
        let shot = |name: &str, m: &mut Monitor, size, zoom, t: &Theme| {
            frame(
                &format!("game-{name}"),
                Page::Monitor,
                m,
                None,
                size,
                zoom,
                t,
            );
        };
        for (theme, t) in themes() {
            let shared = desk(true);
            play(&shared, GAME, 24);
            let mut m = gpu(&shared);
            shot(&format!("smooth-{theme}"), &mut m, SMALLEST, 100, &t);
            stuttered(&shared, 12);
            super::tick(&mut m);
            shot(&format!("now-{theme}"), &mut m, DEFAULT, 100, &t);
            shot(&format!("now-{theme}-150"), &mut m, DEFAULT, 150, &t);
            shot(&format!("small-{theme}"), &mut m, SMALLEST, 100, &t);
            shot(&format!("small-{theme}-150"), &mut m, SMALLEST, 150, &t);
            shot(&format!("narrow-{theme}"), &mut m, (480.0, 700.0), 100, &t);
            shot(&format!("tiny-{theme}"), &mut m, (380.0, 700.0), 100, &t);
            let front = Front {
                hot: Some(OPEN),
                ..Front::default()
            };
            let name = format!("game-hot-{theme}");
            frame_with(&name, Page::Monitor, &mut m, None, DEFAULT, 100, &t, front);
            play(&shared, LONG, 204);
            stuttered(&shared, 112);
            super::tick(&mut m);
            shot(&format!("long-{theme}"), &mut m, SMALLEST, 100, &t);
            let why = "Task Control has to run as administrator for this.";
            for (name, live) in [
                ("waiting", Live::Waiting(GAME)),
                ("behind", Live::Off),
                ("silent", Live::NoFrames(GAME)),
                ("failed", Live::Failed(GAME, why.into())),
            ] {
                *lock(&shared.frames) = live;
                super::tick(&mut m);
                shot(&format!("{name}-{theme}"), &mut m, SMALLEST, 100, &t);
            }
        }
        let shared = desk(true);
        play(&shared, GAME, 24);
        shot("contrast", &mut gpu(&shared), SMALLEST, 100, &contrast());
    }
}
