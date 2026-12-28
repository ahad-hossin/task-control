//! Splits watts between apps, estimates the parts nobody measures, and works out the cost. P4.
//! No system call here, and only `graph` and `costs` read the database.

use std::collections::HashMap;

use rusqlite::types::ValueRef;
use rusqlite::{Connection, Result};

use super::Out;
use crate::db::graph_source;
use crate::model::{
    Entry, Level, SysVals, A_CPU, A_ENERGY, A_GPU, D_DISK_ACT, S_CPU, S_CPU_TEMP, S_E_CPU, S_E_EST,
    S_E_GPU, S_E_LOSS, S_GPU,
};
use crate::pack;
use crate::ui::fmt;

/// µJ in 0.1 J, the unit of every stored energy.
const DJ: u64 = 100_000;

/// Parts of 0.1 J that have not been given to an app or a column yet. A field of the `Engine`.
#[derive(Default)]
pub struct Power {
    /// µJ per app.
    apps: HashMap<u32, u64>,
    est: u64,
    loss: u64,
}

/// Adds `uj` to `rest` and takes the whole 0.1 J out of it.
fn whole(rest: &mut u64, uj: u64) -> u64 {
    *rest += uj;
    let dj = *rest / DJ;
    *rest %= DJ;
    dj
}

impl Power {
    /// Fills in the temperature and energy columns of `sys` and `A_ENERGY` of the apps in `cur`,
    /// whose shares of CPU and GPU are final and whose masks are not set yet. `cur` is empty when
    /// the apps of this second are not known.
    ///
    /// The apps never get more than CPU and GPU used in this second, so what is left of the four
    /// energy columns, "Idle and system", is never below zero. Without the energy of the CPU there
    /// is no estimate, no loss and no energy of an app.
    pub fn apply(&mut self, s: Option<&Out>, sys: &mut SysVals, dev: &[Entry], cur: &mut [Entry]) {
        let Some(s) = s else { return };
        sys.v[S_CPU_TEMP] = s.cpu_temp.map(u64::from);
        sys.v[S_E_CPU] = s.e_cpu;
        sys.v[S_E_GPU] = s.e_gpu;
        let Some(cpu) = s.e_cpu else { return };
        let gpu = s.e_gpu.unwrap_or(0);

        // mW over one second is mJ.
        let est = estimate(&s.set, dev) * 1000;
        let lost = loss((cpu + gpu) * DJ + est, s.set.efficiency);
        sys.v[S_E_EST] = Some(whole(&mut self.est, est));
        sys.v[S_E_LOSS] = Some(whole(&mut self.loss, lost));

        // 0.1 W over one second is 0.1 J.
        for (energy, idle, field, all) in
            [(cpu, s.idle.0, A_CPU, S_CPU), (gpu, s.idle.1, A_GPU, S_GPU)]
        {
            let above = energy.saturating_sub(u64::from(idle)) * DJ;
            let used = cur.iter().filter(|e| e.v[field] > 0);
            let uses: Vec<_> = used.map(|e| (e.id, e.v[field])).collect();
            // Use that belongs to no app takes its share too, and it stays in "Idle and system".
            let known: u64 = uses.iter().map(|u| u.1).sum();
            let total = known.max(sys.v[all].unwrap_or(0)).max(1);
            let theirs = u128::from(above) * u128::from(known) / u128::from(total);
            for (id, uj) in split(theirs as u64, &uses) {
                *self.apps.entry(id).or_default() += uj;
            }
        }
        let mut left = cpu + gpu;
        for e in cur {
            let Some(rest) = self.apps.get_mut(&e.id) else {
                continue;
            };
            // What does not fit into this second waits for the next.
            let dj = (*rest / DJ).min(left);
            *rest -= dj * DJ;
            left -= dj;
            e.v[A_ENERGY] = dj;
        }
        self.apps.retain(|_, rest| *rest > 0);
    }
}

/// Splits `above_mj` by share. The sum of the parts is never above it. Any unit will do: `Power`
/// passes µJ, so that rounding down costs an app nothing that counts.
pub fn split(above_mj: u64, uses: &[(u32, u64)]) -> Vec<(u32, u64)> {
    let sum: u128 = uses.iter().map(|u| u128::from(u.1)).sum();
    let part = |used: u64| (u128::from(above_mj) * u128::from(used) / sum.max(1)) as u64;
    uses.iter().map(|&(id, used)| (id, part(used))).collect()
}

/// What the estimates are made from.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Set {
    /// Memory modules.
    pub ram: u32,
    /// Device ID and type.
    pub disks: Vec<(u32, Part)>,
    /// Those of them that Windows has switched off.
    pub asleep: Vec<u32>,
    pub board_w: u32,
    /// Of the power supply, percent.
    pub efficiency: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Part {
    Nvme,
    Ssd,
    Hdd,
}

/// Memory, disks, motherboard and fans, mW.
pub fn estimate(set: &Set, dev: &[Entry]) -> u64 {
    let disk = |&(id, part): &(u32, Part)| {
        let (idle, busy) = match part {
            Part::Hdd if set.asleep.contains(&id) => return 1000,
            Part::Nvme => (1000, 6000),
            Part::Ssd => (500, 3000),
            Part::Hdd => (5000, 7000),
        };
        let active = dev
            .iter()
            .find(|e| e.id == id)
            .map_or(0, |e| e.v[D_DISK_ACT]);
        idle + (busy - idle) * active.min(10_000) / 10_000
    };
    let disks: u64 = set.disks.iter().map(disk).sum();
    u64::from(set.ram) * 2000 + disks + u64::from(set.board_w) * 1000
}

/// Loss of the power supply, mW. In the unit of `dc_mw`, if that is another.
pub fn loss(dc_mw: u64, efficiency: u32) -> u64 {
    match u64::from(efficiency) {
        e @ 1..=99 => (u128::from(dc_mw) * u128::from(100 - e) / u128::from(e)) as u64,
        _ => 0,
    }
}

/// Watts of motherboard and fans, never below 0.
pub fn board_from_wall(wall_w: u32, efficiency: u32, without_board_mw: u64) -> u32 {
    let dc = u64::from(wall_w) * 10 * u64::from(efficiency);
    ((dc.saturating_sub(without_board_mw) + 500) / 1000) as u32
}

const WEEK: i64 = 7 * 86_400;

/// The lowest minute of this and of last week: the watts when idle.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Idle {
    /// Weeks since 1970.
    week: i64,
    this: Option<u32>,
    last: Option<u32>,
}

impl Idle {
    /// Adds the average of a minute and returns the watts when idle, both in 0.1 W.
    pub fn push(&mut self, now: i64, minute_avg: u32) -> u32 {
        let week = now.div_euclid(WEEK);
        if week != self.week {
            self.last = self.this.take().filter(|_| week == self.week + 1);
            self.week = week;
        }
        self.this = Some(self.this.map_or(minute_avg, |w| w.min(minute_avg)));
        self.watts().unwrap_or(minute_avg)
    }

    /// `None` before the first minute.
    pub fn watts(&self) -> Option<u32> {
        self.this.into_iter().chain(self.last).min()
    }

    /// From the setting `idle_watts`.
    pub fn load(s: &str) -> Idle {
        let mut parts = s.split(':');
        let mut number = || parts.next().and_then(|p| p.parse::<i64>().ok());
        let Some(week) = number() else {
            return Idle::default();
        };
        let mut watts = || number().and_then(|w| u32::try_from(w).ok());
        Idle {
            week,
            this: watts(),
            last: watts(),
        }
    }

    pub fn save(&self) -> String {
        let text = |w: Option<u32>| w.map_or(String::new(), |w| w.to_string());
        format!("{}:{}:{}", self.week, text(self.this), text(self.last))
    }
}

/// One point of the Power tab, in watts.
#[derive(Clone, PartialEq, Debug)]
pub struct PowerPt {
    pub t: i64,
    /// Seconds of recording.
    pub n: u32,
    pub cpu: f64,
    pub gpu: Option<f64>,
    pub est: f64,
    pub loss: f64,
}

/// Energy in 0.1 J.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Costs {
    /// Start of each local day.
    pub days: Vec<(i64, u64)>,
    /// Those that used most come first. What is missing to `total` is "Idle and system".
    pub apps: Vec<(u32, u64)>,
    pub total: u64,
    /// Seconds recorded.
    pub secs: u32,
}

/// One point per bucket in which the energy of the CPU is known, as `Db::graph` with
/// `Measure::Power`, whose average is the sum of the four parts.
pub fn graph(
    conn: &Connection,
    level: Level,
    from: i64,
    to: i64,
    buckets: u32,
) -> Result<Vec<PowerPt>> {
    let span = i128::from(to) - i128::from(from);
    let secs = i128::from(level.secs());
    // No more buckets than the range can have rows.
    let buckets = i128::from(buckets.min(4096)).min((span + secs - 1) / secs);
    let sql = format!(
        "SELECT min(t), total(n), total(e_cpu), iif(count(e_gpu)>0, total(e_gpu), NULL),
           total(e_est), total(e_loss) FROM {}
         WHERE t>=?1 AND t<?2 AND e_cpu IS NOT NULL AND n>0",
        graph_source(level)
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let edge = |b: i128| (i128::from(from) + (b * span + buckets - 1) / buckets) as i64;
    let mut out = Vec::new();
    for b in 0..buckets {
        let pt = stmt.query_row((edge(b), edge(b + 1)), |r| {
            let Some(t) = r.get::<_, Option<i64>>(0)? else {
                return Ok(None);
            };
            let n: f64 = r.get(1)?;
            let watts = |dj: f64| dj / 10.0 / n;
            Ok(Some(PowerPt {
                t,
                n: n as u32,
                cpu: watts(r.get(2)?),
                gpu: r.get::<_, Option<f64>>(3)?.map(watts),
                est: watts(r.get(4)?),
                loss: watts(r.get(5)?),
            }))
        })?;
        out.extend(pt);
    }
    Ok(out)
}

/// The longest range of `costs`: 31 days, and an hour for a clock change.
const COSTS_MAX: i64 = 31 * 86_400 + 3600;

/// At most 31 days.
///
/// Counts the rows that lie in the range as a whole, so take `from` and `to` from
/// `fmt::day_start`: every day starts with a row. The newest minutes are not in the 5-minute rows
/// yet and come from the finer levels.
///
/// shortcut: a longer range would decode 300 MB a year. Add a table of days if that is asked for.
pub fn costs(conn: &Connection, from: i64, to: i64) -> Result<Costs> {
    let mut at = from.max(to.saturating_sub(COSTS_MAX));
    let mut out = Costs::default();
    let mut apps: HashMap<u32, u64> = HashMap::new();
    // The day of the rows read now: start and end.
    let mut day = (0, i64::MIN);
    for level in [Level::M5, Level::M1, Level::S1] {
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT t,n,e_cpu,e_gpu,e_est,e_loss,apps FROM {} WHERE t>=?1 AND t<=?2 ORDER BY t",
            level.table()
        ))?;
        let mut rows = stmt.query((at, to.saturating_sub(level.secs())))?;
        while let Some(r) = rows.next()? {
            // As everywhere, a value of the wrong type is unknown and not an error.
            let int = |i| match r.get_ref(i) {
                Ok(ValueRef::Integer(v)) => u64::try_from(v).ok(),
                _ => None,
            };
            let (Some(t), n) = (int(0), int(1).unwrap_or(0)) else {
                continue;
            };
            let t = t as i64;
            at = t + level.secs();
            let Some(cpu) = int(2) else { continue };
            let sum = cpu + (3..=5).filter_map(int).sum::<u64>();
            if t >= day.1 {
                let start = fmt::day_start(t).unwrap_or(t);
                // 36 hours after its start is always in the next day.
                let next = fmt::day_start(start + 36 * 3600).filter(|&n| n > t);
                day = (start, next.unwrap_or(t + 1));
                out.days.push((start, 0));
            }
            if let Some(d) = out.days.last_mut() {
                d.1 += sum;
            }
            out.total += sum;
            out.secs = out.secs.saturating_add(n as u32);
            let list = match r.get_ref(6) {
                Ok(ValueRef::Blob(b)) => pack::decode(b).map_or(Vec::new(), |l| l.1),
                _ => Vec::new(),
            };
            for e in list.iter().filter(|e| e.v[A_ENERGY] > 0) {
                *apps.entry(e.id).or_default() += e.v[A_ENERGY];
            }
        }
    }
    out.apps = apps.into_iter().collect();
    out.apps
        .sort_unstable_by_key(|&(id, dj)| (std::cmp::Reverse(dj), id));
    Ok(out)
}

/// Price of `dj` times 0.1 J.
pub fn price(dj: u64, per_kwh: f64) -> f64 {
    dj as f64 / 36_000_000.0 * per_kwh
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{self, Db};
    use crate::model::{Measure, Row, A_MEM, A_PROCS};
    use crate::recorder::test_dir;
    use crate::rollup;

    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self, below: u64) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 33) % below
        }
    }

    /// An app with this share of CPU and GPU.
    fn app(id: u32, cpu: u64, gpu: u64) -> Entry {
        let mut e = Entry {
            id,
            ..Entry::default()
        };
        (e.v[A_CPU], e.v[A_GPU], e.v[A_PROCS]) = (cpu, gpu, 1);
        e
    }

    fn sys(cpu: u64, gpu: u64) -> SysVals {
        let mut s = SysVals {
            n: 1,
            ..SysVals::default()
        };
        (s.v[S_CPU], s.v[S_GPU]) = (Some(cpu), Some(gpu));
        s
    }

    fn out(cpu: u64, gpu: Option<u64>, idle: (u32, u32)) -> Out {
        Out {
            e_cpu: Some(cpu),
            e_gpu: gpu,
            idle,
            set: Set {
                ram: 2,
                disks: vec![(1, Part::Nvme), (2, Part::Hdd)],
                board_w: 25,
                efficiency: 90,
                ..Set::default()
            },
            ..Out::default()
        }
    }

    const PARTS: [usize; 4] = [S_E_CPU, S_E_GPU, S_E_EST, S_E_LOSS];

    fn total(s: &SysVals) -> u64 {
        PARTS.iter().filter_map(|&i| s.v[i]).sum()
    }

    /// Made-up seconds with everything that changes: load, apps, idle watts, a card that is
    /// sometimes unknown.
    fn seconds(n: i64, from: i64) -> Vec<(Row, Vec<Entry>)> {
        let mut g = Lcg(7);
        let mut power = Power::default();
        let mut last = HashMap::new();
        let row = |t| {
            let mut disk = Entry {
                id: 1,
                ..Entry::default()
            };
            disk.v[D_DISK_ACT] = g.next(10_001);
            let mut cur: Vec<Entry> = (1..=g.next(40) as u32)
                .map(|id| {
                    let mut e = app(id * 3, g.next(3) * g.next(300), g.next(2) * g.next(900));
                    e.v[A_MEM] = 1000;
                    e
                })
                .collect();
            let sum = |i: usize| cur.iter().map(|e| e.v[i]).sum::<u64>();
            let mut s = sys(sum(A_CPU) + g.next(200), sum(A_GPU).min(10_000));
            let gpu = (g.next(10) > 0).then(|| 150 + g.next(3000));
            let o = out(200 + g.next(1500), gpu, (250 + g.next(50) as u32, 180));
            power.apply(Some(&o), &mut s, &[disk], &mut cur);
            for e in &mut cur {
                e.mask = (0..crate::model::NF).fold(0, |m, i| m | u32::from(e.v[i] != 0) << i);
            }
            let full = t % 60 == 0;
            let list = rollup::sparse(&mut last, &cur, full);
            let row = Row {
                t,
                sys: s,
                dev: pack::encode(&[], true),
                apps: pack::encode(&list, full),
                by_dev: Vec::new(),
            };
            (row, cur)
        };
        (from..from + n).map(row).collect()
    }

    fn of_apps(list: &[Entry]) -> u64 {
        list.iter().map(|e| e.v[A_ENERGY]).sum()
    }

    #[test]
    fn parts_add_up_in_every_row() {
        let mut apps = 0;
        for (row, cur) in seconds(1000, 0) {
            let s = &row.sys;
            let measured = s.v[S_E_CPU].unwrap() + s.v[S_E_GPU].unwrap_or(0);
            let given = of_apps(&cur);
            assert!(given <= measured, "{given} of {measured}");
            // Idle and system is the rest, and holds at least the estimate and the loss.
            let system = total(s) - given;
            assert!(system >= s.v[S_E_EST].unwrap() + s.v[S_E_LOSS].unwrap());
            let stored = pack::decode(&row.apps).unwrap().1;
            assert_eq!(of_apps(&stored), given, "the row has all of it");
            apps += given;
        }
        assert!(apps > 100_000, "the test gives something to apps: {apps}");
    }

    #[test]
    fn nothing_is_lost_over_time() {
        // 40 W above idle. One app has 0.1 % of the processor time: 0.04 W, or 14.4 J in 6 minutes.
        // The estimate is 35.04 W for 2 modules, 2 disks and the board, the loss a ninth of 155.04 W.
        let o = out(900, Some(300), (500, 200));
        let mut p = Power::default();
        let (mut small, mut large, mut est, mut lost, mut most) = (0, 0, 0, 0, 0);
        let mut dev = Entry {
            id: 1,
            ..Entry::default()
        };
        dev.v[D_DISK_ACT] = 80; // 1.04 W
        for _ in 0..360 {
            let mut cur = [app(1, 10, 0), app(2, 9000, 0)];
            let mut s = sys(10_000, 0);
            p.apply(Some(&o), &mut s, &[dev], &mut cur);
            small += cur[0].v[A_ENERGY];
            large += cur[1].v[A_ENERGY];
            most = most.max(cur[0].v[A_ENERGY]);
            est += s.v[S_E_EST].unwrap();
            lost += s.v[S_E_LOSS].unwrap();
        }
        assert_eq!((small, most), (144, 1));
        assert_eq!(large, 360 * 360, "36 W: 1 W more went to no app");
        assert_eq!(est, 360 * 35_040 / 100);
        // Rounding to µJ takes less than one 0.1 J.
        assert!((62_015..=62_016).contains(&lost), "{lost}");
    }

    #[test]
    fn who_gets_the_energy() {
        let mut p = Power::default();
        let mut one = [app(1, 10_000, 0)];
        let mut s = sys(10_000, 0);
        p.apply(Some(&out(900, None, (500, 0))), &mut s, &[], &mut one);
        assert_eq!(one[0].v[A_ENERGY], 400, "one app with all of it");
        assert_eq!(s.v[S_E_GPU], None);

        // An almost idle app does not get the watts of what no app did.
        let mut one = [app(1, 1, 0)];
        p.apply(
            Some(&out(900, None, (500, 0))),
            &mut sys(100, 0),
            &[],
            &mut one,
        );
        assert_eq!(one[0].v[A_ENERGY], 4);

        // GPU by GPU time, on top of the CPU's.
        let mut two = [app(1, 0, 3000), app(2, 5000, 1000)];
        let o = out(600, Some(1200), (500, 200));
        p.apply(Some(&o), &mut sys(5000, 4000), &[], &mut two);
        assert_eq!((two[0].v[A_ENERGY], two[1].v[A_ENERGY]), (750, 350));

        // Below idle, and nobody at work.
        let mut one = [app(1, 100, 100)];
        p.apply(
            Some(&out(400, Some(100), (500, 200))),
            &mut sys(100, 100),
            &[],
            &mut one,
        );
        assert_eq!(one[0].v[A_ENERGY], 0);
        p = Power::default();
        let mut s = sys(0, 0);
        p.apply(Some(&out(400, Some(100), (0, 0))), &mut s, &[], &mut []);
        assert_eq!(total(&s), 400 + 100 + 350 + 94);
    }

    #[test]
    fn unknown_stays_unknown() {
        let mut p = Power::default();
        let mut cur = [app(1, 5000, 5000)];
        let mut s = sys(5000, 5000);
        p.apply(None, &mut s, &[], &mut cur);
        assert_eq!(s, sys(5000, 5000));
        let mut o = out(0, Some(900), (0, 0));
        (o.e_cpu, o.cpu_temp) = (None, Some(615));
        p.apply(Some(&o), &mut s, &[], &mut cur);
        assert_eq!(s.v[S_CPU_TEMP], Some(615));
        assert_eq!(PARTS.map(|i| s.v[i]), [None, Some(900), None, None]);
        assert_eq!(cur[0].v[A_ENERGY], 0);
    }

    /// Leftovers of many apps can come due in a second that used almost nothing.
    #[test]
    fn apps_never_get_more_than_the_second_used() {
        let mut p = Power {
            apps: (1..=50).map(|id| (id, DJ - 1)).collect(),
            ..Power::default()
        };
        let mut cur: Vec<Entry> = (1..=50).map(|id| app(id, 1, 0)).collect();
        let o = out(3, None, (0, 0));
        let mut given = 0;
        for _ in 0..17 {
            cur.iter_mut().for_each(|e| e.v[A_ENERGY] = 0);
            p.apply(Some(&o), &mut sys(50, 0), &[], &mut cur);
            assert!(of_apps(&cur) <= 3);
            given += of_apps(&cur);
        }
        assert_eq!(given, 51, "and what had to wait comes later");
    }

    #[test]
    fn split_is_never_above() {
        assert_eq!(
            split(100, &[(1, 1), (2, 1), (3, 1)]),
            [(1, 33), (2, 33), (3, 33)]
        );
        assert_eq!(split(100, &[(1, 5)]), [(1, 100)]);
        assert_eq!(split(100, &[(1, 0)]), [(1, 0)]);
        assert_eq!(split(100, &[]), []);
        assert_eq!(split(u64::MAX, &[(1, u64::MAX)]), [(1, u64::MAX)]);
    }

    #[test]
    fn a_minute_is_the_sum_of_its_seconds() {
        let rows = seconds(60, 6000);
        let mut each: HashMap<u32, u64> = HashMap::new();
        for e in rows.iter().flat_map(|r| &r.1) {
            *each.entry(e.id).or_default() += e.v[A_ENERGY];
        }
        each.retain(|_, dj| *dj > 0);
        let rows: Vec<Row> = rows.into_iter().map(|r| r.0).collect();
        let minute = rollup::rollup(&rows, 6000, true);
        for i in PARTS {
            let sum: u64 = rows.iter().filter_map(|r| r.sys.v[i]).sum();
            assert_eq!(minute.sys.v[i], Some(sum));
        }
        let list = pack::decode(&minute.apps).unwrap().1.into_iter();
        let list = list.filter(|e| e.v[A_ENERGY] > 0);
        let rolled: HashMap<u32, u64> = list.map(|e| (e.id, e.v[A_ENERGY])).collect();
        assert_eq!(rolled, each);
    }

    #[test]
    fn estimates() {
        assert_eq!(loss(90_000, 90), 10_000);
        assert_eq!(loss(90_000, 50), 90_000);
        assert_eq!(loss(90_000, 100), 0);
        assert_eq!(loss(90_000, 0), 0);
        assert_eq!(board_from_wall(200, 90, 150_000), 30);
        assert_eq!(board_from_wall(100, 90, 150_000), 0, "never below 0");

        let mut set = out(0, None, (0, 0)).set;
        let mut dev = [Entry::default(); 2];
        (dev[0].id, dev[1].id) = (1, 2);
        let parts = 4000 + 25_000;
        assert_eq!(estimate(&set, &dev), parts + 1000 + 5000);
        assert_eq!(estimate(&set, &[]), parts + 1000 + 5000);
        (dev[0].v[D_DISK_ACT], dev[1].v[D_DISK_ACT]) = (5000, 10_000);
        assert_eq!(estimate(&set, &dev), parts + 3500 + 7000);
        set.asleep = vec![2];
        assert_eq!(estimate(&set, &dev), parts + 3500 + 1000);
    }

    #[test]
    fn idle_over_three_weeks() {
        let day = |d: i64| 3000 * WEEK + d * 86_400;
        let mut idle = Idle::default();
        assert_eq!(idle.watts(), None);
        assert_eq!(idle.push(day(0), 900), 900);
        assert_eq!(idle.push(day(1), 300), 300);
        // A day of games.
        assert_eq!(idle.push(day(2), 3000), 300);
        assert_eq!(Idle::load(&idle.save()), idle);
        // Next week: what last week knew still counts.
        assert_eq!(idle.push(day(7), 3000), 300);
        assert_eq!(idle.push(day(8), 350), 300);
        // The week after: the lower value is too old.
        assert_eq!(idle.push(day(14), 3000), 350);
        assert_eq!(Idle::load(&idle.save()), idle);
        // Off for a month: nothing that old counts.
        assert_eq!(idle.push(day(50), 800), 800);
        for bad in ["", "x:1:2", "::"] {
            assert_eq!(Idle::load(bad).watts(), None);
        }
        assert_eq!(Idle::load("5::70").watts(), Some(70));
    }

    #[test]
    fn prices() {
        assert_eq!(price(36_000_000, 0.30), 0.30, "1 kWh");
        assert_eq!(price(36_000_000, 0.0), 0.0);
        assert_eq!(price(0, 0.30), 0.0);
    }

    fn filled(name: &str, rows: &[Row]) -> (std::path::PathBuf, Db) {
        let dir = test_dir(name);
        let mut db = db::open(&dir).unwrap().0.unwrap();
        db.write_rows(Level::S1, rows).unwrap();
        (dir, db)
    }

    #[test]
    fn graph_and_costs_of_the_history() {
        // 50 minutes around a local midnight, with a gap of 10.
        let midnight = fmt::day_start(1_798_295_400).unwrap();
        let mut rows = seconds(3000, midnight - 1500);
        rows.retain(|r| !(midnight + 300..midnight + 900).contains(&r.0.t));
        // In some seconds the CPU is not known.
        for r in rows.iter_mut().step_by(50) {
            PARTS.iter().for_each(|&i| r.0.sys.v[i] = None);
            r.0.apps = pack::encode(&[], false);
            r.1.clear();
        }
        let mut apps: HashMap<u32, u64> = HashMap::new();
        for e in rows.iter().flat_map(|r| &r.1) {
            *apps.entry(e.id).or_default() += e.v[A_ENERGY];
        }
        apps.retain(|_, dj| *dj > 0);
        let rows: Vec<Row> = rows.into_iter().map(|r| r.0).collect();
        let sum = |from, to| {
            let rows = rows.iter().filter(|r| (from..to).contains(&r.t));
            rows.map(|r| total(&r.sys)).sum::<u64>()
        };
        let (dir, mut db) = filled("costs", &rows);
        let (from, to) = (midnight - 86_400, midnight + 86_400);

        // From the seconds alone, and then with 5-minute rows, minutes and the seconds after them.
        for rolled in [false, true] {
            if rolled {
                db.roll_and_prune(midnight + 1500).unwrap();
                let mut count = |t: &str| {
                    let sql = format!("SELECT count(*) FROM {t}");
                    let conn = &mut *db.conn();
                    conn.query_row(&sql, [], |r| r.get::<_, i64>(0)).unwrap()
                };
                assert!(count("m1") > 0 && count("m5") > 0);
            }
            let c = costs(db.conn(), from, to).unwrap();
            assert_eq!(c.total, sum(from, to));
            let day = |a, b| (a, sum(a, b));
            assert_eq!(c.days.len(), 2);
            assert_eq!(c.days[1], day(midnight, to));
            assert_eq!(c.days[0].1, day(from, midnight).1);
            assert_eq!(c.apps.iter().copied().collect::<HashMap<_, _>>(), apps);
            assert!(c.apps.is_sorted_by_key(|a| std::cmp::Reverse(a.1)));
            assert!(c.total > c.apps.iter().map(|a| a.1).sum());
            if !rolled {
                assert_eq!(c.secs as usize, rows.len() - rows.len().div_ceil(50));
            }
            assert_eq!(costs(db.conn(), to, to + 86_400).unwrap(), Costs::default());
        }

        for (level, step) in [(Level::S1, 7), (Level::M1, 100), (Level::M5, 1200)] {
            let (a, b) = (midnight - 1500, midnight + 1200);
            let buckets = ((b - a) / step) as u32;
            let parts = graph(db.conn(), level, a, b, buckets).unwrap();
            let whole = db.graph(level, a, b, buckets, Measure::Power, None);
            let whole = whole.unwrap();
            assert_eq!(parts.len(), whole.len());
            assert!(!parts.is_empty());
            for (p, w) in parts.iter().zip(&whole) {
                assert_eq!((p.t, p.n), (w.t, w.n));
                let sum = p.cpu + p.gpu.unwrap_or(0.0) + p.est + p.loss;
                assert!((sum * 10.0 - w.avg).abs() < 1e-6, "{p:?} {w:?}");
            }
        }
        assert!(graph(db.conn(), Level::S1, 5, 5, 10).unwrap().is_empty());
        assert!(graph(db.conn(), Level::S1, 5, 9, 0).unwrap().is_empty());
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_card_that_is_unknown_is_not_zero_watts() {
        let mut rows: Vec<Row> = seconds(20, 6000).into_iter().map(|r| r.0).collect();
        rows.iter_mut().for_each(|r| r.sys.v[S_E_GPU] = None);
        let (dir, mut db) = filled("no-card", &rows);
        let p = graph(db.conn(), Level::S1, 6000, 6020, 1).unwrap();
        assert_eq!((p.len(), p[0].gpu), (1, None));
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }
}
