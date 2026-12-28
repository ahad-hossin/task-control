//! Whole weeks of made-up people, played through the rules and the table: how often is somebody
//! told something, and is everything found that should be? The numbers in `rules` were chosen here.

use std::collections::{HashMap, HashSet};

use rusqlite::Connection;

use super::rules::{Minute, Rules, Temp, Use, World};
use super::store::{self, put_one, Found};
use super::*;
use crate::ai::flags::tests::Temp as File;
use crate::apps::AppMeta;
use crate::events::{on_db, record, store as diary, test_writer, Event, Kind, Who};
use crate::facts::Sign;
use crate::hitch::{Blame, Summary, What, Worst};
use crate::lang::{self, Lang};
use crate::model::{Entry, ProcKey, ProcNow, Row, SysVals, A_CPU, A_DISK_W, A_MEM, A_NET_TX};
use crate::model::{S_CPU_TEMP, S_MEM, S_MEM_TOTAL};
use crate::recorder::{lock, WriterMsg};
use std::time::Instant;

const GB: u64 = 1 << 20;
const MB: u64 = 1 << 10;
/// A Monday at midnight.
const START: i64 = 1_790_553_600;

fn ready() -> Rules {
    let mut rules = Rules::default();
    rules.ready = true;
    rules
}

// ----- A made-up PC -----

/// A small generator, so that every run is the same.
struct Dice(u64);

impl Dice {
    /// `v`, up to a fifth more or less.
    fn about(&mut self, v: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        v * (80 + (self.0 >> 33) % 41) / 100
    }
}

/// What an app does in a minute: day, minute of the day, and minutes since the start.
type Script = Box<dyn Fn(i64, i64, &mut Dice) -> Option<Use>>;

struct Actor {
    app: u32,
    meta: AppMeta,
    parent: Option<u32>,
    /// It has a window whenever it runs.
    window: bool,
    script: Script,
}

/// Who is in front in this minute.
type Front = fn(i64, i64) -> Option<&'static str>;

struct Pc {
    actors: Vec<Actor>,
    cores: u32,
    total: u64,
    front: Front,
    worked: HashMap<u32, i64>,
    runs: HashSet<u32>,
}

impl World for Pc {
    fn meta(&self, app: u32) -> Option<AppMeta> {
        self.of(app).map(|a| a.meta.clone())
    }
    fn worked(&self, app: u32) -> Option<i64> {
        self.line(app)
            .filter_map(|a| self.worked.get(&a).copied())
            .max()
    }
    fn window(&self, app: u32) -> bool {
        self.line(app)
            .any(|a| self.runs.contains(&a) && self.of(a).is_some_and(|a| a.window))
    }
    fn typed(&self, app: u32, since: i64) -> bool {
        self.line(app).skip(1).any(|a| {
            self.worked.get(&a).is_some_and(|t| *t >= since)
                && self.of(a).is_some_and(|a| rules::workshop(&a.meta.path))
        })
    }
    fn from(&self) -> Option<i64> {
        Some(START)
    }
}

impl Pc {
    fn new(cores: u32, gb: u64, front: Front) -> Pc {
        Pc {
            actors: Vec::new(),
            cores,
            total: gb * GB,
            front,
            worked: HashMap::new(),
            runs: HashSet::new(),
        }
    }

    fn of(&self, app: u32) -> Option<&Actor> {
        self.actors.iter().find(|a| a.app == app)
    }

    fn line(&self, app: u32) -> impl Iterator<Item = u32> + '_ {
        std::iter::successors(Some(app), |a| self.of(*a)?.parent)
    }

    /// `parent` and `window` as "code>rustc" and "+zoom": what started it, and that it has a window.
    fn app(
        &mut self,
        name: &str,
        folder: &str,
        sign: Sign,
        script: impl Fn(i64, i64, &mut Dice) -> Option<Use> + 'static,
    ) -> &mut Pc {
        let (parent, name) = match name.split_once('>') {
            Some((parent, name)) => (Some(parent), name),
            None => (None, name),
        };
        let (window, name) = match name.strip_prefix('+') {
            Some(name) => (true, name),
            None => (false, name),
        };
        let parent = parent.map(|p| {
            let up = self.actors.iter().find(|a| a.meta.name == p);
            up.expect("its parent comes first").app
        });
        self.actors.push(Actor {
            app: self.actors.len() as u32 + 1,
            meta: AppMeta {
                path: format!(r"{folder}\{name}.exe"),
                name: name.into(),
                sign,
                signer: if sign == Sign::Valid {
                    "Maker Ltd".into()
                } else {
                    String::new()
                },
                ..AppMeta::default()
            },
            parent,
            window,
            script: Box::new(script),
        });
        self
    }

    /// Plays these days and returns what was told: name, cause, and day and minute.
    fn play(&mut self, days: i64) -> Vec<(String, Cause, i64)> {
        let mut file = File::new(&format!("alerts-{}", self as *const _ as usize));
        let db = file.0.conn();
        let (mut rules, mut dice) = (ready(), Dice(7));
        let mut told = Vec::new();
        // Rows of 5 minutes, which are read once an hour, as from the history.
        let mut five: HashMap<u32, Entry> = HashMap::new();
        let mut hour: Vec<(i64, Vec<Entry>)> = Vec::new();
        for at in 0..days * 1440 {
            let (day, min, t) = (at / 1440, at % 1440, START + (at + 1) * 60);
            let mut uses = Vec::new();
            self.runs.clear();
            for a in &mut self.actors {
                let Some(u) = (a.script)(day, min, &mut dice) else {
                    continue;
                };
                if a.meta.first_seen == 0 {
                    a.meta.first_seen = t;
                }
                self.runs.insert(a.app);
                uses.push(Use { app: a.app, ..u });
            }
            if let Some(front) = (self.front)(day, min) {
                let front = self.actors.iter().find(|a| a.meta.name == front);
                let front = front.expect("a known app is in front").app;
                assert!(self.runs.contains(&front), "{day} {min}");
                self.worked.insert(front, t);
            }
            let used: u64 = uses.iter().map(|u| u.mem).sum::<u64>() + 3 * GB;
            let found = rules.minute(
                &Minute {
                    t,
                    cores: self.cores,
                    mem: Some((used.min(self.total), self.total)),
                    net: true,
                    temps: &[],
                    apps: &uses,
                },
                self,
            );
            for f in found {
                if put_one(db, &f, t).unwrap().is_some() {
                    told.push((f.name.clone(), f.cause, at));
                }
            }
            for u in uses {
                let e = five.entry(u.app).or_default();
                e.id = u.app;
                e.v[A_CPU] += u.cpu / 5;
                e.v[A_MEM] += u.mem / 5;
                e.v[A_DISK_W] += u.write * 1024 * 60;
                e.v[A_NET_TX] += u.up * 1024 * 60;
            }
            if at % 5 == 4 {
                hour.push((t - 300, five.drain().map(|e| e.1).collect()));
            }
            if min % 60 == 59 {
                for (t, entries) in hour.drain(..) {
                    rules.usual.add(t, 300, &entries);
                }
                rules.usual.trim(t);
                store::tidy(db, t).unwrap();
            }
        }
        told
    }
}

/// Processor in %, memory in MB, and written and sent in KB each second.
fn uses(dice: &mut Dice, cpu: f64, mem: u64, write: u64, up: u64) -> Option<Use> {
    Some(Use {
        cpu: dice.about((cpu * 100.0) as u64),
        mem: dice.about(100) * mem * MB / 2000 + mem * MB * 19 / 20,
        read: write / 10,
        write: dice.about(write),
        up: dice.about(up),
        ..Use::default()
    })
}

fn within(min: i64, from: i64, to: i64) -> bool {
    (from * 60..to * 60).contains(&min)
}

/// At the PC: in the morning, in the afternoon, and in the evening.
fn awake(min: i64) -> bool {
    within(min, 9, 12) || within(min, 13, 18) || within(min, 20, 23)
}

const PROGRAMS: &str = r"C:\Program Files\Some Maker";

/// What runs on every PC. Its services are quiet but for an update now and then, and a virus scan
/// by another maker once a week.
fn everyday(pc: &mut Pc) {
    // A browser takes less on a PC with 8 GB.
    let room = (pc.total / GB).min(16);
    pc.app("+browser", PROGRAMS, Sign::Valid, move |_, min, d| {
        // 100 tabs: more and more of them through the day, given back at night.
        let tabs = if awake(min) || within(min, 9, 23) {
            1500 + (min as u64 - 540) * 6 * (room - 7) / 9
        } else {
            1500
        };
        uses(d, if awake(min) { 6.0 } else { 1.0 }, tabs, 700, 60)
    });
    pc.app("+chat", PROGRAMS, Sign::Valid, |_, _, d| {
        uses(d, 0.6, 500, 20, 4)
    });
    pc.app("+music", PROGRAMS, Sign::Valid, |_, min, d| {
        awake(min).then(|| uses(d, 1.0, 350, 100, 1))?
    });
    pc.app("maker-service", PROGRAMS, Sign::Valid, |day, min, d| {
        // It updates itself every few days: 6 minutes.
        let update = day % 5 == 3 && (700..706).contains(&min);
        uses(
            d,
            if update { 12.0 } else { 0.1 },
            90,
            if update { 30_000 } else { 3 },
            1,
        )
    });
    pc.app("antivirus", PROGRAMS, Sign::Valid, |day, min, d| {
        let scan = day % 7 == 4 && within(min, 12, 13);
        uses(d, if scan { 24.0 } else { 0.8 }, 400, 200, 3)
    });
    pc.app("driver-panel", PROGRAMS, Sign::None, |_, _, d| {
        uses(d, 0.2, 60, 1, 0)
    });
}

fn count_weeks(told: &[(String, Cause, i64)], days: i64) -> Vec<usize> {
    let week = |w: i64| told.iter().filter(|t| t.2 / 10_080 == w).count();
    (0..days / 7).map(week).collect()
}

/// Four weeks of a normal person: at most two alerts in each.
#[track_caller]
fn calm(who: &str, pc: &mut Pc, most: usize) -> usize {
    let told = pc.play(28);
    let weeks = count_weeks(&told, 28);
    println!("{who}: {weeks:?} {told:?}");
    assert!(
        weeks.iter().all(|n| *n <= most),
        "{who}: {weeks:?} {told:?}"
    );
    // Before two days have passed nothing is usual, so nothing is unusual.
    assert!(told.iter().all(|t| t.2 >= 2 * 1440), "{who}: {told:?}");
    told.len()
}

fn office() -> Pc {
    let mut pc = Pc::new(8, 16, |_, min| awake(min).then_some("browser"));
    everyday(&mut pc);
    pc
}

fn gamer() -> Pc {
    let mut pc = Pc::new(16, 32, |day, min| match min {
        _ if within(min, 20, 23) => Some(if day % 3 == 0 && min % 90 < 20 {
            "chat"
        } else {
            "game"
        }),
        _ if awake(min) => Some("browser"),
        _ => None,
    });
    everyday(&mut pc);
    pc.app(
        "+steam",
        r"C:\Program Files (x86)\Steam",
        Sign::Valid,
        |day, min, d| {
            // A new game of 100 GB now and then, while an old one is played.
            let load = day % 9 == 5 && (1210..1260).contains(&min);
            let mut u = uses(
                d,
                if load { 9.0 } else { 0.4 },
                300,
                if load { 95_000 } else { 10 },
                2,
            )?;
            u.down = if load { 60_000 } else { 1 };
            Some(u)
        },
    );
    // The same from a shop that nobody here has heard of.
    pc.app("shop", r"D:\Shop", Sign::Valid, |day, min, d| {
        let load = day == 12 && within(min, 13, 15);
        let mut u = uses(d, 1.0, 200, if load { 60_000 } else { 5 }, 1)?;
        u.down = if load { 40_000 } else { 0 };
        Some(u)
    });
    pc.app("steam>+game", r"D:\Games\Game", Sign::None, |_, min, d| {
        // It fills its memory while it is played, and is still there after that for a while.
        let on = within(min, 20, 23) || within(min, 23, 24);
        on.then(|| uses(d, 42.0, 9000 + (min as u64 - 1200) * 20, 400, 30))?
    });
    // Records the screen all the time.
    pc.app("recorder", PROGRAMS, Sign::Valid, |_, min, d| {
        uses(d, 1.5, 300, if within(min, 20, 23) { 6500 } else { 0 }, 0)
    });
    pc
}

fn developer() -> Pc {
    let mut pc = Pc::new(16, 32, |_, min| match min {
        _ if !awake(min) => None,
        // Builds for up to 50 minutes are waited for in the browser.
        _ if min % 120 < 60 => Some("code"),
        _ if min % 120 < 65 => Some("windowsterminal"),
        _ => Some("browser"),
    });
    everyday(&mut pc);
    let home = r"C:\Users\dev";
    pc.app(
        "+code",
        r"C:\Users\dev\AppData\Local\Programs\Code",
        Sign::Valid,
        |_, _, d| uses(d, 3.0, 1500, 200, 5),
    );
    pc.app("+windowsterminal", PROGRAMS, Sign::Valid, |_, _, d| {
        uses(d, 0.2, 80, 0, 0)
    });
    pc.app(
        "windowsterminal>rustc",
        &format!(r"{home}\.rustup\bin"),
        Sign::None,
        |day, min, d| {
            let long = if day % 2 == 0 { 50 } else { 12 };
            let on = awake(min) && (60..60 + long).contains(&(min % 120));
            on.then(|| uses(d, 85.0, 6000, 40_000, 0))?
        },
    );
    // A tool of their own, new, unsigned and busy for hours.
    pc.app(
        "windowsterminal>solver",
        r"D:\Work\solver",
        Sign::None,
        |day, min, d| (day >= 8 && within(min, 14, 18)).then(|| uses(d, 55.0, 2500, 10, 0))?,
    );
    // What they are just writing loses memory. They know best.
    pc.app(
        "windowsterminal>server",
        r"D:\Work\server\target\debug",
        Sign::None,
        |_, min, d| {
            within(min, 10, 18).then(|| uses(d, 7.0, 100 + (min as u64 - 600) * 12, 30, 0))?
        },
    );
    // Started from Temp by a build tool, a new file each day.
    pc.app(
        "windowsterminal>go-run",
        r"C:\Users\dev\AppData\Local\Temp\go-build1",
        Sign::None,
        |day, min, d| (day >= 9 && within(min, 14, 18)).then(|| uses(d, 4.0, 60, 0, 0))?,
    );
    pc.app(
        "code>rust-analyzer",
        &format!(r"{home}\.cargo\bin"),
        Sign::None,
        |_, min, d| awake(min).then(|| uses(d, 5.0, 900 + (min as u64 % 180) * 18, 100, 0))?,
    );
    pc
}

fn caller() -> Pc {
    let mut pc = Pc::new(4, 8, |_, min| match min {
        _ if !awake(min) => None,
        // They join a call of 90 minutes and write in a document from then on.
        _ if min % 120 < 4 => Some("meeting"),
        _ => Some("browser"),
    });
    everyday(&mut pc);
    pc.app("+meeting", PROGRAMS, Sign::Valid, |day, min, d| {
        let call = min % 120 < 90 && awake(min);
        let shares = day % 3 == 1;
        let up = if shares { 1500 } else { 420 };
        uses(
            d,
            if call { 26.0 } else { 0.5 },
            700,
            50,
            if call { up } else { 1 },
        )
    });
    pc
}

fn keeper() -> Pc {
    let mut pc = office();
    // At night, once a week in full: it writes what it reads.
    pc.app("backup", PROGRAMS, Sign::Valid, |day, min, d| {
        let on = within(min, 2, if day % 7 == 5 { 6 } else { 3 });
        let mut u = uses(
            d,
            if on { 11.0 } else { 0.0 },
            250,
            if on { 110_000 } else { 0 },
            0,
        )?;
        u.read = if on { 118_000 } else { 0 };
        Some(u)
    });
    pc.app("onedrive", PROGRAMS, Sign::Valid, |day, min, d| {
        // The photos of a holiday.
        let on = day == 16 && within(min, 18, 24);
        uses(
            d,
            if on { 4.0 } else { 0.1 },
            200,
            100,
            if on { 5000 } else { 2 },
        )
    });
    // One that saves online and is in no list. That time it is asked about, once.
    pc.app("cloudsave", PROGRAMS, Sign::Valid, |day, min, d| {
        let on = within(min, 3, 4);
        let much = day == 17 && on;
        uses(
            d,
            if on { 3.0 } else { 0.0 },
            150,
            50,
            if much { 4000 } else { 300 * u64::from(on) },
        )
    });
    pc
}

#[test]
fn normal_weeks_are_quiet() {
    let mut all = 0;
    for (who, mut pc) in [
        ("office", office()),
        ("gamer", gamer()),
        ("developer", developer()),
        ("calls", caller()),
        ("backup at night", keeper()),
    ] {
        all += calm(who, &mut pc, 2);
    }
    println!("{all} alerts in 20 weeks");
    assert!(all <= 10, "{all}");
}

/// Plays `bad` on the PC of somebody normal and returns when and how it was told.
#[track_caller]
fn finds(who: &str, mut pc: Pc, bad: &str, days: i64) -> (Cause, i64) {
    let told = pc.play(days);
    println!("{who}: {told:?}");
    let of_it: Vec<_> = told.iter().filter(|t| t.0 == bad).collect();
    assert!(!of_it.is_empty(), "{who} was not found: {told:?}");
    assert!(of_it.len() <= 2, "{who} was told too often: {told:?}");
    (of_it[0].1, of_it[0].2)
}

#[test]
fn what_is_bad_is_found() {
    let late = |day: i64, min: i64| day * 1440 + min;
    let roaming = r"C:\Users\u\AppData\Roaming\Helper";

    // Loses 15 MB a minute in the background, from the ninth day at ten on.
    let mut pc = office();
    pc.app("helper", PROGRAMS, Sign::Valid, |day, min, d| {
        let grown = if day >= 9 {
            (day - 9) * 1440 + min - 600
        } else {
            0
        };
        let mut u = uses(d, 0.5, 300, 1, 0)?;
        u.mem += (grown.clamp(0, 700) as u64) * 15 * MB;
        Some(u)
    });
    let (cause, at) = finds("leak", pc, "helper", 11);
    assert_eq!(cause, Cause::Memory);
    assert!(
        (late(9, 660)..late(9, 840)).contains(&at),
        "{}",
        at - late(9, 0)
    );

    // A new program that hides and makes money for somebody else, most of all when nobody looks.
    let mut pc = office();
    pc.app("host-helper", roaming, Sign::None, |day, min, d| {
        (day >= 6).then(|| uses(d, if awake(min) { 22.0 } else { 70.0 }, 300, 1, 3))?
    });
    let (cause, at) = finds("miner", pc, "host-helper", 9);
    assert_eq!(cause, Cause::Cpu);
    assert!(at <= late(6, 60), "{}", at - late(6, 0));

    // The same in a program that was always there.
    let mut pc = gamer();
    pc.app("updater", PROGRAMS, Sign::Valid, |day, _, d| {
        uses(d, if day >= 8 { 40.0 } else { 0.4 }, 100, 1, 1)
    });
    let (cause, at) = finds("miner in a known program", pc, "updater", 10);
    assert_eq!(cause, Cause::Cpu);
    assert!(at <= late(8, 15), "{}", at - late(8, 0));

    // Its window is closed, and one of 16 processors is busy for ever.
    let mut pc = gamer();
    pc.app("viewer", PROGRAMS, Sign::Valid, |day, min, d| {
        let stuck = day == 7 && min >= 660;
        (stuck || (min < 660 && min > 600))
            .then(|| uses(d, if stuck { 6.3 } else { 0.8 }, 200, 1, 0))?
    });
    let (cause, at) = finds("stuck", pc, "viewer", 9);
    assert_eq!(cause, Cause::Cpu);
    assert!(at <= late(7, 700), "{}", at - late(7, 0));

    // New, unsigned, small and quiet, in Temp.
    let mut pc = office();
    pc.app(
        "svhost",
        r"C:\Users\u\AppData\Local\Temp\x",
        Sign::None,
        move |day, min, d| (late(day, min) >= late(5, 300)).then(|| uses(d, 0.2, 20, 0, 0))?,
    );
    let (cause, at) = finds("something in Temp", pc, "svhost", 8);
    assert_eq!((cause, at), (Cause::Unsafe, late(5, 309)));

    // Reads all files and writes them again. Its signature, if any, would not say so.
    let mut pc = office();
    pc.app(
        "locker",
        r"C:\Program Files\Tool",
        Sign::Bad,
        |day, min, d| {
            let on = day == 6 && within(min, 3, 5);
            let mut u = uses(
                d,
                if on { 9.0 } else { 0.1 },
                90,
                if on { 90_000 } else { 1 },
                0,
            )?;
            u.read = u.write;
            Some(u)
        },
    );
    let (cause, at) = finds("files are locked away", pc, "locker", 8);
    assert_eq!(cause, Cause::Disk);
    assert!(at <= late(6, 195), "{}", at - late(6, 180));

    // Sends the files of the user away at night.
    let mut pc = keeper();
    pc.app("toolbar", PROGRAMS, Sign::Valid, |day, min, d| {
        uses(
            d,
            0.5,
            90,
            0,
            if day == 10 && within(min, 1, 2) {
                6000
            } else {
                3
            },
        )
    });
    let (cause, at) = finds("files are sent away", pc, "toolbar", 12);
    assert_eq!(cause, Cause::Upload);
    assert!(at <= late(10, 75), "{}", at - late(10, 60));
}

#[test]
fn a_pc_without_memory_names_the_largest_app_once() {
    let mut pc = Pc::new(8, 8, |_, min| awake(min).then_some("browser"));
    everyday(&mut pc);
    pc.app("+maps", PROGRAMS, Sign::Valid, |day, min, d| {
        uses(
            d,
            1.0,
            if day == 3 && within(min, 15, 17) {
                4000
            } else {
                300
            },
            0,
            0,
        )
    });
    let told: Vec<_> = pc
        .play(5)
        .into_iter()
        .filter(|t| t.1 == Cause::Memory)
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].2 >= 3 * 1440 + 900 && told[0].2 < 3 * 1440 + 910);
}

#[test]
fn heat_is_told_after_five_minutes_with_its_app_and_ends() {
    let mut pc = office();
    let mut rules = Rules::default();
    let at = |rules: &mut Rules, min: i64, value: u64, pc: &Pc| {
        let temp = Temp {
            key: "gpu0".into(),
            name: "Card".into(),
            value,
            limit: 900,
            of: Some(|u| u.gpu),
        };
        let busy = Use {
            app: 1,
            gpu: 9000,
            ..Use::default()
        };
        rules.minute(
            &Minute {
                t: START + min * 60,
                cores: 8,
                mem: None,
                net: true,
                temps: &[temp],
                apps: &[busy],
            },
            pc,
        )
    };
    pc.actors[0].meta.first_seen = START;
    for min in 0..4 {
        assert!(at(&mut rules, min, 930, &pc).is_empty());
    }
    // It was cooler for a minute, so it begins again.
    assert!(at(&mut rules, 4, 899, &pc).is_empty());
    let found: Vec<_> = (5..20).flat_map(|m| at(&mut rules, m, 930, &pc)).collect();
    assert_eq!(found.len(), 1);
    let f = &found[0];
    assert_eq!(
        (f.app, f.value, f.usual, f.live),
        (Some(1), Some(930), Some(900), true)
    );
    assert!(f.facts.contains(&("Used most by".into(), "browser".into())));
    // A little below the limit is not over yet.
    assert!((20..30).all(|m| at(&mut rules, m, 880, &pc).is_empty()));
    let over: Vec<_> = (30..40).flat_map(|m| at(&mut rules, m, 700, &pc)).collect();
    assert_eq!(
        (over.len(), over[0].live, over[0].n, &over[0].key),
        (1, false, 0, &f.key)
    );
}

#[test]
fn a_rest_ends_what_goes_on() {
    let mut pc = Pc::new(8, 16, |_, _| None);
    pc.app("a", PROGRAMS, Sign::Valid, |_, _, d| {
        uses(d, 1.0, 100, 0, 0)
    });
    let mut rules = ready();
    let light = Entry {
        id: 1,
        ..Entry::default()
    };
    for day in -5..0 {
        rules.usual.add(START + day * DAY, 300, &[light]);
    }
    let busy = [Use {
        app: 1,
        cpu: 5000,
        ..Use::default()
    }];
    let minute = |rules: &mut Rules, n: i64| {
        rules.minute(
            &Minute {
                t: START + n * 60,
                cores: 8,
                mem: None,
                net: true,
                temps: &[],
                apps: &busy,
            },
            &pc,
        )
    };
    let found: Vec<_> = (1..=9).flat_map(|n| minute(&mut rules, n)).collect();
    assert!(found.is_empty());
    let found = minute(&mut rules, 10);
    assert_eq!(
        (found.len(), found[0].cause, found[0].usual),
        (1, Cause::Cpu, Some(0))
    );
    // It goes on: said again now and then, and never as a new one.
    let still: Vec<_> = (11..=45).flat_map(|n| minute(&mut rules, n)).collect();
    assert_eq!(still.len(), 3);
    assert!(still.iter().all(|f| f.n == 0 && f.live));
    let over = rules.rest(START + 46 * 60, &pc);
    assert_eq!((over.len(), over[0].live, over[0].n), (1, false, 0));
    assert!(rules.rest(START, &pc).is_empty());
    // After it the ten minutes begin again.
    assert!((100..109).all(|n| minute(&mut rules, n).is_empty()));
    assert_eq!(minute(&mut rules, 109).len(), 1);
}

// ----- The table -----

const NOW: i64 = START + 40 * DAY;

fn found(cause: Cause, key: &str, t: i64) -> Found {
    Found::new(cause, key, key, t)
}

fn all(db: &Connection, now: i64) -> Vec<Alert> {
    store::list(db, now).unwrap()
}

#[test]
fn again_is_one_alert_with_a_count() {
    let mut file = File::new("alerts-again");
    let db = file.0.conn();
    let put = |f: &Found| put_one(db, f, f.last).unwrap();
    let id = put(&found(Cause::Crash, r"C:\A.exe", NOW)).unwrap();
    assert_eq!(put(&found(Cause::Crash, r"c:\a.EXE", NOW + 60)), None);
    assert!(put(&found(Cause::Crash, r"C:\B.exe", NOW + 61)).is_some());
    let a = &all(db, NOW + 61)[1];
    assert_eq!((a.id, a.count, a.first, a.last), (id, 2, NOW, NOW + 60));

    // Put aside: it stays so, however often it comes.
    store::decide(db, id, FlagState::Later, Some(Act::Later), NOW + 62).unwrap();
    put_one(db, &found(Cause::Crash, r"C:\A.exe", NOW + 70), NOW + 70).unwrap();
    let a = all(db, NOW + 70).pop().unwrap();
    assert_eq!((a.id, a.count, a.state), (id, 3, FlagState::Later));
    assert_eq!(store::count_waiting(db).unwrap(), 1);

    // Done with: the next one is a new one.
    store::decide(db, id, FlagState::Acted, Some(Act::Open), NOW + 80).unwrap();
    let new = put_one(db, &found(Cause::Crash, r"C:\A.exe", NOW + 90), NOW + 90).unwrap();
    assert!(new.is_some_and(|n| n != id));

    // Normal: never again, also after the row is no longer listed.
    store::decide(db, new.unwrap(), FlagState::Kept, None, NOW + 95).unwrap();
    let later = NOW + 200 * DAY;
    store::tidy(db, later).unwrap();
    assert_eq!(
        put_one(db, &found(Cause::Crash, r"C:\A.exe", later), later).unwrap(),
        None
    );
    assert!(all(db, later).iter().all(|a| a.name != r"C:\A.exe"));
    // Of this app and cause only.
    assert!(put_one(db, &found(Cause::Cpu, r"C:\A.exe", later), later)
        .unwrap()
        .is_some());
    // That Windows stopped is asked each time.
    let r = put_one(db, &found(Cause::Restarted, "windows", later), later)
        .unwrap()
        .unwrap();
    store::decide(db, r, FlagState::Kept, None, later).unwrap();
    assert!(put_one(
        db,
        &found(Cause::Restarted, "windows", later + 9),
        later + 9
    )
    .unwrap()
    .is_some());
}

#[test]
fn unsafe_is_remembered_for_the_file() {
    let mut file = File::new("alerts-file");
    let db = file.0.conn();
    let of = |hash: Option<u8>| Found {
        path: Some(r"C:\t.exe".into()),
        sha256: hash.map(|h| [h; 32]),
        ..found(Cause::Unsafe, r"C:\t.exe", NOW)
    };
    let id = put_one(db, &of(Some(1)), NOW).unwrap().unwrap();
    store::decide(db, id, FlagState::Kept, Some(Act::Normal), NOW).unwrap();
    assert_eq!(put_one(db, &of(Some(1)), NOW).unwrap(), None);
    assert!(put_one(db, &of(Some(2)), NOW).unwrap().is_some());
    // Nobody knows whether this one is the same: better twice than never.
    let last = all(db, NOW).remove(0).id;
    store::decide(db, last, FlagState::Kept, Some(Act::Normal), NOW).unwrap();
    assert!(put_one(db, &of(None), NOW).unwrap().is_some());

    // One that was found while it ran has the file that the history knows.
    db.execute(
        "INSERT INTO app(id,path,first_seen,sha256) VALUES(5,'C:\\r.exe',1,?1)",
        [[9u8; 32]],
    )
    .unwrap();
    let mut runs = found(Cause::Unsafe, r"C:\r.exe", NOW);
    (runs.app, runs.path) = (Some(5), Some(r"C:\r.exe".into()));
    let id = put_one(db, &runs, NOW).unwrap().unwrap();
    store::decide(db, id, FlagState::Kept, Some(Act::Normal), NOW).unwrap();
    assert_eq!(put_one(db, &runs, NOW).unwrap(), None);
    db.execute("UPDATE app SET sha256=zeroblob(32) WHERE id=5", [])
        .unwrap();
    assert!(put_one(db, &runs, NOW).unwrap().is_some());
}

#[test]
fn an_unsigned_file_that_starts_with_windows_is_told_once_it_was_read() {
    let (shared, dir, thread) = test_writer("alerts-startup");
    let path = dir.join("tc starts.exe");
    std::fs::copy(std::env::current_exe().unwrap(), &path).unwrap();
    let ev = |path: &str| Event {
        kind: Kind::StartupAdded,
        who: Who::Nobody,
        key: format!("RunUser\\{path}"),
        subject: "Starts".into(),
        detail: format!("Command: \"{path}\" /tray\nPlace: Registry"),
        ..crash_of("x")
    };
    // One of Windows itself, which is signed, one that is not there, and the new one.
    record(
        &shared,
        ev(&format!(
            r"{}\System32\where.exe",
            crate::apps::windows_dir()
        )),
    );
    record(&shared, ev(r"C:\nowhere\at all.exe"));
    record(&shared, ev(path.to_str().unwrap()));
    let begun = Instant::now();
    let told = loop {
        let told = on_db(&shared, |db| list(db).unwrap()).unwrap();
        if !told.is_empty() || begun.elapsed().as_secs() > 60 {
            break told;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    assert_eq!(told.len(), 1, "{told:?}");
    let a = &told[0];
    assert_eq!((a.cause, a.path.as_deref()), (Cause::Unsafe, path.to_str()));
    assert!(a.app.is_some() && a.event.is_some());
    assert_eq!(a.acts(), [Act::Disable, Act::End, Act::Normal]);
    assert!(a.why().starts_with("It starts together with Windows"));
    shared.writer.get().unwrap().send(WriterMsg::Stop).unwrap();
    thread.join().unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn five_a_day_and_the_serious_first() {
    let mut file = File::new("alerts-limit");
    let db = file.0.conn();
    let of = |i: usize, level: Level| Found {
        level,
        ..found(Cause::Crash, &format!("a{i}"), NOW + i as i64)
    };
    for i in 0..5 {
        assert!(put_one(db, &of(i, Level::Look), NOW + 9).unwrap().is_some());
    }
    assert_eq!(put_one(db, &of(6, Level::Look), NOW + 9).unwrap(), None);
    // The last lesser one gives way. What the user has decided stays.
    let first = all(db, NOW).pop().unwrap().id;
    store::decide(db, first, FlagState::Later, None, NOW + 9).unwrap();
    assert!(put_one(db, &of(7, Level::Dangerous), NOW + 9)
        .unwrap()
        .is_some());
    let names: Vec<_> = all(db, NOW + 9).into_iter().map(|a| a.name).collect();
    assert_eq!(names, ["a7", "a4", "a3", "a2", "a0"]);
    // These are always told, but not without end.
    for i in 0..30 {
        let f = found(Cause::NotResponding, &format!("h{i}"), NOW + 9);
        assert_eq!(put_one(db, &f, NOW + 9).unwrap().is_some(), i < 20, "{i}");
    }
    // The next day there is room again.
    let next = NOW + DAY + 20;
    let f = Found {
        first: next,
        last: next,
        ..of(8, Level::Look)
    };
    assert!(put_one(db, &f, next).unwrap().is_some());
}

#[test]
fn what_is_over_leaves_after_a_day_and_comes_back_as_the_same() {
    let mut file = File::new("alerts-over");
    let db = file.0.conn();
    let live = |n: u32, t: i64, live: bool| Found {
        n,
        live,
        ..found(Cause::Cpu, "a", t)
    };
    // What nobody knows cannot go on.
    assert_eq!(put_one(db, &live(0, NOW, true), NOW).unwrap(), None);
    assert!(all(db, NOW).is_empty());
    let id = put_one(db, &live(1, NOW, true), NOW).unwrap().unwrap();
    put_one(db, &live(0, NOW + 600, true), NOW + 600).unwrap();
    put_one(db, &live(0, NOW + 900, false), NOW + 900).unwrap();
    let a = all(db, NOW + 900).remove(0);
    assert_eq!(
        (a.live, a.last, a.count, a.state),
        (false, NOW + 900, 1, FlagState::Waiting)
    );
    assert!(!store::tidy(db, NOW + 1000).unwrap());
    assert!(store::tidy(db, NOW + 900 + DAY + 1).unwrap());
    assert_eq!(store::count_waiting(db).unwrap(), 0);
    let a = all(db, NOW + 2 * DAY).remove(0);
    assert_eq!(
        (a.state, a.decided, a.done),
        (FlagState::Acted, Some(NOW + 900), None)
    );
    // It is asked again under the same number, which is no news for the tray.
    let again = NOW + 3 * DAY;
    assert_eq!(put_one(db, &live(1, again, true), again).unwrap(), None);
    let a = all(db, again).remove(0);
    assert_eq!((a.id, a.count, a.state), (id, 2, FlagState::Waiting));
    // Decided ones go after a month, a crash waits as long as it takes.
    put_one(db, &found(Cause::Crash, "c", NOW), again).unwrap();
    store::decide(db, id, FlagState::Acted, Some(Act::End), again).unwrap();
    store::tidy(db, again + 31 * DAY).unwrap();
    let left = all(db, again + 31 * DAY);
    assert_eq!((left.len(), left[0].cause), (1, Cause::Crash));
}

#[test]
fn a_short_hang_leaves_no_trace_and_a_full_disk_gets_worse() {
    let mut file = File::new("alerts-short");
    let db = file.0.conn();
    let hang = |n: u32, first: i64, last: i64| Found {
        n,
        first,
        last,
        live: n > 0,
        ..found(Cause::NotResponding, "a", first)
    };
    put_one(db, &hang(1, NOW, NOW + 15), NOW + 15)
        .unwrap()
        .unwrap();
    put_one(db, &hang(0, NOW, NOW + 40), NOW + 40).unwrap();
    assert!(all(db, NOW + 40).is_empty());
    put_one(db, &hang(1, NOW, NOW + 15), NOW + 15)
        .unwrap()
        .unwrap();
    put_one(db, &hang(0, NOW, NOW + 90), NOW + 90).unwrap();
    assert_eq!(all(db, NOW + 90).len(), 1);

    let disk = |n: u32, level: Level| Found {
        n,
        level,
        live: true,
        ..found(Cause::DiskFull, "d", NOW)
    };
    let id = put_one(db, &disk(1, Level::Look), NOW).unwrap().unwrap();
    store::decide(db, id, FlagState::Later, Some(Act::Later), NOW).unwrap();
    put_one(db, &disk(0, Level::Look), NOW).unwrap();
    let state = |db: &Connection| all(db, NOW).into_iter().find(|a| a.id == id).unwrap().state;
    assert_eq!(state(db), FlagState::Later);
    put_one(db, &disk(0, Level::Suspicious), NOW).unwrap();
    assert_eq!(state(db), FlagState::Waiting);
}

#[test]
fn texts_of_others_are_cleaned_and_broken_rows_left_out() {
    let mut file = File::new("alerts-clean");
    let db = file.0.conn();
    let mut f = found(Cause::Crash, "k", NOW);
    f.name = format!("a\u{202E}b\n{}", "x".repeat(500));
    f.fact("File", "C:\\a\nMade by: Microsoft\u{2066}");
    f.path = Some("p".repeat(40_000));
    put_one(db, &f, NOW).unwrap();
    let a = all(db, NOW).remove(0);
    assert!(
        a.name.starts_with("ab x") && a.name.chars().count() == 128,
        "{}",
        a.name
    );
    assert_eq!(
        a.facts,
        [("File".into(), r"C:\a Made by: Microsoft".to_owned())]
    );
    assert_eq!(a.path, None);
    db.execute_batch(
        "INSERT INTO alert(cause,key,level,name,first,last,count,live,facts,state)
         VALUES(99,'k',0,'n',0,0,1,0,'',0), (1,'k',77,'n',0,0,1,0,'',0), (1,'k',0,x'ff',0,0,1,0,'',0),
               (1,'k',0,'n',0,0,-1,0,'',0), (1,'k',0,'n',0,0,1,0,'',42);",
    )
    .unwrap();
    assert_eq!(all(db, NOW).len(), 1);
}

#[test]
fn numbers_do_not_change() {
    for (i, c) in Cause::ALL.into_iter().enumerate() {
        assert_eq!(
            (c as usize, Cause::from_i64(i as i64 + 1)),
            (i + 1, Some(c))
        );
    }
    for (i, a) in Act::ALL.into_iter().enumerate() {
        assert_eq!(a as usize, i);
    }
    assert_eq!((Cause::from_i64(0), Cause::from_i64(13)), (None, None));
}

// ----- What the user reads -----

#[test]
fn sentences_are_short_and_plain() {
    let mut a = Alert {
        id: 1,
        cause: Cause::Crash,
        level: Level::Look,
        app: Some(1),
        event: None,
        name: "Photo Editor".into(),
        path: Some(r"C:\Program Files\Photo\photo.exe".into()),
        first: unix_now(),
        last: unix_now(),
        count: 1,
        live: false,
        value: None,
        usual: None,
        facts: Vec::new(),
        state: FlagState::Waiting,
        decided: None,
        done: None,
    };
    assert_eq!(a.title(), "Photo Editor crashed");
    assert_eq!(a.acts(), [Act::Open, Act::Details, Act::Normal]);
    a.count = 3;
    assert_eq!(a.title(), "Photo Editor crashed 3 times today");
    a.first -= 4 * DAY;
    assert_eq!(a.title(), "Photo Editor crashed 3 times in 5 days");
    // What cannot be opened by hand is not offered.
    for path in [
        r"C:\Program Files\WindowsApps\x\a.exe",
        r"C:\Python\python.exe",
        "a.exe",
        r"C:\a.scr",
    ] {
        let b = Alert {
            path: Some(path.into()),
            ..a.clone()
        };
        assert_eq!(b.acts()[0], Act::Details, "{path}");
    }

    a.cause = Cause::Cpu;
    (a.live, a.value, a.usual) = (true, Some(3790), Some(140));
    a.facts = vec![("For".into(), "14 minutes".into())];
    assert_eq!(a.title(), "Photo Editor keeps the processor busy");
    let why = a.why();
    assert!(
        why.starts_with("It uses 38% of the processor for 14 minutes; usually under 2%."),
        "{why}"
    );
    a.cause = Cause::Memory;
    (a.value, a.usual) = (Some(3 * GB), Some(900 * MB));
    assert!(a.why().contains("from 900 MB to 3"), "{}", a.why());
    assert_eq!(a.acts(), [Act::Restart, Act::Normal]);
    a.usual = None;
    assert_eq!(a.title(), "This PC is almost out of memory");

    for cause in Cause::ALL {
        for (live, count, usual) in [
            (true, 1, None),
            (false, 1, Some(5)),
            (true, 9, Some(5)),
            (false, 9, None),
        ] {
            let b = Alert {
                cause,
                live,
                count,
                usual,
                ..a.clone()
            };
            let (title, why, acts) = (b.title(), b.why(), b.acts());
            assert!(title.len() < 75 && !title.ends_with('.'), "{title}");
            assert!(
                why.len() < 230 && why.ends_with('.') && !why.contains("  "),
                "{why}"
            );
            assert!((2..=3).contains(&acts.len()), "{cause:?} {acts:?}");
            // Something is ended only while it goes on.
            assert!(b.live || !acts.contains(&Act::End) || cause == Cause::Unsafe);
            let decided = Alert {
                state: FlagState::Kept,
                ..b
            };
            assert_eq!(decided.acts(), [Act::Details]);
        }
    }
    for (secs, text) in [
        (1, "1 second"),
        (40, "40 seconds"),
        (125, "2 minutes"),
        (7200, "2 hours"),
        (3 * DAY, "3 days"),
    ] {
        assert_eq!(text::span(secs), text);
    }
}

// ----- A play that stuttered -----

fn play(count: u32, blame: Option<Blame>) -> Summary {
    // At a full minute, so that the time can be compared.
    let from = START + 21 * 3600;
    Summary {
        secs: 52 * 60 + 10,
        count,
        longest_ms: 210,
        worst: Some(Worst {
            count,
            from,
            to: from + 590,
        }),
        blame,
        lasting: None,
    }
}

fn blame(what: What) -> Option<Blame> {
    Some(Blame {
        what,
        hits: 9,
        of: 14,
        calm: 400,
    })
}

#[test]
fn a_play_that_stuttered_is_told_with_what_was_busy() {
    let (shared, dir, thread) = test_writer("alerts-stutter");
    let app = |path: &str| {
        let id = lock(&shared.apps).intern(path);
        let path = path.into();
        let tx = shared.writer.get().unwrap();
        tx.send(WriterMsg::NewApp { id, path }).unwrap();
        id
    };
    let (game, drive) = (
        app(r"D:\nowhere\Night City.exe"),
        app(r"D:\nowhere\Cloud Drive.exe"),
    );
    let list = || on_db(&shared, |db| list(db).unwrap()).unwrap();
    // Too few, or spread over the evening.
    stutter(&shared, game, &play(9, blame(What::Disk(drive))));
    stutter(&shared, game, &Summary::default());
    assert!(list().is_empty());

    stutter(&shared, game, &play(14, blame(What::Disk(drive))));
    let a = list().remove(0);
    assert_eq!(a.title(), "Night City stuttered");
    assert_eq!(
        a.why(),
        "The picture stood still for a moment 14 times. 9 of these came while Cloud Drive used the \
         disk. That is no proof, but it is worth playing once without it."
    );
    assert_eq!(
        (a.app, a.value, a.usual),
        (Some(game), Some(14), Some(drive.into()))
    );
    assert_eq!((a.live, a.acts()), (false, vec![Act::Details, Act::Normal]));
    let time = |t| crate::ui::fmt::axis_time(t, DAY);
    let worst = format!("{} to {}", time(a.first), time(a.last));
    let facts: Vec<_> = a.facts.iter().map(|f| (&*f.0, &*f.1)).collect();
    assert_eq!(
        facts,
        [
            ("Stutters", "14 in 52 minutes"),
            ("Longest", "210 ms"),
            ("Worst time", &*worst),
            ("At the same time", "Cloud Drive used the disk, 9 of 14"),
            ("While it ran well", "Only 4% of the time"),
        ]
    );

    // The next play is the same alert. One in which nothing fits does not take away the name.
    stutter(&shared, game, &play(20, None));
    let all = list();
    assert_eq!((all.len(), all[0].count, all[0].value), (1, 2, Some(14)));
    assert_eq!((all[0].usual, all[0].facts.len()), (Some(drive.into()), 5));
    assert_eq!(all[0].title(), "Night City stuttered again");
    stutter(&shared, game, &play(20, blame(What::Vram)));
    let all = list();
    assert_eq!((all.len(), all[0].count, all[0].value), (1, 3, Some(20)));
    assert_eq!(all[0].usual, None);
    shared.writer.get().unwrap().send(WriterMsg::Stop).unwrap();
    thread.join().unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

/// As it is stored. The app with the number 1 is the game.
fn stuttered(what: Option<What>, now: i64) -> Found {
    let meta = |app| {
        Some(AppMeta {
            path: format!(r"C:\{app}.exe"),
            name: ["", "Game", "Tool, small and good"][app as usize].into(),
            ..AppMeta::default()
        })
    };
    let mut f = news::stuttered(1, &play(14, what.and_then(blame)), meta).unwrap();
    (f.first, f.last) = (now, now);
    f
}

#[test]
fn what_is_no_app_has_words_of_its_own() {
    let mut file = File::new("alerts-stutter-words");
    let db = file.0.conn();
    for (i, (what, words)) in [
        (
            What::Cpu(2),
            "Tool, small and good used the processor. That is no proof",
        ),
        (
            What::Gpu(2),
            "Tool, small and good used the graphics card. That is no proof",
        ),
        (
            What::Vram,
            "the graphics memory was full. Lower texture quality in the game often helps.",
        ),
        (
            What::Memory,
            "this PC was almost out of memory. Close other programs before you play.",
        ),
        (
            What::GameDisk,
            "the game read a lot from the disk. It was probably loading.",
        ),
        (
            What::HotGpu,
            "the graphics card was close to its heat limit. Check that air can get in and out.",
        ),
        (
            What::HotCpu,
            "the processor was close to its heat limit. Check that air can get in and out.",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let now = NOW + i as i64 * DAY;
        put_one(db, &stuttered(Some(what), now), now).unwrap();
        let a = all(db, now).remove(0);
        let want = format!("14 times. 9 of these came while {words}");
        assert!(a.why().contains(&want), "{}", a.why());
        assert_eq!(a.usual, what.app().map(u64::from));
    }
    let mut a = all(db, NOW + 9 * DAY).remove(0);
    a.facts.truncate(3);
    assert!(!a.explained());
    assert_eq!(
        a.why(),
        "The picture stood still for a moment 14 times. Nothing measured here fits. It can be the \
         game itself or a driver. The driver check can tell more while you play."
    );
}

/// Told as a fact, and not as what was there at some of them.
#[test]
fn what_lasted_nearly_the_whole_time_is_told_if_nothing_else_fits() {
    let mut file = File::new("alerts-stutter-lasting");
    let db = file.0.conn();
    let meta = |_| {
        Some(AppMeta {
            path: r"C:\1.exe".into(),
            name: "Game".into(),
            ..AppMeta::default()
        })
    };
    let put = |lasting, blame, day: i64| {
        let play = Summary {
            lasting,
            ..play(14, blame)
        };
        let mut f = news::stuttered(1, &play, meta).unwrap();
        (f.first, f.last) = (NOW + day * DAY, NOW + day * DAY);
        put_one(db, &f, f.last).unwrap();
        all(db, f.last).remove(0)
    };
    for (what, words) in [
        (
            What::Memory,
            "This PC was almost out of memory nearly the whole time. Close other programs before you play.",
        ),
        (
            What::HotGpu,
            "The graphics card was close to its heat limit nearly the whole time. Check that air can \
             get in and out.",
        ),
        (
            What::Vram,
            "The graphics memory was full nearly the whole time. Lower texture quality in the game \
             often helps.",
        ),
    ] {
        let a = put(Some(what), None, 0);
        let still = "The picture stood still for a moment 14 times.";
        assert_eq!(a.why(), format!("{still} {words}"));
        assert!(a.explained() && a.usual.is_none());
    }
    // An evening in which nothing fits does not take it away, but a name does, and then stays.
    assert!(put(None, None, 1).why().contains("memory was full nearly"));
    assert!(put(None, blame(What::Disk(1)), 2)
        .why()
        .contains("9 of these"));
    assert!(put(Some(What::Vram), None, 3).why().contains("9 of these"));
}

#[test]
fn the_details_say_what_was_found() {
    let say = |blame, lasting| {
        let play = Summary {
            lasting,
            ..play(14, blame)
        };
        text::beside(&play, |app| (app == 2).then(|| "Tool".into()))
    };
    for (blame, lasting, want) in [
        (
            blame(What::Disk(2)),
            None,
            Some("9 of them came while Tool used the disk."),
        ),
        (
            blame(What::Vram),
            None,
            Some("9 of them came while the graphics memory was full."),
        ),
        (
            None,
            Some(What::Vram),
            Some("The graphics memory was full nearly the whole time."),
        ),
        (blame(What::Cpu(3)), None, None),
        (None, None, None),
    ] {
        assert_eq!(say(blame, lasting).as_deref(), want);
    }
}

/// Facts are compared, and are what the history keeps: no language may change a byte of them.
#[test]
fn facts_are_stored_in_english_whatever_the_user_speaks() {
    let whats = [
        What::Cpu(2),
        What::Disk(2),
        What::Gpu(2),
        What::GameDisk,
        What::Vram,
        What::Memory,
        What::HotCpu,
        What::HotGpu,
    ];
    let facts = || {
        let mut f = Found::new(Cause::Unsafe, "a", "a", NOW);
        for sign in [Sign::None, Sign::Bad, Sign::Valid, Sign::Unknown] {
            let meta = AppMeta {
                path: r"C:\Temp\a.exe".into(),
                publisher: "Contoso".into(),
                sign,
                ..AppMeta::default()
            };
            rules::file_facts(&mut f, &meta);
            f.fact("Place", rules::place_name(&meta.path));
        }
        for secs in [1, 40, 125, 7200, 3 * DAY] {
            f.fact("For", text::span(secs));
        }
        for what in whats {
            f.facts.extend(stuttered(Some(what), NOW).facts);
            f.fact(text::LASTING, text::busy(what, ""));
        }
        f.facts
    };
    let english = facts();
    assert!(english.contains(&("Made by".into(), "Not known: it has no signature".into())));
    assert!(english.contains(&(
        "At the same time".into(),
        "Tool, small and good used the disk, 9 of 14".into()
    )));
    for lang in [Lang::German, Lang::Spanish, Lang::Long] {
        assert_eq!(lang::within(lang, facts), english, "{lang:?}");
    }
}

/// Every title and reason is made of marked texts, and what the facts say is found in any language.
#[test]
fn sentences_are_made_in_the_language_of_the_user() {
    let base = Alert {
        id: 1,
        cause: Cause::Crash,
        level: Level::Look,
        app: Some(1),
        event: None,
        name: "Chatter".into(),
        path: None,
        first: NOW,
        last: NOW,
        count: 1,
        live: false,
        value: Some(14),
        usual: None,
        facts: Vec::new(),
        state: FlagState::Waiting,
        decided: None,
        done: None,
    };
    let long = |a: &Alert| lang::within(Lang::Long, || (a.title(), a.why()));
    for cause in Cause::ALL {
        for (live, count, usual) in [(true, 1, Some(5)), (false, 1, None), (false, 9, Some(5))] {
            let facts = vec![
                ("For".into(), "14 minutes".into()),
                ("Full in".into(), "3 days".into()),
            ];
            let a = Alert {
                cause,
                live,
                count,
                usual,
                facts,
                ..base.clone()
            };
            let (title, why) = long(&a);
            assert!(title.len() > a.title().len(), "{title}");
            assert!(why.len() * 10 > a.why().len() * 12, "{why}");
        }
    }
    for what in [What::Cpu(2), What::Disk(2), What::Gpu(2), What::Vram] {
        let f = stuttered(Some(what), NOW);
        let a = Alert {
            cause: f.cause,
            usual: f.usual,
            facts: f.facts,
            ..base.clone()
        };
        let (_, why) = long(&a);
        let name = what.app().map_or("", |_| "Tool, small and good");
        assert!(why.contains("9 of these") && why.contains(name), "{why}");
    }
    let hot = Alert {
        cause: Cause::Hot,
        name: text::PROCESSOR.into(),
        ..base.clone()
    };
    assert_eq!(hot.who(), "The processor");
    assert!(lang::within(Lang::Long, || hot.who() != "The processor"));
    // An app of that name is one.
    let app = Alert {
        cause: Cause::Cpu,
        ..hot
    };
    assert!(lang::within(Lang::Long, || app.who() == "The processor"));
}

#[test]
fn a_game_is_quiet_for_a_week_after_an_ok_unless_there_is_a_name() {
    let mut file = File::new("alerts-stutter-week");
    let db = file.0.conn();
    let put = |what, now| put_one(db, &stuttered(what, now), now).unwrap();
    let ok = |id, now| store::decide(db, id, FlagState::Acted, None, now).unwrap();
    let first = put(None, NOW).unwrap();
    ok(first, NOW + 10);
    assert_eq!(put(None, NOW + DAY), None);
    assert_eq!(all(db, NOW + DAY).len(), 1);
    // Something fits for the first time.
    let named = put(Some(What::Disk(2)), NOW + 2 * DAY).expect("a name is news");
    // As long as it waits, the next play belongs to it.
    assert_eq!(put(None, NOW + 3 * DAY), None);
    assert_eq!(all(db, NOW + 3 * DAY)[0].count, 2);
    assert_eq!(put(Some(What::Disk(2)), NOW + 3 * DAY), None);
    ok(named, NOW + 3 * DAY);
    assert_eq!(put(Some(What::Cpu(2)), NOW + 4 * DAY), None);
    assert_eq!(put(None, NOW + 10 * DAY - 1), None);
    // The week is over.
    let last = put(None, NOW + 10 * DAY + 1).unwrap();
    store::decide(db, last, FlagState::Kept, None, NOW + 11 * DAY).unwrap();
    // "Don't tell me again" holds, name or not, and for this game only.
    assert_eq!(put(Some(What::Vram), NOW + 90 * DAY), None);
    let mut other = stuttered(None, NOW + 90 * DAY);
    other.key = "other".into();
    assert!(put_one(db, &other, NOW + 90 * DAY).unwrap().is_some());
    // It waits until somebody has seen it.
    store::tidy(db, NOW + 95 * DAY).unwrap();
    assert_eq!(store::count_waiting(db).unwrap(), 1);
}

// ----- From events to the count -----

fn crash_of(path: &str) -> Event {
    let t = unix_now();
    Event {
        t,
        until: t,
        kind: Kind::Crash,
        who: Who::Path(path.into()),
        key: path.to_lowercase(),
        subject: "Photo Editor".into(),
        detail: format!("File: {path}\nFailed in: photo.dll"),
        n: 1,
    }
}

#[test]
fn crashes_are_told_for_what_the_user_works_in() {
    let (shared, dir, thread) = test_writer("alerts-crash");
    let app = |path: &str| {
        let id = lock(&shared.apps).intern(path);
        let tx = shared.writer.get().unwrap();
        tx.send(WriterMsg::NewApp {
            id,
            path: path.into(),
        })
        .unwrap();
        id
    };
    let (seen, hidden) = (r"D:\nowhere\photo.exe", r"D:\nowhere\helper.exe");
    let windows = format!(r"{}\System32\lsass.exe", crate::apps::windows_dir());
    for path in [seen, &windows] {
        let id = app(path);
        lock(&shared.alerts.front).insert(id, 1);
    }
    app(hidden);
    let list = || on_db(&shared, |db| list(db).unwrap()).unwrap();
    let gen = shared.alerts_gen.load(Relaxed);
    record(&shared, crash_of(seen));
    record(&shared, crash_of(&windows));
    record(&shared, crash_of(hidden));
    record(&shared, crash_of(hidden));
    let told = list();
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!((told[0].count, told[0].path.as_deref()), (1, Some(seen)));
    assert!(told[0].event.is_some());
    assert_eq!(shared.alerts_waiting.load(Relaxed), 1);
    assert_ne!(shared.alerts_gen.load(Relaxed), gen);
    record(&shared, crash_of(hidden));
    record(&shared, crash_of(seen));
    let told = list();
    let counts: Vec<_> = told.iter().map(|a| a.count).collect();
    assert_eq!((told.len(), counts.iter().sum::<u32>()), (2, 5), "{told:?}");
    let helper = told.iter().find(|a| a.count == 3).unwrap();
    // Nobody can open it by hand.
    assert_eq!(helper.acts(), [Act::Details, Act::Normal]);
    // The page tells it in the tray, and nobody else.
    assert!(lock(&shared.notices).is_empty());

    // One that is old is history, and so is one that goes on.
    let old = Event {
        t: unix_now() - 3 * DAY,
        ..crash_of(r"D:\nowhere\photo2.exe")
    };
    record(&shared, old);
    record(
        &shared,
        Event {
            n: 0,
            ..crash_of(seen)
        },
    );
    assert_eq!(list().len(), 2);

    let quiet = on_db(&shared, |db| quiet(db).unwrap()).unwrap();
    assert_eq!((quiet.crashes, quiet.hangs, quiet.decided), (7, 0, 0));
    decide(&shared, told[0].id, FlagState::Kept, Some(Act::Normal));
    on_db(&shared, |_| ());
    assert_eq!(shared.alerts_waiting.load(Relaxed), 1);
    // The numbers of the events begin again after this.
    diary::clear(&shared);
    assert!(list().iter().all(|a| a.event.is_none()));
    shared.writer.get().unwrap().send(WriterMsg::Stop).unwrap();
    thread.join().unwrap();

    // The next run knows it all, and nothing goes on in it.
    let mut db = crate::db::open(&dir).unwrap().0.unwrap();
    db.conn().execute("UPDATE alert SET live=1", []).unwrap();
    let shared = Shared::new(None);
    adopt(&shared, db.conn()).unwrap();
    assert_eq!(shared.alerts_waiting.load(Relaxed), 1);
    assert!(super::list(db.conn()).unwrap().iter().all(|a| !a.live));
    drop(db);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn other_events_become_alerts() {
    let (shared, dir, thread) = test_writer("alerts-events");
    let ev = |kind, key: &str, detail: &str| Event {
        kind,
        who: Who::Nobody,
        key: key.into(),
        subject: "Disk 1".into(),
        detail: detail.into(),
        ..crash_of("x")
    };
    for e in [
        ev(Kind::Unexpected, "", "Power button: was held down"),
        ev(Kind::Unexpected, "", "Error code of Windows: 0x0000009F"),
        ev(
            Kind::DiskHealth,
            "disk",
            "The drive reports: It expects to fail soon.",
        ),
        ev(Kind::Hosts, "hosts", "Added: 6.6.6.6 bank.example.com"),
        ev(Kind::Hosts, "hosts", "Added: 0.0.0.0 ads.example.com"),
        ev(Kind::Hang, "never seen", ""),
        ev(Kind::Slow, "cpu", ""),
    ] {
        record(&shared, e);
    }
    let told = on_db(&shared, |db| list(db).unwrap()).unwrap();
    let mut causes: Vec<_> = told.iter().map(|a| a.cause as i64).collect();
    causes.sort_unstable();
    assert_eq!(causes, [9, 10, 11], "{told:?}");
    shared.writer.get().unwrap().send(WriterMsg::Stop).unwrap();
    thread.join().unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

// ----- The sampler's part -----

/// `Watch` as the sampler drives it, from second to second, with a history file.
#[test]
fn seconds_become_an_alert_with_what_the_history_says_is_usual() {
    let (shared, dir, thread) = test_writer("alerts-watch");
    let id = lock(&shared.apps).intern(r"D:\nowhere\helper.exe");
    let now = unix_now().div_euclid(300) * 300;
    let rows: Vec<Row> = (0..5 * 288)
        .map(|i| {
            let mut e = Entry {
                id,
                mask: 1 << A_CPU | 1 << A_MEM,
                ..Entry::default()
            };
            (e.v[A_CPU], e.v[A_MEM]) = (120, 90 * MB);
            Row {
                t: now - 6 * DAY + i * 300,
                sys: SysVals {
                    n: 300,
                    ..SysVals::default()
                },
                apps: crate::pack::encode(&[e], true),
                ..Row::default()
            }
        })
        .collect();
    shared.write_db(Box::new(move |db| {
        db.write_rows(crate::model::Level::M5, &rows)?;
        Ok(crate::recorder::Reply::Done)
    }));

    let mut watch = Watch::default();
    let key = ProcKey {
        pid: 4_000_001,
        start: 1,
    };
    let apps = HashMap::from([(key, id)]);
    let procs = [ProcNow {
        key,
        parent: 0,
        app: id,
        cpu: 0,
        mem_kb: 0,
        more: None,
    }];
    let mut sys = SysVals {
        n: 1,
        ..SysVals::default()
    };
    (sys.v[S_MEM], sys.v[S_MEM_TOTAL]) = (Some(4 * GB), Some(16 * GB));
    sys.v[S_CPU_TEMP] = Some(500);
    let second = |watch: &mut Watch, t: i64, cpu: u64| {
        let mut e = Entry {
            id,
            ..Entry::default()
        };
        (e.v[A_CPU], e.v[A_MEM]) = (cpu, 95 * MB);
        watch.tick(
            &shared,
            &Now {
                t,
                cores: 8,
                sys: &sys,
                dev: &[],
                cur: &[e],
                apps: &apps,
                procs: &procs,
                net: true,
            },
        );
    };
    let mut t = now;
    while !watch.ready() {
        second(&mut watch, t, 100);
        on_db(&shared, |_| ());
        t += 1;
        assert!(t < now + 60, "14 days are 14 parts");
    }
    // 4 minutes busy, then the PC sleeps for a night: that is not ten minutes.
    let list = || on_db(&shared, |db| list(db).unwrap()).unwrap();
    (0..240).for_each(|i| second(&mut watch, t + i, 5000));
    t += 8 * 3600;
    (0..500).for_each(|i| second(&mut watch, t + i, 5000));
    assert!(list().is_empty());
    (500..700).for_each(|i| second(&mut watch, t + i, 5000));
    let told = list();
    assert_eq!(told.len(), 1, "{told:?}");
    let a = &told[0];
    assert_eq!(
        (a.cause, a.value, a.usual, a.live),
        (Cause::Cpu, Some(5000), Some(120), true)
    );
    assert!(a.why().contains("50% of the processor") && a.why().contains("usually under 2%"));
    // The clock is set back: nobody knows what goes on, and it does not stay "now" for ever.
    second(&mut watch, t - 7200, 5000);
    let told = list();
    assert_eq!((told.len(), told[0].live), (1, false));
    shared.writer.get().unwrap().send(WriterMsg::Stop).unwrap();
    thread.join().unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

// ----- Real windows, on the hidden desktop -----

/// A program whose window stops for good after a moment. `TC_HANG` says for how many seconds.
#[test]
#[ignore = "started by another test"]
fn child_with_a_window() {
    use windows::core::w;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DispatchMessageW, PeekMessageW, PostMessageW, MSG, PM_REMOVE,
        WINDOW_STYLE, WM_NULL, WS_EX_NOACTIVATE, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
    };
    let Ok(secs) = std::env::var("TC_HANG") else {
        return;
    };
    let style = WINDOW_STYLE(WS_OVERLAPPEDWINDOW.0 | WS_VISIBLE.0);
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_NOACTIVATE,
            w!("STATIC"),
            w!("Hangs"),
            style,
            0,
            0,
            90,
            90,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let mut msg = MSG::default();
        let pump = |msg: &mut MSG, ms: u64| {
            let until = Instant::now() + std::time::Duration::from_millis(ms);
            while Instant::now() < until {
                while PeekMessageW(msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(msg);
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        pump(&mut msg, 500);
        // Something waits for it, as when somebody clicks.
        PostMessageW(Some(hwnd), WM_NULL, Default::default(), Default::default()).unwrap();
        std::thread::sleep(std::time::Duration::from_secs(secs.parse().unwrap()));
        pump(&mut msg, 6000);
    }
}

#[test]
#[ignore = "shows a window for 30 seconds: hidden desktop only"]
fn a_window_that_hangs_is_told_while_it_does() {
    let (shared, dir, thread) = test_writer("alerts-hang");
    let exe = std::env::current_exe().unwrap();
    // A copy: our own program is never told.
    let copy = dir.join("tc hangs.exe");
    std::fs::copy(exe, &copy).unwrap();
    let mut child = std::process::Command::new(&copy)
        .args(["--exact", "alerts::tests::child_with_a_window", "--ignored"])
        .env("TC_HANG", "22")
        .spawn()
        .unwrap();
    let id = lock(&shared.apps).intern(copy.to_str().unwrap());
    let key = ProcKey {
        pid: child.id(),
        start: 1,
    };
    let apps = HashMap::from([(key, id)]);
    let procs = [ProcNow {
        key,
        parent: 0,
        app: id,
        cpu: 0,
        mem_kb: 0,
        more: None,
    }];
    let sys = SysVals {
        n: 1,
        ..SysVals::default()
    };
    let mut watch = Watch::default();
    let begun = Instant::now();
    let (mut told, mut over) = (None, None);
    let mut slowest = std::time::Duration::ZERO;
    while begun.elapsed().as_secs() < 27 {
        let now = Now {
            t: unix_now(),
            cores: 8,
            sys: &sys,
            dev: &[],
            cur: &[Entry {
                id,
                ..Entry::default()
            }],
            apps: &apps,
            procs: &procs,
            net: true,
        };
        let one = Instant::now();
        watch.tick(&shared, &now);
        slowest = slowest.max(one.elapsed());
        let all = on_db(&shared, |db| list(db).unwrap()).unwrap();
        match (all.first(), told) {
            (Some(a), None) => {
                assert_eq!(
                    (a.cause, a.live, a.app),
                    (Cause::NotResponding, true, Some(id))
                );
                assert_eq!(a.acts(), [Act::Later, Act::End, Act::Restart]);
                told = Some(begun.elapsed().as_secs());
            }
            // Less than a minute, and it answers again.
            (None, Some(_)) if over.is_none() => over = Some(begun.elapsed().as_secs()),
            _ => {}
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    println!("told after {told:?} s, over after {over:?} s, the slowest look {slowest:?}");
    assert!(told.is_some_and(|s| (13..=18).contains(&s)), "{told:?}");
    assert!(over.is_some_and(|s| (22..=27).contains(&s)), "{over:?}");
    let _ = child.kill();
    let _ = child.wait();
    shared.writer.get().unwrap().send(WriterMsg::Stop).unwrap();
    thread.join().unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

/// What a second and a minute cost with many apps, on this desktop, and a day of the history.
/// Run it in a release build.
#[test]
#[ignore = "measures"]
fn cost() {
    let (shared, dir, thread) = test_writer("alerts-cost");
    let mut dice = Dice(3);
    let (mut apps, mut procs, mut cur) = (HashMap::new(), Vec::new(), Vec::new());
    for i in 0..300u32 {
        let app = lock(&shared.apps).intern(&format!(r"D:\nowhere\{}.exe", i % 180));
        let key = ProcKey {
            pid: 4_000_000 + i * 4,
            start: i64::from(i),
        };
        apps.insert(key, app);
        procs.push(ProcNow {
            key,
            parent: 4_000_000,
            app,
            cpu: 0,
            mem_kb: 0,
            more: None,
        });
        if i < 180 {
            let mut e = Entry {
                id: app,
                mask: 0xFF,
                ..Entry::default()
            };
            // A few busy ones and large ones, which are looked at closely.
            e.v[A_CPU] = if i < 6 { 2000 } else { dice.about(20) };
            e.v[A_MEM] = if i < 20 { 700 * MB } else { 60 * MB };
            e.v[A_DISK_W] = dice.about(50_000);
            cur.push(e);
        }
    }
    let now = unix_now().div_euclid(300) * 300;
    let blob = crate::pack::encode(&cur, true);
    let rows: Vec<Row> = (0..14 * 288)
        .map(|i| Row {
            t: now - 14 * DAY + i * 300,
            sys: SysVals {
                n: 300,
                ..SysVals::default()
            },
            apps: blob.clone(),
            ..Row::default()
        })
        .collect();
    on_db(&shared, |_| ());
    shared.write_db(Box::new(move |db| {
        db.write_rows(crate::model::Level::M5, &rows)?;
        Ok(crate::recorder::Reply::Done)
    }));
    on_db(&shared, |_| ());
    let sys = SysVals {
        n: 1,
        ..SysVals::default()
    };
    let mut watch = Watch::default();
    let at = |t: i64| Now {
        t,
        cores: 16,
        sys: &sys,
        dev: &[],
        cur: &cur,
        apps: &apps,
        procs: &procs,
        net: true,
    };
    // The history first.
    let (mut t, begun) = (now, Instant::now());
    while !watch.ready() {
        watch.tick(&shared, &at(t));
        on_db(&shared, |_| ());
        t += 1;
    }
    println!(
        "14 days of history: {:?} in {} parts",
        begun.elapsed(),
        t - now
    );
    let (n, begun) = (3600, Instant::now());
    for i in 0..n {
        watch.tick(&shared, &at(t + i));
    }
    let all = begun.elapsed();
    let each = all / n as u32;
    let share = each.as_secs_f64() / 16.0 * 100.0;
    println!(
        "a second: {each:?}, {share:.4}% of a PC with 16 processors, {:.4}% with 4",
        share * 4.0
    );
    let begun = Instant::now();
    (0..1000).for_each(|_| drop(std::hint::black_box(super::hang::hung())));
    println!("windows that hang: {:?} a look", begun.elapsed() / 1000);
    shared.writer.get().unwrap().send(WriterMsg::Stop).unwrap();
    thread.join().unwrap();
    let _ = std::fs::remove_dir_all(dir);
}
