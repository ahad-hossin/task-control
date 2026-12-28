//! The PC of the film: apps that do not exist, and what they have used for a month.

use std::sync::mpsc::{channel, Receiver};
use std::thread::JoinHandle;

use super::*;
use crate::ai::{FlagState, Level};
use crate::alerts::{Act, Alert, Cause};
use crate::control::{Job, Look, ProcLook, Report};
use crate::events::{on_db, store, test_writer, Event as Happened, Kind, Who};
use crate::facts::{Facts, Sign};
use crate::frames::{Live, Play, Sec, Sum};
use crate::model::{Level as Rows, Row, *};
use crate::pack;
use crate::ui::appicons::ICON;
use crate::ui::fmt;
use crate::ui::monitor::tests::{entry, row, shared as devices};
use crate::uninstall::{self, App, Class, Find, Hive, How, Origin, Outcome, Step, What};

pub const BROWSER: u32 = 1;
pub const HELPER: u32 = 2;
pub const GAME: u32 = 3;
const EDITOR: u32 = 4;
const DRIVE: u32 = 6;

const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;
const MB: u64 = 1 << 20;

/// Name, maker, icon, its color, CPU and GPU in 0.01%, memory in MB, disk and network in KB/s,
/// processes. Without a maker it belongs to Windows.
type Made = (&'static str, &'static str, &'static str, u32, [u64; 5], u32);
#[rustfmt::skip]
const CAST: [Made; 22] = [
    ("Harbor Browser", "Harbor Labs", "global", 0x2F7BE6, [310, 140, 2900, 260, 340], 14),
    ("Update Helper", "Harbor Labs", "refresh", 0xE8713A, [0, 0, 118, 0, 0], 1),
    ("Comet Courier", "Larkspur Games", "play", 0x7A4FE0, [0, 0, 0, 0, 0], 0),
    ("Video Editor", "Northbay Media", "camera", 0xD9466F, [120, 90, 3300, 900, 0], 3),
    ("Chat Room", "Fieldstone", "user", 0x2FA36B, [95, 40, 640, 20, 60], 4),
    ("Cloud Drive", "Driftwood", "server_minimalistic", 0x2396C8, [70, 0, 380, 700, 420], 2),
    ("Music Room", "Tidewater Audio", "microphone", 0xC94BB8, [60, 10, 410, 90, 40], 3),
    ("Mail Room", "Fieldstone", "bell", 0xD39A1E, [25, 0, 360, 12, 9], 2),
    ("Code Bench", "Proofline", "file", 0x4458D0, [45, 20, 980, 40, 2], 5),
    ("Plain Notes", "Proofline", "check", 0x5B8C2A, [12, 0, 140, 4, 0], 1),
    ("Backup", "Driftwood", "database", 0x5F6F86, [0, 0, 41, 0, 0], 1),
    ("Keyboard Lights", "Tidewater Audio", "keyboard", 0x1F9C93, [8, 0, 60, 0, 0], 1),
    ("System", "", "", 0, [70, 0, 200, 160, 0], 1),
    ("Memory Compression", "", "", 0, [10, 0, 900, 0, 0], 1),
    ("Desktop Window Manager", "", "", 0, [85, 210, 190, 0, 0], 1),
    ("Audio Engine", "", "", 0, [30, 0, 28, 0, 0], 1),
    ("Search Indexer", "", "", 0, [15, 0, 95, 60, 0], 2),
    ("Shell", "", "", 0, [45, 30, 310, 12, 0], 1),
    ("Font Cache", "", "", 0, [0, 0, 12, 0, 0], 1),
    ("Print Spooler", "", "", 0, [0, 0, 14, 0, 0], 1),
    ("Session Manager", "", "", 0, [0, 0, 6, 0, 0], 1),
    ("Text Input", "", "", 0, [0, 0, 52, 0, 0], 1),
];

fn path(i: usize) -> String {
    match CAST[i] {
        (name @ ("System" | "Memory Compression"), ..) => name.into(),
        (name, "", ..) => format!(r"C:\Windows\System32\{}.exe", name.replace(' ', "")),
        (name, ..) => format!(r"C:\Program Files\{name}\{name}.exe"),
    }
}

/// From 0 to 1, without jumps, the same each time.
fn noise(seed: u32, x: f64) -> f64 {
    let at = |i: i64| {
        let mut h = (i as u64 ^ u64::from(seed) << 40).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        h = (h ^ h >> 29).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        (h >> 40) as f64 / (1u64 << 24) as f64
    };
    let (i, part) = (x.floor(), x - x.floor());
    let part = part * part * (3.0 - 2.0 * part);
    at(i as i64) * (1.0 - part) + at(i as i64 + 1) * part
}

/// What happens on that PC. The film goes on from `start`.
#[derive(Clone, Copy)]
pub struct Plot {
    pub start: i64,
    /// Since when Update Helper keeps the processor busy, and until when.
    pub slow: (i64, i64),
    /// The game is played now.
    pub game: bool,
}

impl Plot {
    fn on(&self, t: i64) -> bool {
        let hour = (t - fmt::day_start(t).unwrap_or(t)) / HOUR;
        t > self.start - HOUR || (9..23).contains(&hour)
    }

    /// How busy Update Helper is, from 0 to 1. It has done it before.
    fn helper(&self, t: i64) -> f64 {
        let before = [(145, 16), (430, 9), (1490, 22), (2950, 12)];
        let mut before = before.map(|(ago, long)| {
            let from = self.start - ago * 60;
            (from, from + long * 60)
        });
        let now = (self.slow.0..self.slow.1).contains(&t);
        // The first seconds it only warms up.
        let rise = ((t - self.slow.0 + 1) as f64 / 5.0).min(1.0);
        match before.iter_mut().any(|b| (b.0..b.1).contains(&t)) {
            true => 0.9,
            false if now => rise,
            false => 0.0,
        }
    }

    fn playing(&self, t: i64) -> bool {
        if t > self.start - 27 * 60 {
            return self.game;
        }
        let day = t.div_euclid(DAY);
        let hour = (t - fmt::day_start(t).unwrap_or(t)) / HOUR;
        day % 5 != 1 && (17..19 + day % 2).contains(&hour)
    }

    /// Values of app `i` in the second `t`, in the order of `CAST`.
    fn app(&self, i: usize, t: i64) -> [u64; 5] {
        let id = i as u32 + 1;
        let long = noise(id + 100, t as f64 / 1700.0);
        let short = noise(id, t as f64 / 4.0);
        let old = t < self.start - HOUR / 2;
        let mut v = CAST[i].4;
        match id {
            HELPER => {
                let on = self.helper(t);
                v[0] = (on * (7900.0 + 300.0 * short)) as u64;
                v[2] = 118 + (on * 300.0) as u64;
                v[3] = (on * 900.0) as u64;
                return v;
            }
            GAME if self.playing(t) => {
                return [
                    1850 + (350.0 * short) as u64,
                    8100 + (700.0 * noise(9, t as f64 / 7.0)) as u64,
                    7300,
                    (1800.0 * long) as u64,
                    45,
                ]
            }
            // While it is played, it reads and writes in bursts.
            DRIVE if self.playing(t) => {
                v[3] = (v[3] as f64 + 90_000.0 * noise(7, t as f64 / 9.0).powi(4)) as u64;
            }
            EDITOR if old && long > 0.72 => {
                v[0] = 3600;
                v[1] = 2900;
                v[3] = 30_000;
            }
            BROWSER if old => v[0] = (v[0] as f64 * (1.0 + 3.0 * long)) as u64,
            _ => {}
        }
        let part = 0.78 + 0.44 * short;
        for f in [0, 1, 3, 4] {
            v[f] = (v[f] as f64 * part) as u64;
        }
        v
    }

    /// The row of `secs` seconds from `t` on, all of them like the first.
    fn row(&self, t: i64, secs: i64) -> Row {
        let all: Vec<[u64; 5]> = (0..CAST.len()).map(|i| self.app(i, t)).collect();
        let sum = |f: usize| all.iter().map(|v| v[f]).sum::<u64>();
        let n = secs as u64;
        let (cpu, gpu) = ((sum(0) + 40).min(10_000), sum(1).min(10_000));
        let energy = |v: &[u64; 5]| v[0] / 9 + v[1] / 4;
        let apps: Vec<Entry> = (all.iter().zip(1..))
            .filter(|(v, _)| v[2] > 0)
            .map(|(v, id)| {
                let mut e = entry(
                    id,
                    &[
                        (A_CPU, v[0]),
                        (A_MEM, v[2] * 1024),
                        (A_DISK_R, v[3] * 1024 * n),
                        (A_GPU, v[1]),
                        (A_NET_RX, v[4] * 1024 * n),
                        (A_PROCS, u64::from(CAST[id as usize - 1].5.max(1))),
                        (A_ENERGY, energy(v) * n),
                    ],
                );
                if id == GAME {
                    let fps = 128 + (26.0 * noise(3, t as f64 / 40.0)) as u64;
                    e.v[A_FRAMES] = fps * n;
                    e.v[A_FRAME_US] = 1_000_000 * n;
                    e.v[A_SLOW_US] = (10_400 + (2600.0 * noise(4, t as f64 / 60.0)) as u64) * n;
                    e.mask |= 1 << A_FRAMES | 1 << A_FRAME_US | 1 << A_SLOW_US;
                }
                e
            })
            .collect();
        let mut r = row(t, cpu);
        let heat = 430 + cpu / 26 + gpu / 60 + (12.0 * noise(5, t as f64 / 6.0)) as u64;
        let card = 380 + gpu / 28;
        let parts = [180 + cpu / 9, 160 + gpu / 4, 310];
        r.sys.n = secs as u32;
        for (at, v) in [
            (S_MEM, sum(2) * 1024 + (3 << 20)),
            (S_MEM_TOTAL, 32 << 20),
            (S_DISK_R, sum(3) * 1024 * n * 3 / 4),
            (S_DISK_W, sum(3) * 1024 * n / 4),
            (S_DISK_ACT, (sum(3) / 25).min(9000)),
            (S_GPU, gpu),
            (S_VRAM, (sum(1) / 2 + 1900) * 1024),
            (S_VRAM_TOTAL, 16 << 20),
            (S_NET_RX, sum(4) * 1024 * n),
            (S_NET_TX, sum(4) * 60 * n),
            (S_PROCS, 164 + (t / 40 % 3) as u64),
            (S_THREADS, 2480 + (t / 7 % 13) as u64),
            (S_HANDLES, 81_200 + (t / 3 % 97) as u64),
            (S_CPU_TEMP, heat),
            (S_E_CPU, parts[0] * n),
            (S_E_GPU, parts[1] * n),
            (S_E_EST, parts[2] * n),
            (S_E_LOSS, parts.iter().sum::<u64>() / 9 * n),
        ] {
            r.sys.v[at] = Some(v);
        }
        let disk = sum(3) * 1024 * n;
        let devs = [
            entry(
                1,
                &[
                    (D_DISK_R, disk * 3 / 4),
                    (D_DISK_W, disk / 4),
                    (D_DISK_ACT, (sum(3) / 25).min(9000)),
                    (D_TEMP, 410),
                ],
            ),
            entry(
                3,
                &[
                    (D_GPU, gpu),
                    (D_VRAM, (sum(1) / 2 + 1900) * 1024),
                    (D_VRAM_TOTAL, 16 << 20),
                    (D_TEMP, card),
                ],
            ),
        ];
        r.dev = pack::encode(&devs, true);
        r.apps = pack::encode(&apps, true);
        r
    }
}

pub struct World {
    pub shared: Arc<Shared>,
    pub plot: Plot,
    jobs: Receiver<Job>,
    dir: std::path::PathBuf,
    writer: Option<JoinHandle<()>>,
}

impl World {
    /// With a month of history in a file of its own.
    pub fn new() -> World {
        let (shared, dir, writer) = test_writer("film");
        // This evening, whenever the film is made.
        let day = fmt::day_start(crate::ui::cost::unix_now()).unwrap();
        let start = day + 20 * HOUR + 54 * 60;
        let plot = Plot {
            start,
            slow: (start - 74, i64::MAX),
            game: false,
        };
        lock(&shared.live).details = {
            let from = devices([]);
            let mut d = std::mem::take(&mut lock(&from.live).details);
            d.gpu_name = Some("Graphics card".into());
            d.gpu_driver = None;
            d.devices.retain(|d| d.id % 2 == 1);
            d.devices[0].name = "Main drive".into();
            d.devices[1].name = "Graphics card".into();
            d
        };
        for (i, (name, maker, ..)) in CAST.into_iter().enumerate() {
            let mut reg = lock(&shared.apps);
            let id = reg.intern(&path(i));
            assert_eq!(id as usize, i + 1);
            let by = if maker.is_empty() {
                "Microsoft Windows"
            } else {
                maker
            };
            let facts = Facts {
                name: name.into(),
                company: by.into(),
                signer: by.into(),
                sign: match path(i).contains(':') {
                    true => Sign::Valid,
                    false => Sign::default(),
                },
                version: "4.2.0".into(),
                ..Facts::default()
            };
            reg.set_facts(id, &facts);
        }
        *lock(&shared.windowed) = Some([BROWSER, GAME, EDITOR, 5, 7, 8, 9, 10].into());
        for (key, value) in [
            ("price_kwh", "0.30"),
            ("temp_max_cpu", "90"),
            ("setup", "done"),
        ] {
            lock(&shared.settings).insert(key.into(), value.into());
            let to = shared.writer.get().unwrap();
            to.send(WriterMsg::Setting(key.into(), value.into()))
                .unwrap();
        }
        let (tx, jobs) = channel();
        shared.control.set(tx).unwrap();
        let mut w = World {
            shared,
            plot,
            jobs,
            dir,
            writer: Some(writer),
        };
        w.fill(i64::MIN);
        w.happened();
        w.now(start);
        w
    }

    /// Writes the history after `since`: seconds, minutes and five minutes, the older the coarser.
    pub fn fill(&self, since: i64) {
        let plot = self.plot;
        let now = plot.start;
        self.shared.write_db(Box::new(move |db| {
            for i in 0..CAST.len() {
                db.insert_app(i as u32 + 1, &path(i), now - 40 * DAY)?;
            }
            let fine = (now - 400) / 60 * 60;
            let minutes = (now - 50 * HOUR) / 300 * 300;
            let first = (now - 31 * DAY) / 300 * 300;
            for (level, from, to) in [
                (Rows::M5, first, minutes),
                (Rows::M1, minutes, fine),
                (Rows::S1, fine, now + 1),
            ] {
                let step = level.secs();
                let times = (from..to)
                    .step_by(step as usize)
                    .filter(|t| *t > since && plot.on(*t));
                let rows: Vec<Row> = times.map(|t| plot.row(t, step)).collect();
                db.write_rows(level, &rows)?;
            }
            for _ in 0..40 {
                db.roll_and_prune(now)?;
            }
            Ok(Reply::Done)
        }));
    }

    /// The events and alerts of the last days.
    fn happened(&self) {
        let now = self.plot.start;
        let event = |ago: i64, kind, app: Option<u32>, subject: &str, detail: &str| Happened {
            t: now - ago * 60 - ago * 7 % 60,
            until: now - ago * 60 - ago * 7 % 60,
            kind,
            who: app.map_or(Who::Nobody, Who::App),
            key: format!("{subject}{ago}"),
            subject: subject.into(),
            detail: detail.into(),
            n: 1,
        };
        #[rustfmt::skip]
        let mut all = vec![
            event(4, Kind::StartupAdded, Some(HELPER), "Update Helper", ""),
            event(21, Kind::AppUpdated, Some(BROWSER), "", "From: 4.1.3\nTo: 4.2.0"),
            event(58, Kind::Mic, Some(5), "", ""),
            event(152, Kind::ExtAdded, Some(BROWSER), "Coupon Finder", "Read and change all your data on all websites"),
            event(145, Kind::Slow, Some(HELPER), "", ""),
            event(262, Kind::NewApp, Some(12), "", ""),
            event(371, Kind::Crash, Some(EDITOR), "", ""),
            event(500, Kind::Start, None, "", ""),
            event(1490, Kind::Slow, Some(HELPER), "", ""),
            event(1562, Kind::Camera, Some(5), "", ""),
            event(1711, Kind::AppRemoved, None, "Old Toolbar", ""),
            event(1804, Kind::ServiceAdded, None, "Driftwood Sync", ""),
        ];
        all[4].until += 16 * 60;
        all[8].until += 22 * 60;
        let to = self.shared.clone();
        on_db(&self.shared, move |c| {
            store::put(c, &all).unwrap();
            c.execute("UPDATE event SET read=1 WHERE t<?1", [now - 100 * 60])
                .unwrap();
            store::refresh(&to, c).unwrap();
        })
        .unwrap();
    }

    /// What the page Alerts has to say, the stutter of the game first.
    pub fn alerts(&self) -> Vec<Alert> {
        let now = self.plot.start;
        let old = |id, cause, app: u32, ago: i64, act| Alert {
            id,
            cause,
            level: Level::Suspicious,
            app: Some(app),
            event: None,
            name: CAST[app as usize - 1].0.into(),
            path: Some(path(app as usize - 1)),
            first: now - ago * 60,
            last: now - ago * 60,
            count: 1,
            live: false,
            value: None,
            usual: None,
            facts: Vec::new(),
            state: FlagState::Acted,
            decided: Some(now - ago * 60 + 90),
            done: Some(act),
        };
        let hm = |ago: i64| fmt::axis_time(now - ago * 60, HOUR);
        let facts = [
            ("Stutters", "14 in 26 minutes".into()),
            ("Longest", "210 ms".into()),
            ("Worst time", format!("{} to {}", hm(12), hm(4))),
            (
                "At the same time",
                "Cloud Drive used the disk, 11 of 14".into(),
            ),
            ("While it ran well", "Only 4% of the time".into()),
        ];
        let stutter = Alert {
            level: Level::Look,
            first: now - 720,
            last: now,
            value: Some(14),
            usual: Some(DRIVE.into()),
            facts: facts.map(|(name, text)| (name.into(), text)).into(),
            state: FlagState::Waiting,
            decided: None,
            done: None,
            ..old(9, Cause::Stutter, GAME, 0, Act::Open)
        };
        vec![
            stutter,
            old(3, Cause::Crash, EDITOR, 371, Act::Open),
            old(2, Cause::Memory, BROWSER, 3050, Act::Restart),
            old(1, Cause::Cpu, HELPER, 4400, Act::End),
            old(0, Cause::Crash, DRIVE, 7270, Act::Open),
        ]
    }

    /// A game was left that stood still again and again.
    pub fn stuttered(&self) {
        self.shared.alerts_waiting.store(1, Relaxed);
        self.shared.alerts_gen.fetch_add(1, Relaxed);
    }

    /// Waits until the history file has answered everything.
    pub fn settle(&self) {
        on_db(&self.shared, |_| ()).unwrap();
    }

    /// The last five minutes up to `t`.
    pub fn now(&mut self, t: i64) {
        let rows: Vec<Row> = (t - 329..=t).map(|t| self.plot.row(t, 1)).collect();
        let last = rows.last().unwrap();
        let apps = pack::decode(&last.apps).unwrap().1;
        let sys = last.sys.clone();
        let mut live = lock(&self.shared.live);
        live.ring = rows.into();
        (live.sys_now, live.now) = (sys, apps);
        live.procs.clear();
        live.proc_now.clear();
        let pid = |i: usize, k: u32| 1200 + i as u32 * 332 + k * 28;
        for (i, made) in CAST.iter().enumerate() {
            let v = self.plot.app(i, t);
            let gone = i as u32 + 1 == HELPER && self.plot.slow.1 <= t;
            if v[2] == 0 || gone {
                continue;
            }
            let count = made.5.max(1);
            // Each has half of what the one before has.
            let whole = 2.0 - 0.5f64.powi(count as i32 - 1);
            for k in 0..count {
                let part = 0.5f64.powi(k as i32) / whole;
                let of = |v: u64| (v as f64 * part) as u64;
                let key = ProcKey {
                    pid: pid(i, k),
                    start: 1,
                };
                live.procs.insert(key, i as u32 + 1);
                live.proc_now.push(ProcNow {
                    key,
                    parent: if k == 0 { 4 } else { pid(i, 0) },
                    app: i as u32 + 1,
                    cpu: of(v[0]) as u16,
                    mem_kb: of(v[2] * 1024),
                    more: Some(ProcMore {
                        cpu: of(v[0] * 1000),
                        read: of(v[3] * 1024),
                        rx: of(v[4] * 1024),
                        gpu: of(v[1]),
                        threads: 12,
                        handles: 340,
                        prio: 8,
                        ..ProcMore::default()
                    }),
                });
            }
        }
        drop(live);
        let fps = 141 + (8.0 * noise(8, t as f64)) as u32;
        let playing = self.plot.game && !matches!(*lock(&self.shared.frames), Live::Off);
        if playing {
            *lock(&self.shared.frames) = Live::Now(Sec {
                app: GAME,
                frames: fps,
                us: 1_000_000,
                slow_us: 11_800,
            });
        }
    }

    /// The game has been played for 26 minutes.
    pub fn play(&mut self) {
        self.plot.game = true;
        self.fill(self.plot.start - 27 * 60);
        let mut sum = Sum::default();
        sum.add(138, 1e6, 1e6 / 91.0);
        let since = Instant::now() - Duration::from_secs(26 * 60 + 20);
        *lock(&self.shared.play) = Some(Play {
            app: GAME,
            key: ProcKey {
                pid: 1864,
                start: 1,
            },
            since,
            left: None,
            sum,
            stutters: crate::hitch::Summary {
                secs: 26 * 60,
                count: 14,
                longest_ms: 210,
                ..Default::default()
            },
        });
        *lock(&self.shared.frames) = Live::Waiting(GAME);
    }

    pub fn leave_game(&self) {
        *lock(&self.shared.frames) = Live::Off;
    }

    /// Does what the control thread would have done to real programs. True when an app was ended.
    pub fn obey(&mut self, now: i64) -> bool {
        let mut ended = false;
        for job in self.jobs.try_iter() {
            let Job::Asked(id, job) = job else { continue };
            let reply = match *job {
                Job::Kill { app, .. } | Job::KillRow { app, .. } => {
                    assert_eq!(app, HELPER);
                    self.plot.slow.1 = now;
                    ended = true;
                    Reply::Action(Report {
                        app,
                        done: 1,
                        ..Report::default()
                    })
                }
                Job::Look(app) => {
                    // As many as the times of the processor are counted with.
                    let count = std::thread::available_parallelism().unwrap().get();
                    let cores = u64::MAX >> (64 - count.min(64));
                    let live = lock(&self.shared.live);
                    let mine = live.proc_now.iter().filter(|p| p.app == app);
                    let procs = mine.map(|p| ProcLook {
                        key: p.key,
                        user: r"PC\Somebody".into(),
                        elevated: Some(false),
                    });
                    Reply::App(Box::new(Look {
                        procs: procs.collect(),
                        cores: Some((cores, cores)),
                        ..Look::default()
                    }))
                }
                other => panic!("{other:?} is not part of the film"),
            };
            lock(&self.shared.replies).push((id, reply));
        }
        ended
    }

    // --- Uninstalling ---

    pub fn installed(&self) -> Vec<App> {
        #[rustfmt::skip]
        let all = [
            ("Harbor Browser", "Harbor Labs", 612, 410, 0),
            (LEFT, "Northbay Media", 4260, 92, 71),
            ("Video Editor", "Northbay Media", 9830, 200, 1),
            ("Comet Courier", "Larkspur Games", 48_200, 330, 0),
            ("Chat Room", "Fieldstone", 388, 61, 0),
            ("Cloud Drive", "Driftwood", 294, 640, 0),
            ("Music Room", "Tidewater Audio", 1830, 33, 0),
            ("Mail Room", "Fieldstone", 310, 420, 0),
            ("Code Bench", "Proofline", 540, 150, 0),
            ("Plain Notes", "Proofline", 24, 700, 0),
            ("Backup", "Driftwood", 95, 365, 1),
            ("Keyboard Lights", "Tidewater Audio", 210, 900, 0),
        ];
        let app = |(name, by, mb, installed, used): (&str, &str, u64, i64, i64)| App {
            id: uninstall::id(Origin::Machine, name),
            origin: Origin::Machine,
            name: name.into(),
            publisher: by.into(),
            version: "4.2.0".into(),
            size: Some(mb * MB),
            date: Some(self.plot.start - installed * DAY),
            last_used: Some(self.plot.start - used * DAY),
            icon: None,
            folder: Some(format!(r"C:\Program Files\{name}").into()),
            named: true,
            how: How::Command(format!(r#""C:\Program Files\{name}\uninstall.exe""#)),
        };
        all.map(app).into()
    }

    /// How far `LEFT` is uninstalled.
    pub fn step(&self, step: Step) {
        let app = self.installed().swap_remove(1);
        *lock(&self.shared.uninstall) = Some(uninstall::Flow { app, step });
    }
}

/// The app that is uninstalled in the film.
pub const LEFT: &str = "Lantern Paint";

pub fn leftovers() -> Vec<Find> {
    let sid = || Hive::User("S-1-5-21-1".into());
    let home = r"C:\Users\Somebody";
    let folder = |p: &str| What::Folder(p.into());
    #[rustfmt::skip]
    let all = [
        (folder(&format!(r"{home}\AppData\Roaming\Northbay\{LEFT}")), "Data of Lantern Paint, by maker and name", 186),
        (folder(&format!(r"{home}\AppData\Local\{LEFT}")), "Has exactly the name of Lantern Paint", 61),
        (folder(&format!(r"C:\Program Files\{LEFT}")), "Lantern Paint was installed here", 48),
        (folder(&format!(r"C:\ProgramData\Northbay\{LEFT}")), "Data of Lantern Paint, by maker and name", 9),
        (What::File(format!(r"{home}\Desktop\{LEFT}.lnk").into()), "Started a program of Lantern Paint that is gone", 0),
        (What::Key(sid(), format!(r"Software\Northbay\{LEFT}")), "Data of Lantern Paint, by maker and name", 0),
        (What::Value(sid(), r"Software\Microsoft\Windows\CurrentVersion\Run".into(), "LanternPaintTray".into()), "Started a program of Lantern Paint that is gone", 0),
        (What::Service("LanternPaintUpdate".into()), "Started a program of Lantern Paint that is gone", 0),
        (folder(&format!(r"{home}\AppData\Local\{LEFT} Brushes")), "Has a similar name", 96),
    ];
    let find = |(what, why, mb): (What, &str, u64)| {
        let file = matches!(what, What::Folder(_) | What::File(_));
        let class = match mb {
            96 => Class::Probably,
            _ => Class::Sure,
        };
        Find {
            what,
            why: why.into(),
            class,
            size: file.then_some((mb * MB).max(2048)),
            ticked: class == Class::Sure,
        }
    };
    all.map(find).into()
}

pub fn removed() -> Outcome {
    Outcome {
        files: 5,
        bytes: 304 * MB,
        entries: 3,
        kept: vec![],
        backup: Some("1.reg".into()),
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = self.shared.writer.get().unwrap().send(WriterMsg::Stop);
        let _ = self.writer.take().unwrap().join();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Icons for all apps, wherever a page shows them.
pub fn icons(ui: &mut Ui, scale: f32) {
    let px = (ICON * scale).round() as u32;
    for (i, made) in CAST.iter().enumerate() {
        let icon = (!made.1.is_empty()).then(|| icon(made.2, made.3, px));
        ui.icons.fill(i as u32 + 1, px, icon);
    }
}

/// The icon of the app with this name, for pages that number theirs themselves.
pub fn icon_of(name: &str, scale: f32) -> Vec<u8> {
    let made = CAST.iter().find(|a| a.0 == name);
    let (name, color) = made.map_or(("widget_2", 0x8A5A2B), |a| (a.2, a.3));
    icon(name, color, (ICON * scale).round() as u32)
}

/// White on a tile with round corners.
fn icon(name: &str, color: u32, px: u32) -> Vec<u8> {
    let mut g = Gfx::offscreen_clear(px, px, 96.0 * px as f32 / 20.0).expect("gfx");
    let solid = Color(0xFF00_0000 | color);
    let top = kit::mix(solid, Color(0xFFFF_FFFF), 0.18);
    let edge = Color(0x30FF_FFFF);
    g.begin(Color(0));
    g.shaded(
        rect(0.0, 0.0, 20.0, 20.0),
        5.0,
        (top, solid),
        (edge, Color(0)),
    );
    g.icon(name, rect(3.5, 3.5, 13.0, 13.0), Color(0xFFFF_FFFF));
    assert!(!g.end());
    g.drawn().to_vec()
}
