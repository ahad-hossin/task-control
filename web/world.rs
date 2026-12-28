//! The PC the page shows: apps that do not exist, what they have used for a month, and what they do
//! now. Like the one of the film in `src/ui/window/layers/film/world.rs`, but it goes on for as long
//! as somebody looks, and it does what it is told.

use std::cell::{Cell, RefCell};
use std::result::Result;
use std::sync::mpsc::{channel, Receiver};

use super::*;
use crate::ai::{FlagState, Level};
use crate::alerts::{Act, Alert, Cause};
use crate::control::{Job, Look, ProcLook, Report, State};
use crate::events::{store, Event as Happened, Kind, Who};
use crate::facts::{Facts, Sign};
use crate::model::{Level as Rows, Row, *};
use crate::pack;
use crate::ui::appicons::ICON;
use crate::ui::fmt;
use crate::recorder::{Details, DeviceInfo, DEV_DISK, DEV_GPU, DEV_VOLUME};
use crate::system::disks::{Health, Stored};
use crate::system::locks::{Found, Holder};
use crate::system::services::{Care, Run, Service};
use crate::system::startup::{Item, Source};
use crate::uninstall::{self, App, Class, Find, Flow, Hive, How, Notes, Origin, Outcome, Step, What};

pub const BROWSER: u32 = 1;
pub const HELPER: u32 = 2;
pub const GAME: u32 = 3;
const EDITOR: u32 = 4;
const DRIVE: u32 = 6;
const CODE: u32 = 9;

const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;
const MB: u64 = 1 << 20;

/// Name, maker, icon, its color, CPU and GPU in 0.01%, memory in MB, disk and network in KB/s,
/// processes. Without a maker it belongs to Windows.
type Actor = (&'static str, &'static str, &'static str, u32, [u64; 5], u32);
#[rustfmt::skip]
const CAST: [Actor; 22] = [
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

/// What happens on that PC. The page goes on from `start`.
#[derive(Clone, Copy)]
pub struct Plot {
    pub start: i64,
    /// Apps that were ended, and from when until when they are gone. Everything comes back, so that
    /// there is always something to see.
    gone: [(u32, i64, i64); 12],
    /// Apps that are suspended, one bit for each.
    still: u32,
}

/// So long one app works hard, and then it is another one's turn.
const TURN: i64 = 150;
/// The first one has already begun when the page is opened.
const BEGUN: i64 = 74;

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
        match before.iter_mut().any(|b| (b.0..b.1).contains(&t)) {
            true => 0.9,
            false => self.works(HELPER, t),
        }
    }

    /// How hard app `id` works in its turn, from 0 to 1.
    fn works(&self, id: u32, t: i64) -> f64 {
        const TURNS: [u32; 6] = [HELPER, EDITOR, DRIVE, BROWSER, HELPER, CODE];
        let since = t - (self.start - BEGUN);
        let (turn, at) = (since.div_euclid(TURN), since.rem_euclid(TURN));
        let mine = since >= 0 && TURNS[turn as usize % TURNS.len()] == id;
        // It has some calm around it, which is not always the same.
        let from = if turn == 0 { 0 } else { 15 + (turn * 7) % 20 };
        let to = 95 + (turn * 13) % 30;
        if !mine || !(from..to).contains(&at) {
            return 0.0;
        }
        ((at - from + 1) as f64 / 5.0).min(1.0)
    }

    fn is_gone(&self, id: u32, t: i64) -> bool {
        self.gone.iter().any(|g| g.0 == id && (g.1..g.2).contains(&t))
    }

    fn playing(&self, t: i64) -> bool {
        if t > self.start - 27 * 60 {
            return false;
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
        if self.is_gone(id, t) {
            return [0; 5];
        }
        if self.still >> id & 1 != 0 && t > self.start {
            return [0, 0, v[2], 0, 0];
        }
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
        if !old {
            // Now and then each has something to do for some seconds.
            let bit = ((noise(id + 200, t as f64 / 7.0) - 0.8) * 5.0).max(0.0);
            let hard = self.works(id, t);
            let more: [f64; 5] = match id {
                EDITOR => [3900.0, 3300.0, 1400.0, 52_000.0, 0.0],
                DRIVE => [900.0, 0.0, 160.0, 74_000.0, 9200.0],
                BROWSER => [2700.0, 1900.0, 900.0, 3100.0, 5400.0],
                CODE => [6100.0, 0.0, 1100.0, 21_000.0, 0.0],
                _ => [0.0; 5],
            };
            let small = [420.0, 160.0, 0.0, 900.0, if v[4] > 0 { 700.0 } else { 0.0 }];
            for f in 0..5 {
                let own = if v[0] > 0 && !CAST[i].1.is_empty() { bit * small[f] } else { 0.0 };
                v[f] += (hard * more[f] + own) as u64;
            }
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
            (S_COMMIT_KB, sum(2) * 1024 * 3 / 2 + (5 << 20)),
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
}

/// An app or device with these values, and no others.
fn entry(id: u32, fields: &[(usize, u64)]) -> Entry {
    let mut e = Entry {
        id,
        ..Entry::default()
    };
    for &(i, v) in fields {
        e.v[i] = v;
        e.mask |= 1 << i;
    }
    e
}

fn row(t: i64, cpu: u64) -> Row {
    let mut sys = SysVals {
        n: 1,
        ..SysVals::default()
    };
    sys.v[S_CPU] = Some(cpu);
    Row {
        t,
        sys,
        dev: Vec::new(),
        apps: Vec::new(),
        by_dev: Vec::new(),
    }
}

thread_local! {
    /// Starts with Windows, and stands in for Task Manager.
    pub static LOGON: Cell<bool> = const { Cell::new(true) };
    pub static REPLACES: Cell<bool> = const { Cell::new(false) };
}

impl World {
    /// With a month of history. It is made up, stored and asked for as on a real PC.
    pub fn new() -> World {
        let shared = Shared::new(Some(r"C:\ProgramData\Task Control".into()));
        crate::recorder::spawn_writer(shared.clone());
        let start = crate::ui::cost::unix_now();
        let plot = Plot {
            start,
            gone: [(0, 0, 0); 12],
            still: 0,
        };
        let device = |id, kind, name: &str| DeviceInfo {
            id,
            kind,
            key: name.into(),
            name: name.into(),
        };
        lock(&shared.live).details = Details {
            uptime_s: Some(3 * 86_400 + 4 * 3600 + 5),
            cpu_mhz: Some(4200),
            mem_reserved_kb: Some(300 * 1024),
            mem_cached_kb: Some(9 << 20),
            page_files: Some(vec![crate::system::pagefile::File {
                path: r"C:\pagefile.sys".into(),
                size: 5 << 30,
                used: 141 << 20,
                peak: 160 << 20,
            }]),
            disk_response_us: Some(420),
            gpu_name: Some("Graphics card".into()),
            gpu_driver: None,
            gpu_power_pct: None,
            devices: vec![
                device(1, DEV_DISK, "Main drive"),
                device(3, DEV_GPU, "Graphics card"),
            ],
            cores: Vec::new(),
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
            let _ = to.send(WriterMsg::Setting(key.into(), value.into()));
        }
        *lock(&shared.cpu_temp) = crate::sensors::pawnio::State::Ready {
            version: "2.1.0".into(),
            ours: true,
        };
        let (tx, jobs) = channel();
        let _ = shared.control.set(tx);
        let mut w = World {
            shared,
            plot,
            jobs,
        };
        MADE.set(Made {
            installed: installed(start),
            startup: startup(),
            services: services(),
            alerts: alerts(start),
        });
        w.fill();
        w.happened();
        w.now(start);
        w
    }

    /// Writes the history: seconds, minutes and five minutes, the older the coarser.
    fn fill(&self) {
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
                    .filter(|t| plot.on(*t));
                let rows: Vec<Row> = times.map(|t| plot.row(t, step)).collect();
                db.write_rows(level, &rows)?;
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
        self.shared.write_db(Box::new(move |db| {
            let c = db.conn();
            store::put(c, &all)?;
            c.execute("UPDATE event SET read=1 WHERE t<?1", [now - 100 * 60])?;
            store::refresh(&to, c)?;
            Ok(Reply::Done)
        }));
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
            if v[2] == 0 {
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
    }

    /// One more second. It goes into the history too.
    pub fn next(&mut self, t: i64) {
        self.now(t);
        if let Some(writer) = self.shared.writer.get() {
            let _ = writer.send(WriterMsg::Row(self.plot.row(t, 1)));
        }
        // Who was suspended or ended long ago makes room.
        for g in &mut self.plot.gone {
            if g.2 < t - 400 {
                *g = (0, 0, 0);
            }
        }
        uninstalling(&self.shared);
    }

    fn end(&mut self, app: u32, now: i64) {
        if let Some(free) = self.plot.gone.iter_mut().find(|g| g.0 == 0) {
            *free = (app, now, now + 25);
        }
    }

    /// Does what the control thread would have done to real programs. True when that changes what
    /// is to be seen now.
    pub fn obey(&mut self, now: i64) -> bool {
        let mut changed = false;
        let jobs: Vec<Job> = self.jobs.try_iter().collect();
        for job in jobs {
            let Job::Asked(id, job) = job else { continue };
            changed = true;
            let ok = |app| {
                Reply::Action(Report {
                    app,
                    done: 1,
                    ..Report::default()
                })
            };
            let shared = self.shared.clone();
            let rule = |app: u32, set: &dyn Fn(&mut State)| {
                set(lock(&shared.rules).apps.entry(app).or_default());
                shared.rules_gen.fetch_add(1, Relaxed);
                ok(app)
            };
            let mine = |app: u32| -> Vec<ProcKey> {
                let live = lock(&shared.live);
                let mine = live.proc_now.iter().filter(|p| p.app == app);
                mine.map(|p| p.key).collect()
            };
            let reply = match *job {
                Job::Kill { app, .. } | Job::KillRow { app, .. } | Job::KillTree { app, .. } => {
                    self.end(app, now);
                    ok(app)
                }
                Job::Restart(app) => {
                    self.end(app, now);
                    self.plot.gone.iter_mut().for_each(|g| {
                        if g.0 == app && g.1 == now {
                            g.2 = now + 2;
                        }
                    });
                    ok(app)
                }
                Job::Look(app) => {
                    let live = lock(&self.shared.live);
                    let mine = live.proc_now.iter().filter(|p| p.app == app);
                    let procs = mine.map(|p| ProcLook {
                        key: p.key,
                        user: r"PC\Somebody".into(),
                        elevated: Some(false),
                    });
                    Reply::App(Box::new(Look {
                        procs: procs.collect(),
                        cores: Some((0xFFFF, 0xFFFF)),
                        ..Look::default()
                    }))
                }
                Job::Suspend(app) | Job::SuspendOne(app, _) => {
                    let frozen = mine(app);
                    self.plot.still |= 1 << app;
                    rule(app, &|s| {
                        s.paused = true;
                        s.frozen.clone_from(&frozen);
                    })
                }
                Job::Resume(app) | Job::ResumeOne(app, _) => {
                    self.plot.still &= !(1 << app);
                    rule(app, &|s| {
                        s.paused = false;
                        s.frozen.clear();
                    })
                }
                Job::Disable(app, on) => {
                    if on {
                        self.end(app, now);
                    }
                    rule(app, &|s| s.disabled = on.then_some(true))
                }
                Job::Network(app, on) => rule(app, &|s| s.blocked = on.then_some(true)),
                Job::Priority(app, prio) => rule(app, &|s| s.prio = prio),
                Job::Efficiency(app, on) => rule(app, &|s| s.efficiency = on),
                Job::Cores { app, mask, keep } => {
                    rule(app, &|s| s.cores = mask.filter(|_| keep))
                }
                Job::Auto(app, auto) => rule(app, &|s| s.auto = auto),
                Job::CommandLine(app, _) => Reply::Action(Report {
                    app,
                    done: 1,
                    note: Some(format!(r#""{}" --minimized"#, path(app as usize - 1))),
                    ..Report::default()
                }),
                Job::Game(app, _) | Job::Reveal(app) | Job::Open(app) => ok(app),
                _ => Reply::Failed,
            };
            self.shared.reply(id, reply);
        }
        changed
    }
}

// --- What Windows would have said ---

/// Everything that does not change with time. The build puts these in place of what asks Windows.
#[derive(Default)]
struct Made {
    installed: Vec<App>,
    startup: Vec<Item>,
    services: Vec<Service>,
    alerts: Vec<Alert>,
}

thread_local! {
    static MADE: RefCell<Made> = RefCell::default();
}

pub fn list_apps() -> Result<Vec<App>, String> {
    Ok(MADE.with_borrow(|m| m.installed.clone()))
}

pub fn list_startup() -> windows::core::Result<Vec<Item>> {
    Ok(MADE.with_borrow(|m| m.startup.clone()))
}

pub fn switch(id: &str, on: bool) -> windows::core::Result<()> {
    MADE.with_borrow_mut(|m| {
        let mine = m.startup.iter_mut().filter(|i| i.id == id);
        mine.for_each(|i| i.enabled = on);
    });
    Ok(())
}

pub fn list_services() -> windows::core::Result<Vec<Service>> {
    Ok(MADE.with_borrow(|m| m.services.clone()))
}

pub fn turn(id: &str, on: bool) -> Result<(), String> {
    MADE.with_borrow_mut(|m| {
        for s in m.services.iter_mut().filter(|s| s.id == id) {
            (s.run, s.can_stop) = (if on { Run::Running } else { Run::Stopped }, on);
        }
    });
    Ok(())
}

pub fn list_alerts() -> Vec<Alert> {
    MADE.with_borrow(|m| m.alerts.clone())
}

pub fn decide(shared: &Shared, id: i64, state: FlagState, done: Option<Act>) {
    let waits = MADE.with_borrow_mut(|m| {
        for a in m.alerts.iter_mut().filter(|a| a.id == id) {
            (a.state, a.done) = (state, done);
            a.decided = Some(crate::ui::cost::unix_now());
        }
        m.alerts.iter().filter(|a| a.state == FlagState::Waiting).count()
    });
    shared.alerts_waiting.store(waits as u32, Relaxed);
    shared.alerts_gen.fetch_add(1, Relaxed);
}

pub fn holders(file: &str) -> Result<Found, String> {
    let holder = |pid, name: &str| Holder {
        key: ProcKey { pid, start: 1 },
        name: name.into(),
        service: None,
        critical: false,
    };
    let mut holders = vec![holder(3856, "Code Bench"), holder(4520, "Backup")];
    if file.to_lowercase().ends_with(".sys") {
        holders = Vec::new();
    }
    Ok(Found {
        holders,
        files: 1,
        complete: true,
    })
}

pub fn list_disks() -> Vec<Stored> {
    let now = crate::ui::cost::unix_now();
    let stored = |kind, key: &str, name: &str, health| Stored {
        kind,
        key: key.into(),
        name: name.into(),
        t: now - 1200,
        health,
    };
    let good = Health {
        state: 0,
        known: true,
        temp_c: Some(41),
        wear: Some(3),
        spare: Some(100),
        hours: Some(5210),
        written: Some(18 << 40),
        errors: Some(0),
    };
    let old = Health {
        temp_c: Some(37),
        wear: Some(61),
        hours: Some(21_480),
        written: Some(212 << 40),
        ..good.clone()
    };
    vec![
        stored(DEV_DISK, "d0", "Main drive", good),
        stored(DEV_DISK, "d1", "Old drive", old),
        stored(DEV_VOLUME, "v0", "C: Windows", Health::default()),
        stored(DEV_VOLUME, "v1", "D: Data", Health::default()),
    ]
}

/// One look every hour for 20 days, getting fuller.
pub fn list_space(key: &str) -> Vec<(i64, u64, u64)> {
    let now = crate::ui::cost::unix_now();
    let (total, used, more) = match key {
        "v0" => (500u64 << 30, 288u64, 5),
        _ => (2000 << 30, 860, 9),
    };
    let rows = (0..480i64).map(|i| {
        let full = used + i as u64 / more + (6.0 * noise(77, i as f64 / 9.0)) as u64;
        (now - (480 - i) * 3600, total - (full << 30), total)
    });
    rows.collect()
}

// --- Uninstalling: the same steps as on a real PC, each a second or two long ---

pub fn begin(shared: &Shared, app: App) {
    let since = crate::ui::cost::unix_now();
    let step = Step::Running { since };
    *lock(&shared.uninstall) = Some(Flow { app, step });
    shared.post(crate::ui::WM_QUERY_DONE);
}

pub fn remove(shared: &Shared, ticked: &[What]) {
    if let Some(flow) = &mut *lock(&shared.uninstall) {
        let of = ticked.len() as u32;
        flow.step = Step::Removing { done: 0, of };
    }
    shared.post(crate::ui::WM_QUERY_DONE);
}

/// Once a second.
fn uninstalling(shared: &Shared) {
    let now = crate::ui::cost::unix_now();
    let mut flow = lock(&shared.uninstall);
    let Some(Flow { app, step }) = &mut *flow else {
        return;
    };
    let next = match step {
        Step::Running { since } if *since + 3 <= now => Step::Searching,
        Step::Searching => Step::Finds(leftovers(app), Notes::default()),
        Step::Removing { done, of } if *done < *of => Step::Removing {
            done: (*done + 4).min(*of),
            of: *of,
        },
        Step::Removing { .. } => {
            let id = app.id.clone();
            MADE.with_borrow_mut(|m| m.installed.retain(|a| a.id != id));
            Step::Done(removed())
        }
        _ => return,
    };
    *step = next;
    drop(flow);
    shared.post(crate::ui::WM_QUERY_DONE);
}

/// What the page Alerts has to say, the stutter of the game first.
fn alerts(now: i64) -> Vec<Alert> {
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


/// What starts with that PC: name, maker, and whether it is on.
fn startup() -> Vec<Item> {
    let all = [
        ("Chat Room", "Fieldstone", true),
        ("Cloud Drive", "Driftwood", true),
        ("Keyboard Lights", "Tidewater Audio", true),
        ("Mail Room", "Fieldstone", true),
        ("Music Room", "Tidewater Audio", false),
        ("Update Helper", "Harbor Labs", true),
    ];
    let item = |(name, by, enabled): (&str, &str, bool)| Item {
        source: Source::RunUser,
        id: name.into(),
        name: name.into(),
        command: format!(r#""C:\Program Files\{name}\{name}.exe" --minimized"#),
        file: Some(format!(r"C:\Program Files\{name}\{name}.exe").into()),
        publisher: by.into(),
        enabled,
        locked: None,
    };
    all.map(item).into()
}

fn services() -> Vec<Service> {
    use Care::{Free, Never, Warn};
    let core = Never("Windows cannot run without it");
    let net = Warn("The network and the internet may stop working");
    #[rustfmt::skip]
    let all = [
        ("Audio", "Plays the sound of all programs.", true, Free),
        ("Bluetooth Support", "Finds and connects Bluetooth devices.", false, Free),
        ("Driftwood Sync", "Keeps the files of Cloud Drive the same everywhere.", true, Free),
        ("Font Cache", "Keeps fonts ready, so that programs start faster.", true, Free),
        ("Harbor Update", "Looks for new versions of Harbor Browser.", true, Free),
        ("Network List", "Knows the networks this PC has been in.", true, net),
        ("Print Spooler", "Sends documents to the printer.", true, Free),
        ("Remote Registry", "Lets others change the registry over the network.", false, Free),
        ("Search Indexer", "Remembers what is in your files, for the search.", true, Free),
        ("Sign-in Helper", "Lets you sign in to Windows.", true, core),
        ("Themes", "Draws the look of the desktop.", true, Free),
        ("Update Orchestrator", "Checks for updates of Windows and installs them.", true, core),
    ];
    let service = |(name, about, on, care): (&str, &str, bool, Care)| Service {
        id: name.to_lowercase().replace(' ', ""),
        name: name.into(),
        about: about.into(),
        path: r"C:\Windows\System32\svchost.exe -k netsvcs -p".into(),
        pid: 0,
        run: if on { Run::Running } else { Run::Stopped },
        start: if on { 2 } else { 3 },
        driver: false,
        can_stop: on,
        care,
    };
    all.map(service).into()
}

fn installed(now: i64) -> Vec<App> {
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
        date: Some(now - installed * DAY),
        last_used: Some(now - used * DAY),
        icon: Some(format!(r"C:\Program Files\{name}\{name}.exe").into()),
        folder: Some(format!(r"C:\Program Files\{name}").into()),
        named: true,
        how: How::Command(format!(r#""C:\Program Files\{name}\uninstall.exe""#)),
    };
    all.map(app).into()
}

/// Not used any more, so its page says so.
const LEFT: &str = "Lantern Paint";

fn leftovers(app: &App) -> Vec<Find> {
    let (name, by) = (&app.name, &app.publisher);
    let own = format!("Has exactly the name of {name}");
    let made = format!("Data of {name}, by maker and name");
    let ran = format!("Started a program of {name} that is gone");
    let was = format!("{name} was installed here");
    let similar = "Has a similar name".to_string();
    let short = name.replace(' ', "");
    let sid = || Hive::User("S-1-5-21-1".into());
    let home = r"C:\Users\Somebody";
    let folder = |p: &str| What::Folder(p.into());
    #[rustfmt::skip]
    let all = [
        (folder(&format!(r"{home}\AppData\Roaming\{by}\{name}")), &made, 186),
        (folder(&format!(r"{home}\AppData\Local\{name}")), &own, 61),
        (folder(&format!(r"C:\Program Files\{name}")), &was, 48),
        (folder(&format!(r"C:\ProgramData\{by}\{name}")), &made, 9),
        (What::File(format!(r"{home}\Desktop\{name}.lnk").into()), &ran, 0),
        (What::Key(sid(), format!(r"Software\{by}\{name}")), &made, 0),
        (What::Value(sid(), r"Software\Microsoft\Windows\CurrentVersion\Run".into(), format!("{short}Tray")), &ran, 0),
        (What::Service(format!("{short}Update")), &ran, 0),
        (folder(&format!(r"{home}\AppData\Local\{name} Extras")), &similar, 96),
    ];
    let find = |(what, why, mb): (What, &String, u64)| {
        let file = matches!(what, What::Folder(_) | What::File(_));
        let class = match mb {
            96 => Class::Probably,
            _ => Class::Sure,
        };
        Find {
            what,
            why: why.clone(),
            class,
            size: file.then_some((mb * MB).max(2048)),
            ticked: class == Class::Sure,
        }
    };
    all.map(find).into()
}

fn removed() -> Outcome {
    Outcome {
        files: 5,
        bytes: 304 * MB,
        entries: 3,
        kept: vec![],
        backup: Some("1.reg".into()),
    }
}

/// What Windows would have found in a file. Its own programs have no icon here.
pub fn icon_of(path: &str, px: u32) -> Option<Vec<u8>> {
    let made = CAST.iter().find(|a| path.contains(a.0));
    let (name, color) = match made {
        Some((_, "", ..)) => return None,
        Some((_, _, name, color, ..)) => (*name, *color),
        None if path.contains("Program Files") => ("widget_2", 0x8A5A2B),
        None => return None,
    };
    Some(icon(name, color, px))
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
