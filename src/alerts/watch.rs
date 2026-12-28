//! The sampler's part of the alerts. It has the values of every second anyway: here they become
//! minutes for `rules`. It also keeps what somebody works in, and looks for windows that hang.
//!
//! Nothing here waits. What is usual is read by the writer thread, a day at a time, and comes back
//! through a channel.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::Arc;

use super::rules::{self, workshop, Minute, Rules, Temp, Use, World};
use super::store::{put, tidy, Found};
use super::{hang, refresh, text, unix_now, Cause, DAY};
use crate::apps::{self, AppKind, AppMeta};
use crate::control::guard_of;
use crate::dump;
use crate::model::{
    Entry, ProcKey, ProcNow, SysVals, A_CPU, A_DISK_R, A_DISK_W, A_GPU, A_MEM, A_NET_RX, A_NET_TX,
    D_TEMP, S_CPU_TEMP, S_MEM, S_MEM_TOTAL,
};
use crate::pack;
use crate::recorder::{lock, Reply, Shared, DEV_DISK, DEV_GPU};

/// Seconds between two values after which nobody knows what happened in between.
const GAP: i64 = 10;
/// A window that hangs for this long is told.
const HANGS: i64 = 15;
/// Seconds it must react again until that is over.
const REACTS: i64 = 3;
const HOUR: i64 = 3600;
const LATE: i64 = 600;
/// Limits where the user has set none, in 0.1 °C: processor, graphics card, disk. Makers let their
/// parts reach nearly this and slow them down there.
const LIMITS: [(&str, u64); 3] = [
    ("temp_max_cpu", 1000),
    ("temp_max_gpu", 950),
    ("temp_max_disk", 800),
];

/// As the user has set them, or else as in `LIMITS`.
pub(crate) fn limits(shared: &Shared) -> [u64; 3] {
    let all = lock(&shared.settings);
    LIMITS.map(|(key, or)| {
        let own = all.get(key).and_then(|v| v.parse::<u64>().ok());
        own.filter(|l| (40..=120).contains(l))
            .map_or(or, |l| l * 10)
    })
}

#[derive(Default)]
struct Hang {
    since: i64,
    seen: i64,
    told: bool,
    /// Not one to be told, as long as it lasts.
    spared: bool,
}

/// One part of the history: the app lists of its rows, or nothing more to come.
type Part = Vec<(i64, u32, Vec<Entry>)>;

pub(crate) struct Watch {
    rules: Rules,
    /// Sums of the minute that runs, and its seconds.
    sums: HashMap<u32, Use>,
    secs: u64,
    minute: i64,
    last: i64,
    cpu_temp: (u64, u64),
    net: bool,
    uses: Vec<Use>,
    front: Option<(isize, u32)>,
    hangs: HashMap<u32, Hang>,
    tx: Sender<Part>,
    rx: Receiver<Part>,
    /// The history has been read up to here, and asked for up to there.
    read: i64,
    asked: Option<i64>,
}

impl Default for Watch {
    fn default() -> Watch {
        let (tx, rx) = channel();
        Watch {
            rules: Rules::default(),
            sums: HashMap::new(),
            secs: 0,
            minute: 0,
            last: 0,
            cpu_temp: (0, 0),
            net: true,
            uses: Vec::new(),
            front: None,
            hangs: HashMap::new(),
            tx,
            rx,
            read: 0,
            asked: None,
        }
    }
}

/// What the sampler knows of this second.
pub(crate) struct Now<'a> {
    pub t: i64,
    pub cores: u32,
    pub sys: &'a SysVals,
    pub dev: &'a [u8],
    /// Every running app, empty when that is not known.
    pub cur: &'a [Entry],
    pub apps: &'a HashMap<ProcKey, u32>,
    pub procs: &'a [ProcNow],
    /// Whether what apps send was counted.
    pub net: bool,
}

/// What the rules ask, answered from this second.
struct Live<'a> {
    shared: &'a Shared,
    procs: &'a [ProcNow],
    /// Looked up when it is first asked for.
    windows: std::cell::OnceCell<HashSet<u32>>,
}

impl Live<'_> {
    /// The app and those that started it, without the parts of Windows: whoever clicks on the
    /// desktop does not work in what was once started from there.
    fn line(&self, app: u32) -> Vec<u32> {
        let mut out = vec![app];
        let mut at: Vec<&ProcNow> = self
            .procs
            .iter()
            .filter(|p| p.app == app)
            .take(64)
            .collect();
        // Parents of parents: the chain of a program from a build is about this long.
        for _ in 0..8 {
            let up: Vec<_> = at
                .iter()
                .filter_map(|c| {
                    let parent = |p: &&ProcNow| {
                        p.key.pid == c.parent && p.key.start <= c.key.start && p.key != c.key
                    };
                    self.procs.iter().find(parent)
                })
                .collect();
            if up.is_empty() {
                break;
            }
            for p in &up {
                if !out.contains(&p.app) && !self.windows_own(p.app) {
                    out.push(p.app);
                }
            }
            at = up;
        }
        out
    }

    fn windows_own(&self, app: u32) -> bool {
        self.meta(app)
            .is_none_or(|m| apps::kind(&m, true) == AppKind::Windows)
    }

    fn front(&self, app: u32) -> Option<i64> {
        lock(&self.shared.alerts.front).get(&app).copied()
    }
}

impl World for Live<'_> {
    fn meta(&self, app: u32) -> Option<AppMeta> {
        lock(&self.shared.apps).meta(app).cloned()
    }

    fn worked(&self, app: u32) -> Option<i64> {
        let line = self.line(app);
        line.into_iter().filter_map(|a| self.front(a)).max()
    }

    fn window(&self, app: u32) -> bool {
        let with = self.windows.get_or_init(|| {
            let pids: HashSet<u32> = hang::windows().into_iter().collect();
            let with = self.procs.iter().filter(|p| pids.contains(&p.key.pid));
            with.map(|p| p.app).collect()
        });
        self.line(app).iter().any(|a| with.contains(a))
    }

    fn typed(&self, app: u32, since: i64) -> bool {
        self.line(app).into_iter().skip(1).any(|a| {
            self.front(a).is_some_and(|t| t >= since)
                && self.meta(a).is_some_and(|m| workshop(&m.path))
        })
    }

    fn from(&self) -> Option<i64> {
        lock(&self.shared.settings).get("events_from")?.parse().ok()
    }
}

fn send(shared: &Arc<Shared>, found: Vec<Found>) {
    if found.is_empty() {
        return;
    }
    let to = shared.clone();
    shared.write_db(Box::new(move |db| {
        put(&to, db.conn(), &found, unix_now())?;
        Ok(Reply::Done)
    }));
}

impl Watch {
    /// Called by the sampler for each row.
    pub fn tick(&mut self, shared: &Arc<Shared>, now: &Now) {
        let t = now.t;
        if t <= self.last || t - self.last > GAP {
            self.rest(shared);
            (self.sums, self.secs, self.minute) = (HashMap::new(), 0, t.div_euclid(60));
        }
        self.last = t;
        let live = Live {
            shared,
            procs: now.procs,
            windows: std::cell::OnceCell::new(),
        };
        let app_of = |pid: u32| now.apps.iter().find(|p| p.0.pid == pid).map(|p| *p.1);
        let front = hang::front(self.front);
        // A new window: whose is it? A process that is not known yet is asked for again.
        let same = front.is_some() && front.map(|f| f.0) == self.front.map(|f| f.0);
        if let Some((_, pid)) = front {
            let app = live.procs.iter().find(|p| p.key.pid == pid).map(|p| p.app);
            if let Some(app) = app {
                lock(&shared.alerts.front).insert(app, t);
            } else if same {
                self.front = None;
            }
        }
        self.front = front;
        self.hanging(shared, now, &live, app_of);
        self.add(now);
        self.history(shared, t);
        if t.div_euclid(60) == self.minute {
            return;
        }
        self.minute = t.div_euclid(60);
        if self.secs >= 30 && !now.cur.is_empty() {
            let found = self.close(shared, now, &live);
            send(shared, found);
        }
        self.sums.clear();
        (self.secs, self.cpu_temp, self.net) = (0, (0, 0), true);
    }

    /// Recording stops, or nobody knows what happened since the last value.
    pub fn rest(&mut self, shared: &Arc<Shared>) {
        let live = Live {
            shared,
            procs: &[],
            windows: std::cell::OnceCell::new(),
        };
        let mut found = self.rules.rest(self.last, &live);
        for (app, h) in self.hangs.drain().filter(|h| h.1.told) {
            found.extend(over(&live, app, &h, None));
        }
        self.front = None;
        lock(&shared.alerts.hung).clear();
        send(shared, found);
    }

    fn add(&mut self, now: &Now) {
        self.secs += 1;
        self.net &= now.net;
        if let Some(v) = now.sys.v[S_CPU_TEMP] {
            self.cpu_temp = (self.cpu_temp.0 + v, self.cpu_temp.1 + 1);
        }
        for e in now.cur {
            let u = self.sums.entry(e.id).or_default();
            u.app = e.id;
            u.cpu += e.v[A_CPU];
            u.gpu += e.v[A_GPU];
            u.read += e.v[A_DISK_R];
            u.write += e.v[A_DISK_W];
            u.down += e.v[A_NET_RX];
            u.up += e.v[A_NET_TX];
        }
    }

    /// The minute is over.
    fn close(&mut self, shared: &Arc<Shared>, now: &Now, live: &Live) -> Vec<Found> {
        self.uses.clear();
        let secs = self.secs;
        let rate = |v: u64| v / 1024 / secs;
        // Memory as it is now; an app that has ended has none.
        for e in now.cur {
            let Some(u) = self.sums.get(&e.id) else {
                continue;
            };
            self.uses.push(Use {
                app: e.id,
                cpu: u.cpu / secs,
                gpu: u.gpu / secs,
                mem: e.v[A_MEM],
                read: rate(u.read),
                write: rate(u.write),
                down: rate(u.down),
                up: rate(u.up),
            });
        }
        // Programs that start and end all the time are gone by now, but not what they used.
        let gone = self.sums.values().filter(|u| u.cpu / secs >= 100);
        for u in gone {
            if !self.uses.iter().any(|x| x.app == u.app) {
                self.uses.push(Use {
                    cpu: u.cpu / secs,
                    gpu: u.gpu / secs,
                    mem: 0,
                    read: rate(u.read),
                    write: rate(u.write),
                    down: rate(u.down),
                    up: rate(u.up),
                    ..*u
                });
            }
        }
        let temps = self.temps(shared, now);
        let v = &now.sys.v;
        self.rules.minute(
            &Minute {
                t: now.t,
                cores: now.cores,
                mem: v[S_MEM].zip(v[S_MEM_TOTAL]),
                net: self.net,
                temps: &temps,
                apps: &self.uses,
            },
            live,
        )
    }

    fn temps(&self, shared: &Shared, now: &Now) -> Vec<Temp> {
        let limits = limits(shared);
        let mut out = Vec::new();
        if let Some(value) = self.cpu_temp.0.checked_div(self.cpu_temp.1) {
            out.push(Temp {
                key: "cpu".into(),
                name: text::PROCESSOR.into(),
                value,
                limit: limits[0],
                of: Some(|u| u.cpu),
            });
        }
        let devices = pack::decode(now.dev).map(|d| d.1).unwrap_or_default();
        let list = lock(&shared.live);
        for e in devices.iter().filter(|e| e.v[D_TEMP] > 0) {
            let device = list.details.devices.iter().find(|d| d.id == e.id);
            let Some(d) = device.filter(|d| [DEV_GPU, DEV_DISK].contains(&d.kind)) else {
                continue;
            };
            let gpu = d.kind == DEV_GPU;
            out.push(Temp {
                key: d.key.clone(),
                name: d.name.clone(),
                value: e.v[D_TEMP],
                limit: limits[if gpu { 1 } else { 2 }],
                of: gpu.then_some(|u| u.gpu),
            });
        }
        out
    }

    // ----- Windows that hang -----

    fn hanging(
        &mut self,
        shared: &Arc<Shared>,
        now: &Now,
        live: &Live,
        app_of: impl Fn(u32) -> Option<u32>,
    ) {
        // Everything hangs on a PC that is overloaded, and that is told by itself. While a dump is
        // written its program stands still.
        if shared.steady.overloaded() || dump::now().is_some() {
            self.hangs
                .values_mut()
                .for_each(|h| h.since += now.t - h.seen.max(h.since));
            self.hangs.values_mut().for_each(|h| h.seen = now.t);
            return;
        }
        let pids = hang::hung();
        lock(&shared.alerts.hung).clone_from(&pids);
        if pids.is_empty() && self.hangs.is_empty() {
            return;
        }
        let mut found = Vec::new();
        for pid in pids {
            let Some(app) = app_of(pid) else {
                continue;
            };
            let h = self.hangs.entry(app).or_insert_with(|| Hang {
                since: now.t - hang::WINDOWS_WAITS,
                ..Hang::default()
            });
            h.seen = now.t;
            if h.told || h.spared || now.t - h.since < HANGS {
                continue;
            }
            let Some(meta) = live.meta(app) else {
                continue;
            };
            let stopped = lock(&shared.rules)
                .apps
                .get(&app)
                .is_some_and(|s| s.paused || !s.frozen.is_empty());
            if guard_of(&meta, false).is_some()
                || apps::kind(&meta, true) == AppKind::Windows
                || stopped
                || hang::debugged(pid)
            {
                h.spared = true;
                continue;
            }
            h.told = true;
            let mut f = Found::new(Cause::NotResponding, &meta.path, &meta.name, h.since);
            (f.app, f.path) = (Some(app), Some(meta.path.clone()));
            (f.last, f.live) = (now.t, true);
            rules::file_facts(&mut f, &meta);
            found.push(f);
        }
        let running: HashSet<u32> = match self.hangs.values().any(|h| h.seen < now.t) {
            true => now.apps.values().copied().collect(),
            false => HashSet::new(),
        };
        self.hangs.retain(|&app, h| {
            let on = now.t - h.seen < REACTS;
            if !on && h.told {
                let runs = Some(running.contains(&app));
                found.extend(over(live, app, h, runs));
            }
            on
        });
        send(shared, found);
    }

    // ----- What is usual -----

    /// Asks for a day of the history at a time until all of it is read, and then once an hour for
    /// what is new.
    fn history(&mut self, shared: &Arc<Shared>, t: i64) {
        match self.rx.try_recv() {
            Ok(rows) => {
                for (at, secs, apps) in rows {
                    self.rules.usual.add(at, secs, &apps);
                }
                self.read = self.asked.take().unwrap_or(self.read);
                self.rules.ready |= self.read + HOUR >= t;
            }
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => {}
        }
        // The clock was set back: what lies ahead is no history.
        let from = self.read.max(t - rules::DAYS * DAY).min(t);
        let due = !self.rules.ready || t - from >= HOUR;
        // A job that was dropped, because the file cannot be used, is asked for again next hour.
        let waits = self.asked.is_some() && t % HOUR != 0;
        if !due || waits || !shared.recording.load(Relaxed) {
            return;
        }
        // The newest rows of 5 minutes are not made yet.
        let to = (from + DAY).min(t - LATE);
        self.asked = Some(to);
        let hourly = self.rules.ready;
        if hourly {
            self.rules.usual.trim(t);
        }
        let (tx, shared_too) = (self.tx.clone(), shared.clone());
        shared.write_db(Box::new(move |db| {
            let _ = tx.send(read(db.conn(), from, to)?);
            if hourly && tidy(db.conn(), t)? {
                refresh(&shared_too, db.conn())?;
            }
            Ok(Reply::Done)
        }));
    }
}

/// The app lists of the rows of 5 minutes, from `from` on and before `to`.
fn read(db: &rusqlite::Connection, from: i64, to: i64) -> rusqlite::Result<Part> {
    let mut stmt = db.prepare_cached("SELECT t,n,apps FROM m5 WHERE t>=?1 AND t<?2 ORDER BY t")?;
    let rows = stmt.query_map([from, to], |r| {
        let list = r
            .get_ref(2)?
            .as_blob()
            .ok()
            .and_then(|b| pack::decode(b).ok());
        Ok((r.get(0)?, r.get(1)?, list.map(|l| l.1).unwrap_or_default()))
    })?;
    rows.collect()
}

fn over(live: &Live, app: u32, h: &Hang, runs: Option<bool>) -> Option<Found> {
    let meta = live.meta(app)?;
    let mut f = Found::new(Cause::NotResponding, &meta.path, "", h.since);
    (f.n, f.last) = (0, h.seen);
    f.fact("For", text::span(h.seen - h.since)); // lang: no
    if let Some(runs) = runs {
        f.fact("Now", if runs { text::ANSWERS } else { text::ENDED }); // lang: no
    }
    rules::file_facts(&mut f, &meta);
    Some(f)
}

#[cfg(test)]
impl Watch {
    pub(super) fn ready(&self) -> bool {
        self.rules.ready
    }
}
