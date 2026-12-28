//! The frame rate of the app. A card of the details panel.
//!
//! Nothing is shown of a program that is not known as a game and was never played, unless it keeps the
//! graphics card busy now: then the user can say that it is a game.

use std::time::{Duration, Instant};

use super::{Part, Seen, CARD_IDS, CARD_ID_STEP, DASH, OWNER};
use crate::alerts;
use crate::apps::{self, AppKind};
use crate::frames::{self, known, Live, Play, Pt, Sec, Sum};
use crate::lang;
use crate::model::A_GPU;
use crate::recorder::{lock, Reply};
use crate::ui::apps::unix_now;
use crate::ui::gfx::Rect;
use crate::ui::monitor::span_text;
use crate::ui::screens::Cmd;
use crate::ui::{fmt, graph};

const MARK: u32 = CARD_IDS + 12 * CARD_ID_STEP;
/// GPU use from which on the switch is offered, in 0.01%.
const DRAWS: u64 = 1000;
/// The history gets a point each minute, a little after its end.
const EVERY: Duration = Duration::from_secs(75);
const RETRY: Duration = Duration::from_secs(3);

pub(in crate::ui) const WAITING: &str = n!("Waiting for the next frames.");

#[derive(Default)]
pub(super) struct Card {
    live: Live,
    /// It is played, also while the user is elsewhere: here, for example.
    play: Option<Play>,
    /// What was found out about its stutters.
    beside: Option<String>,
    /// The user's word on it.
    marked: Option<bool>,
    /// Who else knows it as a game, and whether that was asked.
    why: Option<known::Why>,
    asked_why: bool,
    /// It has kept the graphics card busy since the panel was opened.
    draws: bool,
    /// The last hour of play.
    past: Vec<Pt>,
    asked: Option<u64>,
    /// The history was asked for once, and when it is asked for again.
    begun: bool,
    next: Option<Instant>,
}

/// This app is meant by `live`.
fn about(live: &Live, app: u32) -> bool {
    match live {
        Live::Off => false,
        Live::Waiting(a) | Live::NoFrames(a) | Live::Failed(a, _) => *a == app,
        Live::Now(s) => s.app == app,
    }
}

fn fps(frame_us: f64) -> String {
    match frame_us > 0.0 {
        // Below 10 a step of one is much.
        true if frame_us > 100_000.0 => tf!("{fps} FPS", fps = fmt::decimal(1e6 / frame_us, 1)),
        true => tf!("{fps} FPS", fps = fmt::decimal(1e6 / frame_us, 0)),
        false => DASH.into(),
    }
}

/// Of this second, and of its slowest 1%.
pub(in crate::ui) fn now(s: &Sec) -> [String; 2] {
    let each = f64::from(s.us) / f64::from(s.frames.max(1));
    [fps(each), fps(f64::from(s.slow_us))]
}

/// The same two of a longer time.
pub(in crate::ui) fn mean(sum: &Sum) -> [String; 2] {
    sum.means().map(fps)
}

fn sum(past: &[Pt]) -> Sum {
    let mut sum = Sum::default();
    for p in past.iter().filter(|p| p.fps > 0.0) {
        sum.add(p.n, f64::from(p.n) / p.fps * 1e6, p.slow_ms * 1e3);
    }
    sum
}

/// Why a game that is played has no frame rate.
pub(in crate::ui) fn trouble(live: &Live) -> Option<String> {
    match live {
        Live::NoFrames(_) => Some(t!("This game does not tell its frame rate.").into()),
        Live::Failed(_, why) => Some(tf!("The frame rate cannot be read. {why}", why = why)),
        _ => None,
    }
}

/// "today" is left out: a time alone is of today.
fn when(from: i64, to: i64) -> String {
    let time = |t| fmt::axis_time(t, 86_400);
    let (start, end) = (time(from), time(to + 60));
    match fmt::day_start(from) == fmt::day_start(unix_now()) {
        true => tf!("{from} to {to}", from = start, to = end),
        false => {
            let day = fmt::axis_time(from, i64::MAX);
            tf!("{day}, {from} to {to}", day = day, from = start, to = end)
        }
    }
}

impl Card {
    fn is_game(&self, app: u32) -> bool {
        let seen = !self.past.is_empty() || about(&self.live, app) || self.play.is_some();
        let known = self.why.is_some_and(|w| w.sure());
        self.marked.unwrap_or(seen || known)
    }
}

impl super::Card for Card {
    fn tick(&mut self, d: &Seen) -> bool {
        let live = lock(&d.shared.frames).clone();
        let live = if about(&live, d.app) { live } else { Live::Off };
        let play = lock(&d.shared.play).filter(|p| p.app == d.app);
        let marked = frames::marked(d.shared, &d.meta.path);
        self.asked_why = self.asked_why || known::ask(d.shared, d.app, true);
        let why = known::said(d.shared, d.app).flatten();
        let draws = self.draws || {
            let live = lock(&d.shared.live);
            let gpu = live.now.iter().find(|e| e.id == d.app);
            gpu.is_some_and(|e| e.v[A_GPU] >= DRAWS)
                && apps::kind(d.meta, false) != AppKind::Windows
        };
        let new = (&live, play, marked, why, draws)
            != (&self.live, self.play, self.marked, self.why, self.draws);
        // The minute in which the play ended is the last one that is still missing.
        if matches!((&self.live, &live), (Live::Now(_), Live::Off)) {
            self.next = Some(Instant::now() + EVERY);
        }
        if play != self.play {
            let name = |app| Some(lock(&d.shared.apps).meta(app)?.name.clone());
            self.beside = play.and_then(|p| alerts::beside(&p.stutters, name));
        }
        (self.live, self.play, self.marked) = (live, play, marked);
        (self.why, self.draws) = (why, draws);

        let due = !self.begun || self.next.is_some_and(|t| Instant::now() >= t);
        let never = apps::kind(d.meta, false) == AppKind::Windows;
        if self.asked.is_none() && due && !never {
            // Without a process it was last played when that ended.
            let to = match d.procs.is_empty() && d.meta.last_seen > 0 {
                true => d.meta.last_seen + 60,
                false => i64::MAX,
            };
            let app = d.app;
            let job = move |db: &mut crate::db::Db| {
                let past = frames::history(db.conn(), app, to)?;
                Ok(Reply::Frames(past))
            };
            self.asked = d.shared.ask_db(OWNER, Box::new(job));
            self.begun = true;
            // While nothing is played, nothing is added.
            let playing = matches!(self.live, Live::Now(_) | Live::Waiting(_));
            self.next = playing.then(|| Instant::now() + EVERY);
        }
        new
    }

    fn parts(&self, d: &Seen) -> Vec<Part> {
        let game = self.is_game(d.app);
        if !game && !self.draws && self.marked.is_none() {
            return Vec::new();
        }
        let mut out = vec![Part::Head(t!("Frame rate").into(), None)];
        let numbers = |name, [all, slow]: [String; 2]| {
            Part::Numbers(vec![(name, all), (t!("Slowest 1%"), slow)])
        };
        let note = |text: &str| Part::Words(text.into(), true);
        match &self.live {
            Live::Now(s) => out.push(numbers(t!("Now"), now(s))),
            Live::Waiting(_) => {
                out.push(numbers(t!("Now"), [DASH.into(), DASH.into()]));
                out.push(note(lang::get(WAITING)));
            }
            live @ (Live::NoFrames(_) | Live::Failed(..)) => {
                out.extend(trouble(live).map(|text| Part::Words(text, false)));
            }
            Live::Off if !self.past.is_empty() => {
                out.push(numbers(t!("Average"), mean(&sum(&self.past))));
            }
            Live::Off => match &self.play {
                Some(play) if game => out.push(numbers(t!("Average"), mean(&play.sum))),
                _ if game => out.push(note(t!("Measured from the next time this is in front."))),
                _ => {}
            },
        }
        let stutters = self.play.map(|p| p.stutters);
        if let Some(play) = stutters.filter(|p| p.count > 0 && game) {
            let mut text = tn!(
                n = play.count,
                "{n} stutter in {time}, the longest {ms} ms.",
                "{n} stutters in {time}, the longest {ms} ms.",
                time = span_text(play.secs.max(60).into()),
                ms = play.longest_ms
            );
            if let Some(beside) = &self.beside {
                text = format!("{text} {beside}");
            }
            out.push(Part::Words(text, false));
        }
        if let (Some(first), Some(last), true) =
            (self.past.first(), self.past.last(), self.past.len() > 1)
        {
            let pts = self.past.iter().map(|p| graph::Pt {
                t: p.t,
                avg: p.fps,
                peak: p.fps,
                n: 60,
            });
            let time = when(first.t, last.t);
            let [all, slow] = mean(&sum(&self.past));
            let said = tf!(
                "Frame rate from {time}: {all}, slowest 1% {slow}",
                time = time,
                all = all,
                slow = slow
            );
            out.push(Part::Chart(pts.collect(), said));
            let most = self.past.iter().map(|p| p.fps).fold(0.0, f64::max);
            out.push(note(&tf!(
                "{time}, up to {most} FPS. Generated frames count too.",
                time = time,
                most = fmt::decimal(most, 0)
            )));
        }
        out.push(Part::Switch(MARK, t!("This is a game"), game, true));
        // The user needs no reason for what they have said themselves.
        if let (Some(why), true, None) = (self.why, game, self.marked) {
            out.push(note(why.text()));
        }
        out
    }

    fn action(&mut self, a: u32, _at: Rect, d: &Seen, _out: &mut Vec<Cmd>) -> bool {
        if a != MARK {
            return false;
        }
        let game = !self.is_game(d.app);
        frames::mark(d.shared, &d.meta.path, game);
        self.marked = Some(game);
        true
    }

    fn reply(&mut self, id: u64, r: &Reply) -> bool {
        if self.asked != Some(id) {
            return false;
        }
        self.asked = None;
        match r {
            Reply::Frames(past) => self.past.clone_from(past),
            // The file may still be opening.
            _ => self.next = Some(Instant::now() + RETRY),
        }
        true
    }
}

/// A card with an hour of play, for pictures.
#[cfg(test)]
pub(super) fn pretend() -> Card {
    let end = unix_now() / 60 * 60;
    let past = (0..60).map(|i| {
        let wave = f64::from(i * i % 37) - 18.0;
        // A menu, a few heavy scenes, and a break.
        let fps = match i {
            0..5 => 230.0,
            30..36 => 88.0 + wave,
            _ => 140.0 + wave,
        };
        Pt {
            t: end - i64::from(66 - i - 6 * i32::from(i > 40)) * 60,
            n: (fps * 60.0) as u32,
            fps,
            slow_ms: 1700.0 / fps,
        }
    });
    Card {
        past: past.collect(),
        begun: true,
        ..Card::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::AppMeta;
    use crate::control::State;
    use crate::hitch::{Blame, Summary, What};
    use crate::model::{Entry, ProcKey};
    use crate::recorder::Shared;
    use crate::ui::details::Card as _;
    use std::sync::Arc;

    const PATH: &str = r"D:\Games\Harbor\harbor.exe";

    struct Panel {
        shared: Arc<Shared>,
        meta: AppMeta,
        card: Card,
    }

    impl Panel {
        fn new() -> Panel {
            let meta = AppMeta {
                path: PATH.into(),
                ..AppMeta::default()
            };
            Panel {
                shared: Shared::new(None),
                meta,
                card: Card::default(),
            }
        }

        fn with<T>(&mut self, f: impl FnOnce(&mut Card, &Seen) -> T) -> T {
            let state = State::default();
            let seen = Seen {
                shared: &self.shared,
                app: 1,
                meta: &self.meta,
                state: &state,
                guards: (None, None),
                procs: &[ProcKey { pid: 100, start: 1 }],
            };
            f(&mut self.card, &seen)
        }

        fn live(&mut self, live: Live) -> bool {
            *lock(&self.shared.frames) = live;
            self.with(|c, d| c.tick(d))
        }

        /// What the card says, and whether its switch is on.
        fn said(&mut self) -> (Vec<String>, Option<bool>) {
            let mut on = None;
            let mut out = Vec::new();
            for part in self.with(|c, d| c.parts(d)) {
                match part {
                    Part::Head(s, _) | Part::Words(s, _) | Part::Chart(_, s) => out.push(s),
                    Part::Numbers(all) => {
                        out.extend(all.iter().map(|n| format!("{} {}", n.0, n.1)))
                    }
                    Part::Switch(_, _, is, _) => on = Some(is),
                    _ => panic!("another part"),
                }
            }
            (out, on)
        }
    }

    fn sec(app: u32) -> Sec {
        Sec {
            app,
            frames: 144,
            us: 1_000_000,
            slow_us: 12_500,
        }
    }

    #[test]
    fn nothing_is_said_of_a_program_that_is_no_game() {
        let mut p = Panel::new();
        assert!(!p.live(Live::Off));
        assert_eq!(p.said(), (vec![], None));
        // Nor when another one is played.
        assert!(!p.live(Live::Now(sec(2))));
        assert_eq!(p.said(), (vec![], None));
        // It keeps the graphics card busy, so it can be one: that is asked, and stays asked.
        let mut e = Entry {
            id: 1,
            ..Entry::default()
        };
        e.v[A_GPU] = DRAWS;
        lock(&p.shared.live).now = vec![e];
        assert!(p.live(Live::Off));
        assert_eq!(p.said(), (vec!["Frame rate".into()], Some(false)));
        lock(&p.shared.live).now.clear();
        assert!(!p.live(Live::Off));
        assert_eq!(p.said().1, Some(false));
    }

    #[test]
    fn each_state_is_said_and_unknown_is_no_number() {
        let mut p = Panel::new();
        assert!(p.live(Live::Now(sec(1))));
        let (said, on) = p.said();
        assert_eq!(said, ["Frame rate", "Now 144 FPS", "Slowest 1% 80 FPS"]);
        assert_eq!(on, Some(true));
        p.live(Live::Waiting(1));
        assert_eq!(p.said().0[1], format!("Now {DASH}"));
        p.live(Live::NoFrames(1));
        assert_eq!(p.said().0[1], "This game does not tell its frame rate.");
        p.live(Live::Failed(1, "Why.".into()));
        assert_eq!(p.said().0[1], "The frame rate cannot be read. Why.");
        assert!(p.said().0.iter().all(|s| !s.contains("0 FPS")));
    }

    #[test]
    fn the_user_decides_what_a_game_is() {
        let mut p = Panel::new();
        p.live(Live::Now(sec(1)));
        let press = |p: &mut Panel| {
            let mut out = Vec::new();
            p.with(|c, d| c.action(MARK, Rect::default(), d, &mut out))
        };
        assert!(press(&mut p));
        assert_eq!(frames::marked(&p.shared, PATH), Some(false));
        p.live(Live::Off);
        // It can be taken back, and says what happens then.
        assert_eq!(p.said().1, Some(false));
        assert!(press(&mut p));
        assert_eq!(frames::marked(&p.shared, PATH), Some(true));
        let (said, on) = p.said();
        assert_eq!((said[1].contains("next time"), on), (true, Some(true)));
        assert!(!p.with(|c, d| c.action(MARK + 1, Rect::default(), d, &mut Vec::new())));
    }

    /// The user looks at this while the game goes on behind it.
    #[test]
    fn a_game_stays_one_while_the_user_is_here() {
        let mut p = Panel::new();
        let mut sum = Sum::default();
        sum.add(120, 1e6, 12_500.0);
        *lock(&p.shared.play) = Some(Play {
            app: 1,
            key: ProcKey { pid: 100, start: 1 },
            since: Instant::now(),
            left: Some(Instant::now()),
            sum,
            stutters: Default::default(),
        });
        assert!(p.live(Live::Off));
        let (said, on) = p.said();
        assert_eq!(said, ["Frame rate", "Average 120 FPS", "Slowest 1% 80 FPS"]);
        assert_eq!(on, Some(true));
        *lock(&p.shared.play) = None;
        assert!(p.live(Live::Off));
        assert_eq!(p.said(), (vec![], None));
    }

    #[test]
    fn stutters_are_said_with_what_was_found() {
        let mut p = Panel::new();
        let drive = {
            let mut apps = lock(&p.shared.apps);
            apps.intern(PATH);
            apps.intern(r"D:\nowhere\Cloud Drive.exe")
        };
        let blame = Some(Blame {
            what: What::Disk(drive),
            hits: 9,
            of: 12,
            calm: 400,
        });
        for (count, blame, lasting, want) in [
            (0, None, Some(What::Vram), None),
            (1, None, None, Some("1 stutter in 24 min, the longest 180 ms.")),
            (
                12,
                blame,
                None,
                Some(
                    "12 stutters in 24 min, the longest 180 ms. 9 of them came while Cloud Drive \
                     used the disk.",
                ),
            ),
            (
                12,
                None,
                Some(What::Vram),
                Some(
                    "12 stutters in 24 min, the longest 180 ms. The graphics memory was full nearly \
                     the whole time.",
                ),
            ),
        ] {
            let stutters = Summary {
                secs: 24 * 60 + 5,
                count,
                longest_ms: 180,
                worst: None,
                blame,
                lasting,
            };
            *lock(&p.shared.play) = Some(Play {
                app: 1,
                key: ProcKey { pid: 100, start: 1 },
                since: Instant::now(),
                left: None,
                sum: Sum::default(),
                stutters,
            });
            // While it is played, and while the user is here.
            for live in [Live::Now(sec(1)), Live::Off] {
                p.live(live);
                let said = p.said().0.into_iter().find(|s| s.contains("stutter"));
                assert_eq!(said.as_deref(), want);
            }
        }
    }

    #[test]
    fn a_known_game_is_one_before_it_is_played() {
        let mut p = Panel::new();
        let (tx, jobs) = std::sync::mpsc::channel();
        p.shared.control.set(tx).unwrap();
        p.live(Live::Off);
        p.live(Live::Off);
        // Asked once.
        assert_eq!(jobs.try_iter().count(), 1);
        assert_eq!(p.said(), (vec![], None));
        known::answer(&p.shared, 1, Some(known::Why::Windows));
        assert!(p.live(Live::Off));
        let (said, on) = p.said();
        let next = "Measured from the next time this is in front.";
        let why = "Windows knows this as a game.";
        assert_eq!(said, ["Frame rate", next, why]);
        assert_eq!(on, Some(true));
        // Switched off it is a "no", and no reason is given for that.
        assert!(p.with(|c, d| c.action(MARK, Rect::default(), d, &mut Vec::new())));
        assert_eq!(frames::marked(&p.shared, PATH), Some(false));
        assert_eq!(p.said(), (vec!["Frame rate".into()], Some(false)));
        // Only a hint: it is one once it is played.
        lock(&p.shared.settings).clear();
        known::answer(&p.shared, 1, Some(known::Why::Steam));
        p.live(Live::Off);
        assert_eq!(p.said(), (vec![], None));
        p.live(Live::Now(sec(1)));
        assert_eq!(p.said().0.last().unwrap(), "Installed by Steam.");
    }

    #[test]
    fn the_past_counts_by_the_time_that_was_played() {
        let mut p = Panel::new();
        // A minute at 60 and one of which only half was played, at 120.
        let pt = |t, n, fps, slow_ms| Pt { t, n, fps, slow_ms };
        let t = 1_800_000_000;
        let past = vec![pt(t, 3600, 60.0, 25.0), pt(t + 60, 3600, 120.0, 10.0)];
        p.card.asked = Some(5);
        assert!(!p.card.reply(4, &Reply::Failed));
        assert!(p.card.reply(5, &Reply::Frames(past)));
        let (said, on) = p.said();
        assert_eq!(&said[1..3], ["Average 80 FPS", "Slowest 1% 50 FPS"]);
        assert!(said[3].starts_with("Frame rate from "), "{}", said[3]);
        assert_eq!(on, Some(true));
        // No answer: asked again soon, and what was known stays.
        p.card.asked = Some(6);
        assert!(p.card.reply(6, &Reply::Failed));
        assert!(p.card.next.is_some() && !p.card.past.is_empty());
    }
}
