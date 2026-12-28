//! Pure counter delta rules. T4.

use std::collections::{HashMap, HashSet};

use crate::model::ProcKey;
use crate::sample::nt::ProcRaw;

/// Counter growth since `prev`. Never negative or wrapped.
pub fn delta(prev: Option<u64>, cur: u64, started_in_interval: bool) -> u64 {
    match prev {
        // A counter that went backwards is a new baseline.
        Some(p) => cur.saturating_sub(p),
        None if started_in_interval => cur,
        None => 0,
    }
}

/// Counters of one process at the previous snapshot.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct ProcState {
    pub cpu_100ns: u64,
    pub read: Option<u64>,
    pub write: Option<u64>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ProcDelta {
    pub key: ProcKey,
    /// The process left the snapshot; its deltas are 0.
    pub exited: bool,
    pub cpu_100ns: u64,
    pub mem_kb: u64,
    pub read: Option<u64>,
    pub write: Option<u64>,
}

/// Compares two snapshots and updates `prev`. `prev_time` is the previous snapshot's time, 100 ns, UTC.
///
/// `prev_time` must be the time of the snapshot that `prev` came from (`Snapshot::time` before the
/// `take`), however long ago that was. Processes in `cur` come first, in order, then the exits.
pub fn diff(
    prev: &mut HashMap<ProcKey, ProcState>,
    cur: &[ProcRaw],
    prev_time: i64,
) -> Vec<ProcDelta> {
    let mut out = Vec::with_capacity(cur.len());
    for p in cur {
        let state = ProcState {
            cpu_100ns: p.cpu_100ns,
            read: p.read,
            write: p.write,
        };
        let old = prev.insert(p.key, state);
        // Only a process that was not there before can have started in the interval.
        let started = old.is_none() && p.key.start >= prev_time;
        out.push(ProcDelta {
            key: p.key,
            exited: false,
            cpu_100ns: delta(old.map(|o| o.cpu_100ns), p.cpu_100ns, started),
            mem_kb: p.mem_kb,
            // A counter that was unknown last time is a baseline.
            read: p.read.map(|c| delta(old.and_then(|o| o.read), c, started)),
            write: p
                .write
                .map(|c| delta(old.and_then(|o| o.write), c, started)),
        });
    }
    // `prev` now holds every key in `cur`, and keys are unique in a snapshot, so more states
    // than processes means some belong to processes that are gone.
    if prev.len() > cur.len() {
        let alive: HashSet<ProcKey> = cur.iter().map(|p| p.key).collect();
        prev.retain(|&key, _| {
            let keep = alive.contains(&key);
            if !keep {
                // What it did after the previous snapshot cannot be read any more.
                out.push(ProcDelta {
                    key,
                    exited: true,
                    cpu_100ns: 0,
                    mem_kb: 0,
                    read: None,
                    write: None,
                });
            }
            keep
        });
    }
    out
}

/// Limits a CPU delta to `elapsed × cores × 1.05`.
pub fn clamp_cpu(delta_100ns: u64, elapsed_100ns: u64, cores: u32) -> u64 {
    let limit = elapsed_100ns as u128 * cores as u128 * 105 / 100;
    (delta_100ns as u128).min(limit) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEC: u64 = 10_000_000;

    fn raw(pid: u32, start: i64, cpu: u64, disk: Option<(u64, u64)>) -> ProcRaw {
        ProcRaw {
            key: ProcKey { pid, start },
            parent: 0,
            image: String::new(),
            cpu_100ns: cpu,
            mem_kb: 64,
            read: disk.map(|d| d.0),
            write: disk.map(|d| d.1),
            threads: 1,
            handles: 1,
            base_priority: 8,
        }
    }

    fn find(out: &[ProcDelta], pid: u32, start: i64) -> &ProcDelta {
        let mut it = out.iter().filter(|d| d.key == ProcKey { pid, start });
        let d = it.next().expect("a delta for the process");
        assert!(it.next().is_none(), "one delta per process");
        d
    }

    #[test]
    fn delta_rules() {
        assert_eq!(delta(None, 500, true), 500);
        assert_eq!(delta(None, 500, false), 0);
        assert_eq!(delta(Some(900), 400, false), 0);
        assert_eq!(delta(Some(900), 400, true), 0);
        assert_eq!(delta(Some(400), 900, false), 500);
        assert_eq!(delta(Some(400), 900, true), 500);
        assert_eq!(delta(Some(7), 7, false), 0);
        assert_eq!(delta(Some(0), u64::MAX, false), u64::MAX);
        assert_eq!(delta(Some(u64::MAX), 0, false), 0);
    }

    #[test]
    fn first_snapshot_is_a_baseline_except_for_new_processes() {
        let mut prev = HashMap::new();
        let out = diff(
            &mut prev,
            &[
                raw(1, 50, 400, Some((10, 20))),
                raw(2, 150, 30, Some((5, 6))),
            ],
            100,
        );
        assert_eq!(out.len(), 2);
        let old = find(&out, 1, 50);
        assert_eq!(
            (old.cpu_100ns, old.read, old.write, old.mem_kb, old.exited),
            (0, Some(0), Some(0), 64, false)
        );
        let new = find(&out, 2, 150);
        assert_eq!((new.cpu_100ns, new.read, new.write), (30, Some(5), Some(6)));
        // A start exactly at the previous snapshot's time is inside the interval.
        let out = diff(&mut HashMap::new(), &[raw(3, 100, 9, None)], 100);
        assert_eq!(out[0].cpu_100ns, 9);
        assert_eq!(prev.len(), 2);
    }

    #[test]
    fn running_process_gives_growth_and_updates_the_state() {
        let mut prev = HashMap::new();
        diff(&mut prev, &[raw(1, 50, 400, Some((10, 20)))], 100);
        let out = diff(&mut prev, &[raw(1, 50, 450, Some((10, 120)))], 200);
        assert_eq!(out.len(), 1);
        assert_eq!(
            (out[0].cpu_100ns, out[0].read, out[0].write),
            (50, Some(0), Some(100))
        );
        // The counters went backwards: 0, and the lower value is the new baseline.
        let out = diff(&mut prev, &[raw(1, 50, 300, Some((4, 100)))], 300);
        assert_eq!(
            (out[0].cpu_100ns, out[0].read, out[0].write),
            (0, Some(0), Some(0))
        );
        let out = diff(&mut prev, &[raw(1, 50, 310, Some((5, 101)))], 400);
        assert_eq!(
            (out[0].cpu_100ns, out[0].read, out[0].write),
            (10, Some(1), Some(1))
        );
    }

    #[test]
    fn process_id_reused_within_one_second_is_an_exit_and_a_start() {
        // Times in 0.1 s: the previous snapshot was at 1.5 s.
        let mut prev = HashMap::from([(
            ProcKey { pid: 10, start: 10 },
            ProcState {
                cpu_100ns: 100,
                ..Default::default()
            },
        )]);
        let out = diff(&mut prev, &[raw(10, 20, 30, None)], 15);
        assert_eq!(out.len(), 2);
        let gone = find(&out, 10, 10);
        assert!(gone.exited);
        assert_eq!(
            (gone.cpu_100ns, gone.mem_kb, gone.read, gone.write),
            (0, 0, None, None)
        );
        let new = find(&out, 10, 20);
        assert!(!new.exited);
        assert_eq!(new.cpu_100ns, 30, "not 30 - 100, and not a baseline");
        assert_eq!(prev.len(), 1);
        assert_eq!(prev[&ProcKey { pid: 10, start: 20 }].cpu_100ns, 30);
    }

    #[test]
    fn exits_are_reported_once_and_their_state_is_dropped() {
        let mut prev = HashMap::new();
        diff(
            &mut prev,
            &[
                raw(1, 5, 10, None),
                raw(2, 5, 10, None),
                raw(3, 5, 10, None),
            ],
            100,
        );
        // 2 exits; 4 starts. Same count as before, so counting alone would miss it.
        let out = diff(
            &mut prev,
            &[
                raw(1, 5, 11, None),
                raw(3, 5, 12, None),
                raw(4, 150, 7, None),
            ],
            100,
        );
        assert_eq!(out.len(), 4);
        assert!(find(&out, 2, 5).exited);
        assert_eq!(find(&out, 4, 150).cpu_100ns, 7);
        assert_eq!(find(&out, 3, 5).cpu_100ns, 2);
        assert!(!prev.contains_key(&ProcKey { pid: 2, start: 5 }));
        let out = diff(
            &mut prev,
            &[
                raw(1, 5, 11, None),
                raw(3, 5, 12, None),
                raw(4, 150, 7, None),
            ],
            200,
        );
        assert_eq!(out.len(), 3);
        assert!(out.iter().all(|d| !d.exited && d.cpu_100ns == 0));
        // Everything exits.
        let out = diff(&mut prev, &[], 300);
        assert_eq!(out.len(), 3);
        assert!(out.iter().all(|d| d.exited));
        assert!(prev.is_empty());
    }

    #[test]
    fn unknown_disk_counters_stay_unknown_and_then_start_from_a_baseline() {
        let mut prev = HashMap::new();
        diff(&mut prev, &[raw(1, 5, 10, None)], 100);
        let out = diff(&mut prev, &[raw(1, 5, 20, None)], 200);
        assert_eq!(
            (out[0].read, out[0].write),
            (None, None),
            "unknown is never zero"
        );
        // The counters become readable: everything before is not this interval's.
        let out = diff(&mut prev, &[raw(1, 5, 30, Some((900, 800)))], 300);
        assert_eq!(
            (out[0].cpu_100ns, out[0].read, out[0].write),
            (10, Some(0), Some(0))
        );
        let out = diff(&mut prev, &[raw(1, 5, 30, Some((950, 800)))], 400);
        assert_eq!((out[0].read, out[0].write), (Some(50), Some(0)));
        // And unreadable again.
        let out = diff(&mut prev, &[raw(1, 5, 30, None)], 500);
        assert_eq!((out[0].read, out[0].write), (None, None));
    }

    #[test]
    fn clamp_limits_cpu_to_the_cores() {
        assert_eq!(clamp_cpu(9 * SEC, SEC, 4), 42_000_000);
        assert_eq!(clamp_cpu(3 * SEC, SEC, 4), 3 * SEC);
        assert_eq!(clamp_cpu(5, 0, 4), 0);
        assert_eq!(clamp_cpu(u64::MAX, u64::MAX, 64), u64::MAX);
    }

    #[test]
    fn a_failed_snapshot_makes_the_next_interval_longer() {
        let t0 = 1_000 * SEC as i64;
        let mut prev = HashMap::new();
        diff(&mut prev, &[raw(1, 5, 100, Some((0, 0)))], t0 - SEC as i64);
        // The snapshot at t0 + 1 s fails: `diff` is not called and the previous time stays t0.
        // At t0 + 2 s process 1 has used 1.5 s of one core, and process 2 started at t0 + 0.5 s.
        let cur = [
            raw(1, 5, 100 + 15_000_000, Some((0, 3000))),
            raw(2, t0 + 5_000_000, 7, Some((0, 40))),
        ];
        let elapsed = 2 * SEC;
        let out = diff(&mut prev.clone(), &cur, t0);
        let a = find(&out, 1, 5);
        assert_eq!((a.cpu_100ns, a.write), (15_000_000, Some(3000)));
        assert_eq!(
            clamp_cpu(a.cpu_100ns, elapsed, 1),
            15_000_000,
            "two seconds of one core are allowed"
        );
        let b = find(&out, 2, t0 + 5_000_000);
        assert_eq!(
            (b.cpu_100ns, b.write),
            (7, Some(40)),
            "it started in the two-second interval"
        );

        // The mistake this guards against: taking the interval to be the last second.
        let wrong = diff(&mut prev, &cur, t0 + SEC as i64);
        assert_eq!(find(&wrong, 2, t0 + 5_000_000).cpu_100ns, 0);
        assert_eq!(clamp_cpu(a.cpu_100ns, SEC, 1), 10_500_000);
    }
}
