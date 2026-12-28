//! Pure aggregation and reconstruction. T2.
//!
//! # Peaks that are left out
//!
//! A peak field of a rolled-up app or device entry is written only when it says more than the entry
//! already does. Read a peak with [`app_peak`] or [`dev_peak`], never straight from `Entry::v`. A missing
//! peak means:
//! - for the peak of an averaged field (CPU, memory, GPU, VRAM, disk active time): the average itself;
//! - for a rate peak (`A_DISK_PK`, `A_NET_PK`, `D_DISK_PK`): the average rate, which is the two byte counts
//!   added, divided by the seconds `n` of the row, rounded.
//!
//! Level S1 entries never carry peaks, so the same rule reads them: the value of the second is its peak.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::model::{
    DevUse, Entry, Kind, Row, SysVals, A_CPU, A_CPU_PK, A_DISK_PK, A_DISK_R, A_DISK_W, A_ENERGY,
    A_FRAMES, A_GPU, A_GPU_PK, A_MEM, A_MEM_PK, A_NET_PK, A_NET_RX, A_NET_TX, A_PROCS, A_VRAM,
    A_VRAM_PK, D_DISK_ACT_PK, D_DISK_PK, D_DISK_R, D_DISK_W, D_GPU_PK, D_TEMP, D_TEMP_PK,
    D_VRAM_PK, NF, NS, SYS_KIND, S_DISK_PK, S_DISK_R, S_DISK_W, S_E_CPU, S_E_EST, S_E_GPU,
    S_E_LOSS, S_NET_PK, S_NET_RX, S_NET_TX, S_POWER_PK,
};
use crate::pack;

/// Fields a level S1 list leaves out while they are unchanged.
const CARRY: [usize; 3] = [A_MEM, A_VRAM, A_PROCS];
const CARRY_MASK: u32 = 1 << A_MEM | 1 << A_VRAM | 1 << A_PROCS;
const ACTIVE_MASK: u32 = 1 << A_CPU
    | 1 << A_DISK_R
    | 1 << A_DISK_W
    | 1 << A_GPU
    | 1 << A_NET_RX
    | 1 << A_NET_TX
    | 1 << A_ENERGY
    | 1 << A_FRAMES;

/// How each app field rolls up. A `Peak` field is fed by its `Avg` field or by `APP_RATE`.
const APP_KIND: [Kind; NF] = [
    Kind::Avg(Some(A_CPU_PK)),  // cpu
    Kind::Avg(Some(A_MEM_PK)),  // mem
    Kind::Sum,                  // disk_r
    Kind::Sum,                  // disk_w
    Kind::Avg(Some(A_GPU_PK)),  // gpu
    Kind::Avg(Some(A_VRAM_PK)), // vram
    Kind::Sum,                  // net_rx
    Kind::Sum,                  // net_tx
    Kind::Avg(None),            // procs
    Kind::Peak,
    Kind::Peak,
    Kind::Peak,
    Kind::Peak,
    Kind::Peak,
    Kind::Peak,
    Kind::Sum, // energy
    Kind::Sum, // frames
    Kind::Sum, // frame time
    Kind::Sum, // slow frame time
];
const DEV_KIND: [Kind; NF] = [
    Kind::Sum,                      // disk_r
    Kind::Sum,                      // disk_w
    Kind::Avg(Some(D_DISK_ACT_PK)), // disk_act
    Kind::Peak,
    Kind::Avg(Some(D_GPU_PK)), // gpu
    Kind::Peak,
    Kind::Avg(Some(D_VRAM_PK)), // vram
    Kind::Peak,
    Kind::Max, // vram_total
    Kind::Peak,
    Kind::Avg(Some(D_TEMP_PK)), // temperature
    Kind::Peak,
    Kind::Peak,
    Kind::Peak,
    Kind::Peak,
    Kind::Peak,
    Kind::Peak,
    Kind::Peak,
    Kind::Peak,
];
/// Peak fields that hold the highest rate per second of two sum fields: (peak, a, b).
const APP_RATE: [(usize, usize, usize); 2] = [
    (A_DISK_PK, A_DISK_R, A_DISK_W),
    (A_NET_PK, A_NET_RX, A_NET_TX),
];
const DEV_RATE: [(usize, usize, usize); 1] = [(D_DISK_PK, D_DISK_R, D_DISK_W)];
/// The same for the system values: the peak and the columns that are added up.
const SYS_RATE: [(usize, &[usize]); 3] = [
    (S_DISK_PK, &[S_DISK_R, S_DISK_W]),
    (S_NET_PK, &[S_NET_RX, S_NET_TX]),
    (S_POWER_PK, &[S_E_CPU, S_E_GPU, S_E_EST, S_E_LOSS]),
];

fn has(e: &Entry, i: usize) -> bool {
    e.mask >> i & 1 == 1
}

fn val(e: &Entry, i: usize) -> u64 {
    if has(e, i) {
        e.v[i]
    } else {
        0
    }
}

/// Calls `f(row index, complete app entries)` for each row in order, holding one row's entries at a time.
/// A list that cannot be decoded gives an empty slice and leaves the carried state as it was.
fn walk(rows: &[Row], carry: bool, mut f: impl FnMut(usize, &[Entry])) {
    // App ID to its carried fields and the row that last named it.
    let mut state: BTreeMap<u32, (Entry, usize)> = BTreeMap::new();
    for (i, row) in rows.iter().enumerate() {
        let Ok((full, mut entries)) = pack::decode(&row.apps) else {
            f(i, &[]);
            continue;
        };
        if !carry {
            f(i, &entries);
            continue;
        }
        if full {
            state.clear();
        }
        entries.retain_mut(|e| {
            if has(e, A_PROCS) && e.v[A_PROCS] == 0 {
                // Exit marker: the app is gone.
                state.remove(&e.id);
                return false;
            }
            let (s, seen) = state.entry(e.id).or_default();
            *seen = i;
            for k in CARRY {
                if has(e, k) {
                    s.v[k] = e.v[k];
                    s.mask |= 1 << k;
                } else if has(s, k) {
                    e.v[k] = s.v[k];
                    e.mask |= 1 << k;
                }
            }
            true
        });
        for (&id, (s, seen)) in &state {
            if *seen != i {
                entries.push(Entry { id, ..*s });
            }
        }
        f(i, &entries);
    }
}

/// Complete entry list per row. `carry` is true for S1 input.
/// A row whose list cannot be decoded gets an empty list. Apps that exited are left out.
pub fn reconstruct(rows: &[Row], carry: bool) -> Vec<Vec<Entry>> {
    let mut out = Vec::with_capacity(rows.len());
    walk(rows, carry, |_, entries| out.push(entries.to_vec()));
    out
}

#[derive(Default)]
struct Acc {
    sum: [u128; NF],
    max: [u64; NF],
    /// Seconds with a known `D_TEMP`.
    temp_n: u64,
}

impl Acc {
    fn add(&mut self, e: &Entry, n: u64, kinds: &[Kind; NF], rates: &[(usize, usize, usize)]) {
        if is_temp(D_TEMP, kinds) && has(e, D_TEMP) {
            self.temp_n += n;
        }
        for (i, kind) in kinds.iter().enumerate() {
            let v = val(e, i);
            match *kind {
                Kind::Avg(pk) => {
                    self.sum[i] += u128::from(v) * u128::from(n);
                    if let Some(p) = pk {
                        self.max[p] = self.max[p].max(peak(e, p, n, kinds, rates));
                    }
                }
                Kind::Sum => self.sum[i] += u128::from(v),
                Kind::Max => self.max[i] = self.max[i].max(v),
                Kind::Peak => {}
            }
        }
        for &(pk, ..) in rates {
            self.max[pk] = self.max[pk].max(peak(e, pk, n, kinds, rates));
        }
    }

    /// Averages are over `n_total`, the whole bucket, so an app present for half of it has half the average.
    /// A temperature is the exception: it is over the seconds it is known for, since a missing one is unknown
    /// and not zero.
    /// A peak that a reader would work out anyway is left out (see the module text).
    fn finish(
        &self,
        id: u32,
        n_total: u64,
        kinds: &[Kind; NF],
        rates: &[(usize, usize, usize)],
    ) -> Entry {
        let mut e = Entry {
            id,
            ..Entry::default()
        };
        for (i, kind) in kinds.iter().enumerate() {
            let v = match kind {
                Kind::Avg(_) if is_temp(i, kinds) => round_div(self.sum[i], self.temp_n),
                Kind::Avg(_) => round_div(self.sum[i], n_total),
                Kind::Sum => u64::try_from(self.sum[i]).unwrap_or(u64::MAX),
                Kind::Max | Kind::Peak => self.max[i],
            };
            if v != 0 {
                e.v[i] = v;
                e.mask |= 1 << i;
            }
        }
        for pk in 0..NF {
            if kinds[pk] == Kind::Peak && has(&e, pk) {
                let stored = std::mem::take(&mut e.v[pk]);
                e.mask &= !(1 << pk);
                if peak(&e, pk, n_total, kinds, rates) != stored {
                    e.v[pk] = stored;
                    e.mask |= 1 << pk;
                }
            }
        }
        e
    }
}

/// `D_TEMP`, the one averaged field where missing means unknown. App fields have no such field.
fn is_temp(i: usize, kinds: &[Kind; NF]) -> bool {
    i == D_TEMP && kinds[i] == Kind::Avg(Some(D_TEMP_PK))
}

/// The one reader of peak fields: the stored peak, or what a missing one stands for.
fn peak(e: &Entry, pk: usize, n: u64, kinds: &[Kind; NF], rates: &[(usize, usize, usize)]) -> u64 {
    if has(e, pk) {
        return e.v[pk];
    }
    if let Some(&(_, a, b)) = rates.iter().find(|r| r.0 == pk) {
        return round_div(u128::from(val(e, a)) + u128::from(val(e, b)), n.max(1));
    }
    let of = kinds.iter().position(|k| *k == Kind::Avg(Some(pk)));
    of.map_or(0, |i| val(e, i))
}

/// Peak field `pk` (an `A_*_PK` number) of an app entry from a row that covers `n` seconds.
pub fn app_peak(e: &Entry, pk: usize, n: u32) -> u64 {
    peak(e, pk, u64::from(n), &APP_KIND, &APP_RATE)
}

/// Peak field `pk` (a `D_*_PK` number) of a device entry from a row that covers `n` seconds.
pub fn dev_peak(e: &Entry, pk: usize, n: u32) -> u64 {
    peak(e, pk, u64::from(n), &DEV_KIND, &DEV_RATE)
}

fn round_div(sum: u128, n: u64) -> u64 {
    if n == 0 {
        return 0;
    }
    let n = u128::from(n);
    u64::try_from((sum + n / 2) / n).unwrap_or(u64::MAX)
}

fn finish_all(
    accs: &BTreeMap<u32, Acc>,
    n_total: u64,
    kinds: &[Kind; NF],
    rates: &[(usize, usize, usize)],
) -> Vec<u8> {
    let entries: Vec<Entry> = accs
        .iter()
        .map(|(&id, a)| a.finish(id, n_total, kinds, rates))
        .filter(|e| e.mask != 0)
        .collect();
    pack::encode(&entries, true)
}

/// One row for the bucket starting at `bucket_t`. `carry` is true for S1 input.
/// A row whose app or device list cannot be decoded still gives its system values.
pub fn rollup(rows: &[Row], bucket_t: i64, carry: bool) -> Row {
    let n_total: u64 = rows.iter().map(|r| u64::from(r.sys.n)).sum();

    let mut apps: BTreeMap<u32, Acc> = BTreeMap::new();
    walk(rows, carry, |i, entries| {
        let n = u64::from(rows[i].sys.n);
        for e in entries {
            apps.entry(e.id)
                .or_default()
                .add(e, n, &APP_KIND, &APP_RATE);
        }
    });

    // Device lists are complete in every row, so nothing is carried.
    let mut devs: BTreeMap<u32, Acc> = BTreeMap::new();
    for row in rows {
        if let Ok((_, entries)) = pack::decode(&row.dev) {
            for e in &entries {
                devs.entry(e.id)
                    .or_default()
                    .add(e, u64::from(row.sys.n), &DEV_KIND, &DEV_RATE);
            }
        }
    }

    Row {
        t: bucket_t,
        by_dev: roll_use(rows.iter().map(|r| &r.by_dev[..])),
        sys: SysVals {
            n: u32::try_from(n_total).unwrap_or(u32::MAX),
            v: roll_sys(rows),
        },
        dev: finish_all(&devs, n_total, &DEV_KIND, &DEV_RATE),
        apps: finish_all(&apps, n_total, &APP_KIND, &APP_RATE),
    }
}

/// Adds up packed `DevUse` lists. One that is not known or cannot be decoded adds no seconds.
pub fn roll_use<'a>(lists: impl Iterator<Item = &'a [u8]>) -> Vec<u8> {
    type Sums = BTreeMap<u32, (u64, u64)>;
    let mut all: BTreeMap<u32, (u32, Sums)> = BTreeMap::new();
    for d in lists.filter_map(|l| pack::decode_use(l).ok()).flatten() {
        let (secs, apps) = all.entry(d.dev).or_default();
        *secs = secs.saturating_add(d.secs);
        for (app, a, b) in d.apps {
            let sum = apps.entry(app).or_default();
            *sum = (sum.0.saturating_add(a), sum.1.saturating_add(b));
        }
    }
    let all = all.into_iter().map(|(dev, (secs, apps))| DevUse {
        dev,
        secs,
        apps: apps.into_iter().map(|(app, (a, b))| (app, a, b)).collect(),
    });
    pack::encode_use(&all.collect::<Vec<_>>())
}

fn roll_sys(rows: &[Row]) -> [Option<u64>; NS] {
    let mut out = [None; NS];
    for (i, kind) in SYS_KIND.iter().enumerate() {
        let known = rows.iter().filter_map(|r| Some((r.sys.v[i]?, r.sys.n)));
        match *kind {
            Kind::Avg(pk) => {
                // Unknown values are left out of the average, not counted as zero.
                let (sum, n) = known.fold((0u128, 0u64), |(s, c), (v, n)| {
                    (s + u128::from(v) * u128::from(n), c + u64::from(n))
                });
                out[i] = (n > 0).then(|| round_div(sum, n));
                if let Some(p) = pk {
                    out[p] = rows.iter().filter_map(|r| r.sys.v[p].or(r.sys.v[i])).max();
                }
            }
            Kind::Sum => {
                out[i] = known.map(|(v, _)| v).reduce(|a, b| a.saturating_add(b));
            }
            Kind::Max => out[i] = known.map(|(v, _)| v).max(),
            Kind::Peak => {}
        }
    }
    for (pk, parts) in SYS_RATE {
        out[pk] = rows
            .iter()
            .filter_map(|r| {
                r.sys.v[pk].or_else(|| {
                    let known = parts.iter().filter_map(|&i| r.sys.v[i]);
                    let sum = known.reduce(u64::saturating_add)?;
                    Some(sum / u64::from(r.sys.n.max(1)))
                })
            })
            .max();
    }
    out
}

/// Entries to write for this second. `last` maps app ID to its last emitted entry and is updated.
/// `cur` holds every running app. Memory, VRAM and process count are written only when they changed
/// (memory and VRAM by more than 1% of the last written value) or the row is full.
pub fn sparse(last: &mut HashMap<u32, Entry>, cur: &[Entry], full: bool) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut alive = HashSet::with_capacity(cur.len());
    for c in cur {
        if val(c, A_PROCS) == 0 {
            // No process left: handled below as an app that is gone.
            continue;
        }
        alive.insert(c.id);
        let mut e = Entry {
            id: c.id,
            ..Entry::default()
        };
        for i in 0..NF {
            if CARRY_MASK >> i & 1 == 0 && val(c, i) != 0 {
                e.v[i] = c.v[i];
                e.mask |= 1 << i;
            }
        }
        let active = e.mask & ACTIVE_MASK != 0;
        let mut kept = last.get(&c.id).copied().unwrap_or(Entry {
            id: c.id,
            ..Entry::default()
        });
        for k in CARRY {
            let (v, old) = (val(c, k), kept.v[k]);
            let changed = if k == A_PROCS {
                v != old
            } else {
                v.abs_diff(old).saturating_mul(100) > old
            };
            // In a full list a missing field means 0; otherwise it means unchanged, so a change to 0 is written.
            if if full { v != 0 } else { changed } {
                e.v[k] = v;
                e.mask |= 1 << k;
            }
            if full || changed {
                kept.v[k] = v;
            }
        }
        if full || active || e.mask & CARRY_MASK != 0 {
            out.push(e);
            last.insert(c.id, kept);
        }
    }
    last.retain(|&id, _| {
        let stays = alive.contains(&id);
        if !stays {
            // Exit marker: process count present and 0.
            out.push(Entry {
                id,
                mask: 1 << A_PROCS,
                ..Entry::default()
            });
        }
        stays
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{S_CPU, S_CPU_PK, S_NET_RX};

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

    fn row(t: i64, n: u32, full: bool, apps: &[Entry]) -> Row {
        Row {
            t,
            sys: SysVals {
                n,
                ..SysVals::default()
            },
            dev: pack::encode(&[], true),
            apps: pack::encode(apps, full),
            by_dev: Vec::new(),
        }
    }

    fn app(r: &Row, id: u32) -> Entry {
        let (full, entries) = pack::decode(&r.apps).unwrap();
        assert!(full);
        entries.into_iter().find(|e| e.id == id).unwrap()
    }

    /// Plan T2 test 1. `last` is the app list of the third row.
    fn three(last: &[Entry]) -> Vec<Row> {
        let first = entry(
            7,
            &[(A_CPU, 100), (A_MEM, 1000), (A_PROCS, 1), (A_DISK_R, 10)],
        );
        vec![
            row(600, 1, true, &[first]),
            row(601, 1, false, &[entry(7, &[(A_CPU, 300)])]),
            row(602, 1, false, last),
        ]
    }

    #[test]
    fn rollup_carries_unchanged_fields() {
        let r = rollup(&three(&[]), 600, true);
        let a = app(&r, 7);
        assert_eq!((r.t, r.sys.n), (600, 3));
        assert_eq!((a.v[A_CPU], a.v[A_CPU_PK]), (133, 300));
        // Memory never moved, so its peak is left out and read back as the average.
        assert!(!has(&a, A_MEM_PK));
        assert_eq!((a.v[A_MEM], app_peak(&a, A_MEM_PK, 3)), (1000, 1000));
        assert_eq!(a.v[A_PROCS], 1);
        assert_eq!((a.v[A_DISK_R], a.v[A_DISK_PK]), (10, 10));
        // Zero fields are dropped.
        assert!(!has(&a, A_DISK_W) && !has(&a, A_NET_PK));
    }

    /// Frames are sums: half a minute of play in a minute keeps its FPS, and seconds without frames
    /// do not count as 0.
    #[test]
    fn half_a_minute_of_play_keeps_its_fps() {
        use crate::model::{A_FRAMES, A_FRAME_US, A_SLOW_US};
        let play = entry(
            7,
            &[
                (A_PROCS, 1),
                (A_FRAMES, 60),
                (A_FRAME_US, 1_000_000),
                (A_SLOW_US, 25_000),
            ],
        );
        let idle = entry(7, &[(A_PROCS, 1)]);
        let rows: Vec<Row> = (0..60)
            .map(|i| row(600 + i, 1, true, &[if i < 30 { play } else { idle }]))
            .collect();
        let a = app(&rollup(&rows, 600, true), 7);
        assert_eq!(a.v[A_FRAMES] * 1_000_000 / a.v[A_FRAME_US], 60);
        assert_eq!(a.v[A_SLOW_US] * 1_000_000 / a.v[A_FRAME_US], 25_000);
        // Frames alone keep an app in a list.
        let mut last = HashMap::new();
        assert_eq!(sparse(&mut last, &[play], false)[0].v[A_FRAMES], 60);
    }

    #[test]
    fn rollup_stops_carrying_at_the_exit_marker() {
        let r = rollup(&three(&[entry(7, &[(A_PROCS, 0)])]), 600, true);
        let a = app(&r, 7);
        assert_eq!((a.v[A_MEM], a.v[A_MEM_PK], a.v[A_PROCS]), (667, 1000, 1));
    }

    #[test]
    fn rollup_system_values() {
        let mut rows = three(&[]);
        rows[0].sys.v[S_CPU] = Some(1000);
        rows[1].sys.v[S_CPU] = Some(3000);
        rows[0].sys.v[S_NET_RX] = Some(5);
        rows[1].sys.v[S_NET_RX] = Some(7);
        rows[2].sys.v[S_DISK_R] = Some(40);
        let r = rollup(&rows, 600, true);
        assert_eq!(r.sys.v[S_CPU], Some(2000));
        assert_eq!(r.sys.v[S_CPU_PK], Some(3000));
        assert_eq!(r.sys.v[S_NET_RX], Some(12));
        assert_eq!(r.sys.v[S_NET_PK], Some(7));
        assert_eq!(r.sys.v[S_DISK_PK], Some(40));
        // Unknown everywhere stays unknown.
        assert_eq!(r.sys.v[crate::model::S_MEM], None);
        assert_eq!(r.sys.v[crate::model::S_MEM_PK], None);
        assert_eq!(r.sys.v[S_DISK_W], None);
    }

    #[test]
    fn rollup_minutes_into_five_minutes() {
        let mut rows = vec![
            row(
                600,
                60,
                true,
                &[entry(7, &[(A_CPU, 1000), (A_CPU_PK, 5000)])],
            ),
            row(
                660,
                30,
                true,
                &[entry(7, &[(A_CPU, 4000), (A_CPU_PK, 4500)])],
            ),
        ];
        rows[0].sys.v[S_CPU] = Some(1000);
        rows[0].sys.v[S_CPU_PK] = Some(5000);
        rows[1].sys.v[S_CPU] = Some(4000);
        rows[1].sys.v[S_CPU_PK] = Some(4500);
        let r = rollup(&rows, 600, false);
        let a = app(&r, 7);
        assert_eq!(r.sys.n, 90);
        assert_eq!((a.v[A_CPU], a.v[A_CPU_PK]), (2000, 5000));
        assert_eq!(
            (r.sys.v[S_CPU], r.sys.v[S_CPU_PK]),
            (Some(2000), Some(5000))
        );
    }

    #[test]
    fn sparse_writes_only_what_changed() {
        let mut last = HashMap::new();
        let cur = |mem, cpu| vec![entry(7, &[(A_MEM, mem), (A_PROCS, 1), (A_CPU, cpu)])];
        let first = sparse(&mut last, &cur(1000, 0), true);
        assert_eq!(first, vec![entry(7, &[(A_MEM, 1000), (A_PROCS, 1)])]);

        assert!(sparse(&mut last, &cur(1005, 0), false).is_empty());
        // Exactly 1% is not more than 1%.
        assert!(sparse(&mut last, &cur(1010, 0), false).is_empty());
        assert_eq!(
            sparse(&mut last, &cur(1011, 0), false),
            vec![entry(7, &[(A_MEM, 1011)])]
        );
        assert_eq!(
            sparse(&mut last, &cur(1011, 1), false),
            vec![entry(7, &[(A_CPU, 1)])]
        );
        assert_eq!(
            sparse(&mut last, &[], false),
            vec![entry(7, &[(A_PROCS, 0)])]
        );
        assert!(sparse(&mut last, &[], false).is_empty());
        assert!(last.is_empty());
    }

    #[test]
    fn reconstruct_fills_unchanged_fields() {
        let lists = reconstruct(&three(&[]), true);
        assert_eq!(lists.len(), 3);
        for list in &lists {
            assert_eq!(list.iter().find(|e| e.id == 7).unwrap().v[A_MEM], 1000);
        }
        assert_eq!(lists[2][0].v[A_CPU], 0);
        // The exit marker removes the app from that row on.
        let gone = reconstruct(&three(&[entry(7, &[(A_PROCS, 0)])]), true);
        assert!(gone[2].is_empty());
    }

    /// What `sparse` writes over a run, read back by `reconstruct`, gives the values it was fed, within 1%.
    #[test]
    fn sparse_then_reconstruct_round_trips() {
        let mut last = HashMap::new();
        let mut rows = Vec::new();
        let mut fed = Vec::new();
        for t in 0..150i64 {
            let mut cur = vec![entry(
                1,
                &[(A_MEM, 5000 + t as u64 * 7), (A_PROCS, 1 + (t as u64 / 40))],
            )];
            if !(50..90).contains(&t) {
                cur.push(entry(2, &[(A_MEM, 800), (A_PROCS, 2), (A_VRAM, 64)]));
            }
            if t % 7 == 0 {
                cur[0].v[A_CPU] = 9;
                cur[0].mask |= 1 << A_CPU;
            }
            let full = t % 60 == 0;
            rows.push(row(t, 1, full, &sparse(&mut last, &cur, full)));
            fed.push(cur);
        }
        for (list, cur) in reconstruct(&rows, true).iter().zip(&fed) {
            assert_eq!(list.len(), cur.len());
            for c in cur {
                let e = list.iter().find(|e| e.id == c.id).unwrap();
                assert_eq!(e.v[A_PROCS], c.v[A_PROCS]);
                assert_eq!(e.v[A_VRAM], c.v[A_VRAM]);
                assert_eq!(e.v[A_CPU], c.v[A_CPU]);
                assert!(e.v[A_MEM].abs_diff(c.v[A_MEM]) * 100 <= e.v[A_MEM]);
            }
        }
    }

    /// A damaged app list must not stop the rollup or lose the row's system values.
    #[test]
    fn rollup_survives_a_list_that_cannot_be_decoded() {
        let mut rows = three(&[]);
        rows[1].apps = vec![9, 9, 9];
        rows[1].dev = Vec::new();
        for r in &mut rows {
            r.sys.v[S_CPU] = Some(600);
        }
        let r = rollup(&rows, 600, true);
        assert_eq!((r.sys.n, r.sys.v[S_CPU]), (3, Some(600)));
        let a = app(&r, 7);
        // Row 1 gives nothing for the app; rows 0 and 2 still count.
        assert_eq!((a.v[A_CPU], a.v[A_MEM]), (33, 667));
        assert!(reconstruct(&rows, true)[1].is_empty());
    }

    /// Peaks left out of minute rows are read back correctly when the minutes are rolled into 5 minutes.
    #[test]
    fn left_out_peaks_survive_a_second_rollup() {
        let minute = |t: i64, mem: u64, disk: u64| {
            let rows: Vec<Row> = (t..t + 60)
                .map(|s| {
                    let fields = [(A_MEM, mem), (A_PROCS, 1), (A_DISK_R, disk), (A_CPU, 50)];
                    row(s, 1, s % 60 == 0, &[entry(7, &fields)])
                })
                .collect();
            rollup(&rows, t, true)
        };
        // Constant within each minute: no peak is stored at all.
        let (a, b) = (minute(600, 1000, 40), minute(660, 3000, 100));
        for (m, mem, disk) in [(&a, 1000, 40), (&b, 3000, 100)] {
            let e = app(m, 7);
            assert_eq!(
                e.mask,
                1 << A_MEM | 1 << A_PROCS | 1 << A_DISK_R | 1 << A_CPU
            );
            assert_eq!(app_peak(&e, A_MEM_PK, 60), mem);
            assert_eq!(app_peak(&e, A_DISK_PK, 60), disk);
            assert_eq!(app_peak(&e, A_CPU_PK, 60), 50);
        }
        let five = rollup(&[a, b], 600, false);
        let e = app(&five, 7);
        assert_eq!((e.v[A_MEM], e.v[A_MEM_PK]), (2000, 3000));
        assert_eq!((e.v[A_DISK_R], e.v[A_DISK_PK]), (8400, 100));
        // CPU stayed flat over both minutes, so there is still nothing to store.
        assert!(!has(&e, A_CPU_PK));
        assert_eq!(app_peak(&e, A_CPU_PK, 120), 50);
    }

    #[test]
    fn rollup_devices() {
        use crate::model::{D_GPU, D_VRAM_TOTAL};
        let mut rows = three(&[]);
        let dev = |r, g| {
            pack::encode(
                &[entry(
                    3,
                    &[(D_DISK_R, r), (D_GPU, g), (D_VRAM_TOTAL, 8_000_000)],
                )],
                true,
            )
        };
        rows[0].dev = dev(100, 2000);
        rows[1].dev = dev(500, 4000);
        let r = rollup(&rows, 600, true);
        let (_, d) = pack::decode(&r.dev).unwrap();
        assert_eq!(d.len(), 1);
        assert_eq!((d[0].v[D_DISK_R], d[0].v[D_DISK_PK]), (600, 500));
        assert_eq!((d[0].v[D_GPU], d[0].v[D_GPU_PK]), (2000, 4000));
        assert_eq!(d[0].v[D_VRAM_TOTAL], 8_000_000);
    }
}
