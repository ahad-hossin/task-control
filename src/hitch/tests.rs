//! Made-up plays. The thresholds in `hitch` were tried here; whether they fit what people feel can
//! only be seen in real games.

use std::collections::HashMap;

use super::*;
use crate::model::{Entry, SysVals};
use crate::pack;

/// Any time will do.
const T0: i64 = 1_790_553_600;
const FPS60: u32 = 16_667;
/// Every kind is known.
const KNOWN: [bool; KINDS] = [true; KINDS];

/// A play, frame by frame.
struct Game {
    hitches: Hitches,
    /// Time in us since `T0`, up to which there are frames.
    at: i64,
    waiting: Vec<Frame>,
    marks: Marks,
    second: i64,
    /// What is busy.
    busy: Vec<What>,
}

impl Game {
    fn new() -> Game {
        Game {
            hitches: Hitches::new(T0 * 1000),
            at: 0,
            waiting: Vec::new(),
            marks: Marks::default(),
            second: 0,
            busy: Vec::new(),
        }
    }

    /// One that runs well for longer than the time in which nothing counts.
    fn warm() -> Game {
        let mut game = Game::new();
        game.play(70, FPS60);
        game
    }

    fn frame(&mut self, us: u32) {
        self.at += i64::from(us);
        self.waiting.push((T0 * 1000 + self.at / 1000, us));
        self.ticks();
    }

    /// No picture for so long, and none that is reported as a long one.
    fn gap(&mut self, us: i64) {
        self.at += us;
        self.ticks();
    }

    fn ticks(&mut self) {
        while self.at >= (self.second + 1) * 1_000_000 {
            self.second += 1;
            let now = (T0 + self.second) * 1000;
            let frames = std::mem::take(&mut self.waiting);
            self.hitches.frames(now, self.marks, &frames);
            self.marks = Marks::default();
            let signals = Signals {
                known: KNOWN,
                all: self.busy.clone(),
            };
            self.hitches.second(T0 + self.second - 1, signals);
        }
    }

    fn play(&mut self, secs: i64, us: u32) -> &mut Game {
        let to = self.at + secs * 1_000_000;
        while self.at < to {
            self.frame(us);
        }
        self
    }

    fn count(&mut self) -> u32 {
        let usual = self.waiting.last().map_or(FPS60, |f| f.1.min(40_000));
        self.play(6, usual);
        self.hitches.summary().count
    }
}

#[test]
fn a_single_long_frame_is_found() {
    for (usual, long, found) in [
        (FPS60, 50_000, 1),
        (6_944, 45_000, 1),
        // One picture was left out, which nobody sees.
        (FPS60, 33_333, 0),
        (6_944, 13_888, 0),
        // More than twice as long, but only a little longer.
        (6_944, 30_000, 0),
        // 10 FPS is slow, and so is this.
        (100_000, 200_000, 0),
        (100_000, 260_000, 1),
    ] {
        let mut game = Game::new();
        game.play(70, usual).frame(long);
        game.play(6, usual);
        let sum = game.hitches.summary();
        assert_eq!(sum.count, found, "{long} among {usual}");
        assert_eq!(sum.longest_ms, found * (long / 1000));
        let at = T0 + 70;
        let worst = sum.worst.map(|w| (w.count, (w.from - at).abs() <= 1));
        assert_eq!(worst, (found > 0).then_some((1, true)));
    }
}

#[test]
fn long_frames_within_a_second_are_one_stutter() {
    let mut game = Game::warm();
    for long in [60_000, 180_000, 70_000] {
        game.frame(long);
        for _ in 0..12 {
            game.frame(FPS60);
        }
    }
    game.play(5, FPS60);
    game.frame(90_000);
    assert_eq!(game.count(), 2);
    assert_eq!(game.hitches.summary().longest_ms, 180);
}

#[test]
fn what_is_no_stutter_stays_silent() {
    type Script = fn(&mut Game);
    let all: [(&str, Script); 14] = [
        ("steady 30", |g| {
            g.play(60, 33_333);
        }),
        ("60 to 30 and back, again and again", |g| {
            for _ in 0..20 {
                g.play(3, 33_333).play(3, FPS60);
            }
        }),
        ("down to 20 with a long picture between", |g| {
            g.frame(90_000);
            g.play(10, 50_000).play(10, FPS60);
        }),
        ("16 and 50 in turn", |g| {
            for _ in 0..600 {
                g.frame(16_000);
                g.frame(50_000);
            }
        }),
        ("every tenth picture is long", |g| {
            // The first ones are found, as nobody knows yet what follows.
            for i in 0..3000 {
                g.frame(if i % 10 == 9 { 60_000 } else { FPS60 });
            }
            assert!(g.hitches.summary().count <= 1);
            g.hitches.sum.count = 0;
        }),
        ("loading", |g| {
            for us in [90_000, 400_000, 1_500_000, 300_000, 700_000, 120_000] {
                g.frame(us);
            }
            g.play(20, FPS60);
        }),
        ("a stop of 1.2 s", |g| g.frame(1_200_000)),
        ("a gap without a picture", |g| {
            g.gap(4_000_000);
            g.play(5, FPS60);
        }),
        ("a long picture right after a gap", |g| {
            g.gap(4_000_000);
            g.play(1, FPS60).frame(200_000);
        }),
        ("lost events", |g| {
            g.play(1, FPS60);
            g.marks.lost = true;
            g.frame(120_000);
        }),
        ("another swap chain", |g| {
            g.play(1, FPS60);
            g.marks.other_chain = true;
            g.frame(120_000);
        }),
        ("Alt+Tab, just before", |g| {
            g.play(1, FPS60).frame(120_000);
            g.play(2, FPS60);
            g.marks.away = true;
        }),
        ("Alt+Tab, just after", |g| {
            g.marks.away = true;
            g.play(3, FPS60).frame(120_000);
        }),
        (
            "a menu with a limit of 30 and a long picture before it",
            |g| {
                g.frame(150_000);
                g.play(8, 33_333);
            },
        ),
    ];
    for (name, script) in all {
        let mut game = Game::warm();
        script(&mut game);
        assert_eq!(game.count(), 0, "{name}");
    }
    let mut first = Game::new();
    for _ in 0..11 {
        first.play(5, FPS60).frame(150_000);
    }
    assert_eq!(first.count(), 0, "the first minute");
}

#[test]
fn the_worst_ten_minutes_and_the_time_played() {
    let mut game = Game::warm();
    let every = |game: &mut Game, secs: i64, n: usize| {
        for _ in 0..n {
            game.play(secs, FPS60).frame(80_000);
        }
    };
    every(&mut game, 200, 9);
    let from = T0 + game.second;
    every(&mut game, 40, 12);
    let to = T0 + game.second;
    every(&mut game, 200, 9);
    game.play(6, FPS60);
    game.marks.away = true;
    game.play(1, FPS60);
    let sum = game.hitches.summary();
    let worst = sum.worst.unwrap();
    assert_eq!(sum.count, 30);
    // Two of those before are in the same ten minutes.
    assert!((12..=15).contains(&worst.count), "{worst:?}");
    assert!(worst.from <= from + 41 && worst.from > from - 600);
    assert!((worst.to - to).abs() <= 1, "{worst:?} {to}");
    assert_eq!(i64::from(sum.secs), game.second - 1);
}

// ----- What was there at the same time -----

/// Plays `secs` seconds, and stutters at the times in `at`. `busy` says what is there.
fn beside(secs: i64, at: &[i64], busy: impl Fn(i64) -> Vec<What>) -> Summary {
    let mut game = Game::warm();
    let from = game.second;
    while game.second - from < secs {
        let t = game.second - from;
        game.busy = busy(t);
        if at.contains(&t) {
            // In the middle of the second.
            game.play(0, FPS60);
            while game.at % 1_000_000 < 400_000 {
                game.frame(FPS60);
            }
            game.frame(120_000);
        }
        while game.second - from == t {
            game.frame(FPS60);
        }
    }
    game.busy.clear();
    game.play(6, FPS60);
    game.hitches.summary()
}

const DRIVE: What = What::Disk(7);
/// Fourteen stutters, a minute apart.
fn often() -> Vec<i64> {
    (1..=14).map(|i| i * 60).collect()
}

#[test]
fn an_app_that_is_there_when_it_stutters_is_named() {
    let at = often();
    // At nine of them, and at 4% of the other time.
    let sum = beside(900, &at, |t| {
        let with = t % 60 == 0 && t <= 540;
        let by_chance = t % 25 == 7;
        let mut busy = vec![What::Cpu(3)]; // all the time
        busy.extend((with || by_chance).then_some(DRIVE));
        busy
    });
    assert_eq!(sum.count, 14);
    let blame = sum.blame.expect("it was not found");
    assert_eq!((blame.what, blame.hits, blame.of), (DRIVE, 9, 14));
    assert!((350..450).contains(&blame.calm), "{blame:?}");
    assert_eq!(blame.what.app(), Some(7));
}

#[test]
fn what_is_always_there_or_by_luck_is_not_named() {
    let at = often();
    assert_eq!(beside(900, &at, |_| vec![DRIVE, What::Vram]).blame, None);
    // One long backup in a bad quarter of an hour, and an hour that is fine.
    let backup = |t: i64| {
        let runs = (30..900).contains(&t);
        runs.then_some(DRIVE).into_iter().collect()
    };
    let sum = beside(3600, &at, backup);
    assert_eq!((sum.count, sum.blame), (14, None));
    // Five of eight, and a fifth of the other time.
    let some = |t: i64| {
        let with = [60, 120, 180, 240, 300].contains(&t) || t % 60 != 0 && t % 5 == 2;
        with.then_some(DRIVE).into_iter().collect()
    };
    let sum = beside(520, &at[..8], some);
    assert_eq!((sum.count, sum.blame), (8, None));
    // Too few to say anything.
    let all = |t: i64| (t % 60 == 0).then_some(DRIVE).into_iter().collect();
    assert_eq!(beside(480, &at[..7], all).blame, None);
    assert!(beside(520, &at[..8], all).blame.is_some());
}

#[test]
fn what_lasts_is_a_fact_if_nothing_is_blamed() {
    let at = often();
    let lasting = |busy: &dyn Fn(i64) -> Vec<What>| {
        let sum = beside(900, &at, busy);
        (sum.blame.map(|b| b.what), sum.lasting)
    };
    // The likeliest first, and an app is never among them.
    let all = |_| vec![DRIVE, What::HotGpu, What::Memory, What::Vram];
    assert_eq!(lasting(&all), (None, Some(What::Vram)));
    assert_eq!(lasting(&|_| vec![DRIVE, What::GameDisk]), (None, None));
    let part = |of: i64| move |t: i64| Vec::from_iter((t % 100 < of).then_some(What::HotCpu));
    assert_eq!(lasting(&part(85)), (None, Some(What::HotCpu)));
    assert_eq!(lasting(&part(75)), (None, None));
    // What fits better goes before it.
    let named = |t: i64| {
        let mut busy = vec![What::Memory];
        busy.extend((t % 60 == 0).then_some(DRIVE));
        busy
    };
    assert_eq!(lasting(&named), (Some(DRIVE), None));
    // Not after a few seconds.
    let mut game = Game::warm();
    game.busy = vec![What::Vram];
    game.play(40, FPS60);
    assert_eq!(game.hitches.summary().lasting, None);
    game.play(40, FPS60);
    assert_eq!(game.hitches.summary().lasting, Some(What::Vram));
}

#[test]
fn stutters_are_found_after_the_clock_was_set_back() {
    let mut game = Game::warm();
    game.busy = vec![What::Vram];
    game.play(5, FPS60);
    // An hour back, in the middle of the play.
    let hour = 3_600_000_000;
    game.at -= hour;
    game.second -= hour / 1_000_000;
    game.play(10, FPS60).frame(120_000);
    game.play(1, FPS60);
    assert_eq!(game.count(), 1);
}

#[test]
fn a_kind_that_is_not_known_is_not_counted() {
    let mut tally = Tally::default();
    let card = What::Gpu(4);
    for t in 0..2000 {
        let stutters = u32::from(t % 100 == 0);
        let mut now = Signals {
            known: KNOWN,
            all: Vec::new(),
        };
        // Every second stutter cannot be compared.
        if t % 200 < 100 {
            now.all.extend((stutters > 0).then_some(card));
        } else {
            now.known[card.kind()] = false;
        }
        tally.second(t, &now, stutters);
    }
    let blame = tally.blame().unwrap();
    assert_eq!((blame.what, blame.hits, blame.of), (card, 10, 10));
    assert_eq!(tally.known[card.kind()], (10, 990));
    assert_eq!(tally.known[DRIVE.kind()], (20, 1980));
}

#[test]
fn chances() {
    // As a table of the binomial distribution has them.
    for (n, k, p, chance) in [
        (8, 5, 0.2, 0.01041),
        (14, 9, 0.04, 4.366e-10),
        (10, 10, 0.5, 9.766e-4),
        (20, 15, 0.5, 0.02069),
    ] {
        let is = ln_luck(n, k, p).exp();
        assert!((is / chance - 1.0).abs() < 0.01, "{n} {k} {p}: {is}");
    }
    assert!(ln_luck(5000, 4000, 0.001).is_finite());
}

#[test]
fn nothing_grows_without_end() {
    let mut h = Hitches::new(0);
    let mut end = 0;
    for t in 0..4000 {
        let mut frames = Vec::new();
        for i in 0..40 {
            let us = if i == 20 && t % 2 == 0 {
                220_000
            } else {
                20_000
            };
            end += i64::from(us / 1000);
            frames.push((end, us));
        }
        h.frames(end, Marks::default(), &frames);
        let apps = (0..40).map(|i| What::Cpu(t as u32 * 7 + i)).collect();
        let signals = Signals {
            known: KNOWN,
            all: apps,
        };
        h.second(end / 1000, signals);
    }
    assert!(h.summary().count > 900);
    assert!(h.tally.all.len() <= MOST_SIGNALS && h.tally.gone > 0);
    assert!(h.slots.len() <= MOST_SLOTS && h.open.len() <= MOST_SLOTS);
    assert!(h.recent.len() <= MOST_RECENT && h.row.0.len() <= BEFORE + AFTER);
    // Seconds that never come, times that make no sense and a clock that is set.
    for i in 0..5000 {
        h.frames(
            -i * 9_000,
            Marks {
                away: true,
                ..Marks::default()
            },
            &[(i * 77_777, 900_000), (-i, 30)],
        );
        if i % 50 == 0 {
            h.second(-i * 100, Signals::default());
        }
    }
    assert!(h.slots.len() <= MOST_SLOTS && h.open.len() <= MOST_SLOTS);
    assert!(h.away.len() <= MOST_SLOTS && h.recent.len() <= MOST_RECENT);
}

#[test]
fn signals_of_a_second() {
    let app = |id, of: &[(usize, u64)]| {
        let mut e = Entry {
            id,
            ..Entry::default()
        };
        of.iter().for_each(|(i, v)| e.v[*i] = *v);
        e.mask = of.iter().fold(0, |m, f| m | 1 << f.0);
        e
    };
    let cur = [
        app(1, &[(A_CPU, 7000), (A_GPU, 9900), (A_DISK_R, 30 * MB)]), // the game
        app(2, &[(A_CPU, 1240), (A_DISK_R, 5 * MB), (A_DISK_W, 16 * MB)]),
        app(3, &[(A_CPU, 900), (A_GPU, 1000), (A_DISK_R, 19 * MB)]),
    ];
    let dev = |used: u64, temp: u64| {
        let card = app(9, &[(D_VRAM, used), (D_VRAM_TOTAL, 1000), (D_TEMP, temp)]);
        let disk = app(8, &[(D_TEMP, 990)]);
        pack::encode(&[disk, card], true)
    };
    let mut sys = SysVals::default();
    (sys.v[S_DISK_ACT], sys.v[S_CPU_TEMP]) = (Some(8000), Some(979));
    (sys.v[S_MEM], sys.v[S_MEM_TOTAL]) = (Some(951), Some(1000));
    let (apps, some, none) = (HashMap::new(), dev(950, 930), dev(949, 929));
    let of = |sys: &SysVals, dev: &[u8], cur: &[Entry], gpu| {
        let now = Now {
            t: 1,
            cores: 8,
            sys,
            dev,
            cur,
            apps: &apps,
            procs: &[],
            net: true,
        };
        Signals::of(&now, 1, gpu, [1000, 950])
    };
    let all = of(&sys, &some, &cur, true);
    let want = [
        What::GameDisk,
        What::Cpu(2),
        What::Disk(2),
        What::Gpu(3),
        What::Memory,
        What::Vram,
        What::HotGpu,
    ];
    assert_eq!((all.all, all.known), (want.to_vec(), KNOWN));

    (sys.v[S_DISK_ACT], sys.v[S_CPU_TEMP], sys.v[S_MEM]) = (Some(7999), Some(980), Some(950));
    let less = of(&sys, &none, &cur, false);
    assert_eq!(less.all, [What::GameDisk, What::Cpu(2), What::HotCpu]);
    assert!(!less.known[What::Gpu(0).kind()] && less.known[What::Vram.kind()]);
    // Unknown is not zero.
    let empty = of(&SysVals::default(), &[], &[], false);
    assert_eq!(empty, Signals::default());
}

// ----- Luck -----

/// A small generator, so that every run is the same.
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> f64 {
        // xorshift*, whose upper bits are good enough here.
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
    }

    /// From `a` to `b`, small ones as often as large ones.
    fn between(&mut self, a: f64, b: f64) -> f64 {
        a * (b / a).powf(self.next())
    }
}

/// Something that comes and goes: how long it is there and how long it is not, in seconds.
struct Comes {
    what: What,
    on: f64,
    off: f64,
    /// While it is there it is only busy now and then.
    flickers: f64,
    now: bool,
}

/// A play in which nothing has to do with anything. Returns what is named at the end, and how often
/// it stuttered.
fn by_luck(seed: u64) -> (Option<Blame>, u32) {
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let secs = dice.between(1200.0, 14_400.0) as i64;
    let n = dice.between(3.0, 40.0) as u32;
    let mut all: Vec<Comes> = (0..n)
        .map(|i| Comes {
            what: match (i, i % 3) {
                (0, _) => What::GameDisk,
                (1, _) => What::Vram,
                (2, _) => What::HotGpu,
                (_, 0) => What::Cpu(i),
                (_, 1) => What::Disk(i),
                _ => What::Gpu(i),
            },
            on: dice.between(1.0, 900.0),
            off: dice.between(5.0, 3000.0),
            flickers: if dice.next() < 0.5 { 0.0 } else { dice.next() },
            now: dice.next() < 0.3,
        })
        .collect();
    // The game has bad stretches of its own.
    let (calm, bad) = (dice.between(60.0, 3000.0), dice.between(3.0, 60.0));
    let (lasts, returns) = (dice.between(30.0, 900.0), dice.between(120.0, 3000.0));
    let mut heavy = false;
    let (mut tally, mut count) = (Tally::default(), 0);
    for t in 0..secs {
        let turn = if heavy { lasts } else { returns };
        heavy ^= dice.next() < 1.0 / turn;
        let stutters = dice.next() < 1.0 / if heavy { bad } else { calm };
        let mut now = Signals {
            known: KNOWN,
            all: Vec::new(),
        };
        for c in &mut all {
            let turn = if c.now { c.on } else { c.off };
            c.now ^= dice.next() < 1.0 / turn;
            now.add(c.what, c.now && dice.next() >= c.flickers);
        }
        count += u32::from(stutters);
        tally.second(t, &now, u32::from(stutters));
    }
    (tally.blame(), count)
}

#[test]
fn luck_names_almost_nobody() {
    let all: Vec<_> = (1..=1000).map(by_luck).collect();
    let told = all.iter().filter(|p| p.1 >= STUTTERS).count();
    let named: Vec<Blame> = all.iter().filter_map(|p| p.0).collect();
    println!(
        "{} names in {told} plays with stutters: {named:?}",
        named.len()
    );
    assert!(told > 500);
    // In 10,000 plays there were 12.
    assert!(named.len() <= 5, "{}", named.len());
}
