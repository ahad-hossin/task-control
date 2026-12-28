//! Which app uses which disk and which graphics card, for `Row::by_dev`.
//!
//! With one disk or one card there is nothing to tell apart, so then nothing is done or stored: the
//! trace of the disks runs only while there are two.
//!
//! **Threads.** A disk event names the thread that asked for it. Whose it is comes from the process
//! list of each tick. Events arrive up to two ticks late, so for that long a thread that has ended
//! is remembered, and a thread ID that went from one app to another counts for neither: that is
//! "not assigned", app 0. What Windows writes later from its own cache is asked for by its own
//! threads, so it counts for System.
//!
//! **Cost.** See `LIMIT`.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::etw;
use crate::model::{DevUse, ProcKey};
use crate::recorder::{Shared, DEV_DISK, DEV_GPU};

use super::nt::{ProcRaw, Snapshot};
use super::{disk, ProbeOut, Trace};

/// Ticks that an event can be late: a buffer that is not full is handed over after a second.
const LATE: u32 = 2;
/// Above this many disk events in each of two seconds the trace stops for `PAUSE`.
///
/// Our part of an event is 20 ns (`etw::bench_disk_events`), which is little beside what Windows
/// does to write it and hand it over. With 1 microsecond for all of it this is 2% of one processor,
/// for a load that ordinary use does not reach. `etw::admin_disk_load` measures the whole.
const LIMIT: u32 = 20_000;
const PAUSE: Duration = Duration::from_secs(60);

/// Device kind, key and ID, as in `Engine::devs`.
type Devs = [(u8, String, u32)];

struct Owner {
    app: u32,
    /// Tick it was last in the process list.
    seen: u32,
    /// Until this tick, events can still be of the app that had the ID before.
    mixed: u32,
}

/// The app of each thread ID.
#[derive(Default)]
struct Owners {
    map: HashMap<u32, Owner>,
    tick: u32,
}

impl Owners {
    /// Takes the threads of this tick with their apps.
    fn update(&mut self, threads: impl Iterator<Item = (u32, u32)>) {
        self.tick += 1;
        let tick = self.tick;
        for (thread, app) in threads {
            let o = self.map.entry(thread).or_insert(Owner {
                app,
                seen: tick,
                mixed: 0,
            });
            o.seen = tick;
            if o.app != app {
                (o.app, o.mixed) = (app, tick + LATE);
            }
        }
        self.map.retain(|_, o| tick - o.seen <= LATE);
    }

    /// 0 when it is not known.
    fn app(&self, thread: u32) -> u32 {
        let o = self.map.get(&thread).filter(|o| o.mixed < self.tick);
        o.map_or(0, |o| o.app)
    }
}

/// Switches the trace off for a while when it would cost too much.
#[derive(Default)]
struct Limit {
    over: u32,
    until: Option<Instant>,
}

impl Limit {
    /// `events` of the last second, and whether Windows dropped some. True: stop now.
    fn over(&mut self, now: Instant, events: u32, lost: bool) -> bool {
        self.over = if events > LIMIT || lost {
            self.over + 1
        } else {
            0
        };
        let stop = self.over >= 2;
        if stop {
            (self.over, self.until) = (0, Some(now + PAUSE));
        }
        stop
    }

    fn resting(&mut self, now: Instant) -> bool {
        self.until = self.until.filter(|t| *t > now);
        self.until.is_some()
    }
}

/// Bytes per (thread, disk number), as `DiskTrace::drain` gives them.
type Events = [((u32, u32), u64, u64)];

/// One list for each disk that has an ID, also when nobody used it.
fn assign(events: &Events, owners: &Owners, keys: &[(u32, String)], devs: &Devs) -> Vec<DevUse> {
    let mut out = Vec::new();
    for (number, key) in keys {
        let Some(dev) = devs.iter().find(|d| d.0 == DEV_DISK && d.1 == *key) else {
            continue;
        };
        let mut sums: HashMap<u32, (u64, u64)> = HashMap::new();
        for ((thread, _), read, written) in events.iter().filter(|e| e.0 .1 == *number) {
            let sum = sums.entry(owners.app(*thread)).or_default();
            *sum = (sum.0 + read, sum.1 + written);
        }
        out.push(DevUse {
            dev: dev.2,
            secs: 1,
            apps: sums.into_iter().map(|(a, (r, w))| (a, r, w)).collect(),
        });
    }
    out
}

/// The same for the graphics cards. Empty when there are not two that are known.
fn cards(out: &ProbeOut, apps: &HashMap<ProcKey, u32>, devs: &Devs) -> Vec<DevUse> {
    if out.gpus.len() < 2 || !out.procs_known {
        return Vec::new();
    }
    let ids = out.gpus.iter().enumerate().filter_map(|(i, g)| {
        let dev = devs.iter().find(|d| d.0 == DEV_GPU && d.1 == g.key)?;
        Some((i, dev.2))
    });
    ids.map(|(i, dev)| {
        let mut sums: HashMap<u32, u64> = HashMap::new();
        for (key, _, part) in out.cards.iter().filter(|c| c.1 == i) {
            if let Some(&app) = apps.get(key) {
                let sum = sums.entry(app).or_default();
                *sum = (*sum + part).min(10_000);
            }
        }
        DevUse {
            dev,
            secs: 1,
            apps: sums.into_iter().map(|(a, v)| (a, v, 0)).collect(),
        }
    })
    .collect()
}

pub(super) struct ByDev {
    trace: Trace<etw::Disk>,
    owners: Owners,
    limit: Limit,
    /// The disks are too busy to tell the apps apart.
    pub busy: bool,
}

impl ByDev {
    pub fn new() -> ByDev {
        ByDev {
            trace: Trace::new(None),
            owners: Owners::default(),
            limit: Limit::default(),
            busy: false,
        }
    }

    /// Ends the trace session.
    pub fn stop(&mut self) {
        self.trace = Trace::new(None);
        self.owners = Owners::default();
    }

    /// What apps did in this tick with each device that it is known for. `procs` is from the last
    /// `take` of `snap`, and `apps` has the app of each of them.
    pub fn tick(
        &mut self,
        shared: &Shared,
        (snap, procs): (&Snapshot, Option<&[ProcRaw]>),
        apps: &HashMap<ProcKey, u32>,
        probe: Option<&ProbeOut>,
        devs: &Devs,
    ) -> Vec<DevUse> {
        let mut out = probe.map_or(Vec::new(), |p| cards(p, apps, devs));
        let keys = disk::keys();
        let now = Instant::now();
        self.busy = self.limit.resting(now);
        if keys.len() < 2 || self.busy {
            if self.trace.running() {
                self.stop();
            }
            return out;
        }
        let ran = self.trace.running();
        let drained = self.trace.drain(shared);
        if !self.trace.running() {
            return out; // without rights nothing more is done
        }
        if let Some(procs) = procs {
            let app = |p: &ProcRaw| apps.get(&p.key).copied().unwrap_or(0);
            let of: Vec<u32> = procs.iter().map(app).collect();
            let threads = snap.threads();
            let threads = threads.filter_map(|(id, at)| Some((id, *of.get(at)?)));
            self.owners.update(threads);
        }
        let lost = ran && drained.is_none();
        if self.limit.over(now, self.trace.events(), lost) {
            self.busy = true;
            self.stop();
        } else if let Some(events) = drained {
            out.extend(assign(&events, &self.owners, &keys, devs));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample::gpu::GpuRaw;

    fn owners(ticks: &[&[(u32, u32)]]) -> Owners {
        let mut o = Owners::default();
        for t in ticks {
            o.update(t.iter().copied());
        }
        o
    }

    fn sorted(mut d: DevUse) -> DevUse {
        d.apps.sort_unstable();
        d
    }

    #[test]
    fn a_thread_that_ended_is_known_for_two_ticks() {
        let all: &[(u32, u32)] = &[(8, 1), (12, 2)];
        let one: &[(u32, u32)] = &[(12, 2)];
        assert_eq!(owners(&[all]).app(8), 1);
        assert_eq!(owners(&[all, one, one]).app(8), 1);
        assert_eq!(owners(&[all, one, one, one]).app(8), 0);
        assert_eq!(owners(&[all]).app(99), 0, "never seen");
        assert_eq!(owners(&[all, one, one, one]).map.len(), 1);
    }

    #[test]
    fn a_reused_thread_id_is_of_nobody_until_late_events_are_over() {
        let old: &[(u32, u32)] = &[(8, 1), (12, 2)];
        let new: &[(u32, u32)] = &[(8, 3), (12, 2)];
        let mut o = owners(&[old, new]);
        assert_eq!((o.app(8), o.app(12)), (0, 2));
        o.update(new.iter().copied());
        assert_eq!(o.app(8), 0);
        o.update(new.iter().copied());
        assert_eq!(o.app(8), 0);
        o.update(new.iter().copied());
        assert_eq!(o.app(8), 3);
        // Taken again by another thread of the same app, there is nothing to mix up.
        assert_eq!(owners(&[old, old]).app(8), 1);
        // Free for so long that nothing of the old one can still come.
        let none: &[(u32, u32)] = &[];
        assert_eq!(owners(&[old, none, none, none, new]).app(8), 3);
    }

    #[test]
    fn events_go_to_the_app_and_the_disk() {
        let o = owners(&[&[(8, 1), (12, 1), (16, 2)]]);
        let keys = |all: &[(u32, &str)]| -> Vec<(u32, String)> {
            all.iter().map(|k| (k.0, k.1.to_string())).collect()
        };
        let devs = [
            (DEV_DISK, "a".to_string(), 5),
            (DEV_DISK, "b".to_string(), 6),
            (DEV_GPU, "c".to_string(), 7),
        ];
        let events = [
            ((8, 0), 100, 1),
            ((12, 0), 10, 0),
            ((16, 0), 0, 7),
            ((99, 0), 3, 0),
            ((16, 4), 50, 0),
        ];
        // Disk 1 is not in use, and nobody has given disk 4 an ID yet.
        let now = keys(&[(0, "a"), (1, "b"), (4, "c")]);
        let got: Vec<DevUse> = assign(&events, &o, &now, &devs)
            .into_iter()
            .map(sorted)
            .collect();
        let of = |dev, apps: &[(u32, u64, u64)]| DevUse {
            dev,
            secs: 1,
            apps: apps.to_vec(),
        };
        assert_eq!(got[0], of(5, &[(0, 3, 0), (1, 110, 1), (2, 0, 7)]));
        assert_eq!(got[1], of(6, &[]));
        assert_eq!(got.len(), 2);

        // Disk "a" is taken out and "b" gets its number: the number is only good for this tick.
        let got = assign(&events[..1], &o, &keys(&[(0, "b")]), &devs);
        assert_eq!(got, [of(6, &[(1, 100, 1)])]);
        assert!(assign(&events, &o, &[], &devs).is_empty());
    }

    #[test]
    fn the_limit_stops_and_comes_back() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let mut l = Limit::default();
        // One busy second, as when a program starts, is no reason.
        assert!(!l.over(at(0), LIMIT + 1, false));
        assert!(!l.over(at(1), LIMIT, false));
        assert!(!l.over(at(2), LIMIT + 1, false));
        assert!(!l.resting(at(2)));
        // Events that Windows dropped count too.
        assert!(l.over(at(3), 10, true));
        assert!(l.resting(at(4)));
        assert!(l.resting(at(62)));
        assert!(!l.resting(at(63)));
        assert!(!l.over(at(64), LIMIT + 1, false), "counted from the start");
    }

    #[test]
    fn cards_are_told_apart_when_there_are_two() {
        let gpu = |key: &str| GpuRaw {
            key: key.into(),
            name: key.into(),
            driver: String::new(),
            gpu: Some(100),
            vram_kb: None,
            vram_total_kb: None,
        };
        let key = |pid| ProcKey { pid, start: 1 };
        let mut out = ProbeOut {
            gpus: vec![gpu("a"), gpu("b")],
            cards: vec![
                (key(1), 0, 300),
                (key(2), 0, 200),
                (key(2), 1, 9_000),
                (key(3), 1, 9_000),
                (key(9), 1, 50),
            ],
            procs_known: true,
            ..ProbeOut::default()
        };
        let apps = HashMap::from([(key(1), 7), (key(2), 7), (key(3), 7)]);
        let devs = [(DEV_GPU, "a".to_string(), 5), (DEV_GPU, "b".to_string(), 6)];
        let got = cards(&out, &apps, &devs);
        assert_eq!(got[0].apps, [(7, 500, 0)]);
        assert_eq!(got[1].apps, [(7, 10_000, 0)], "never more than all of it");
        out.procs_known = false;
        assert!(cards(&out, &apps, &devs).is_empty());
        out.procs_known = true;
        out.gpus.pop();
        assert!(cards(&out, &apps, &devs).is_empty());
    }

    /// Run with: `cargo test --release --lib bench_threads -- --ignored --nocapture`
    #[test]
    #[ignore = "speed measurement; run in a release build"]
    fn bench_threads() {
        let mut snap = Snapshot::default();
        let mut o = Owners::default();
        let (mut own, mut n) = (Duration::ZERO, 0);
        for i in 0..200 {
            snap.take().unwrap();
            let of: Vec<u32> = (1..=snap.procs().len() as u32).collect();
            let start = Instant::now();
            o.update(snap.threads().map(|(id, at)| (id, of[at])));
            if i > 0 {
                own += start.elapsed();
            }
            n = o.map.len();
        }
        println!("{n} threads: {:?} a tick", own / 199);
    }
}
