//! Slowdowns (E6) and critical temperatures (P7).
//!
//! Arithmetic on the values of the sampler; nothing is allocated while all is below its limits
//! and no temperature limit is set.

use std::collections::HashMap;
use std::sync::Arc;

use super::{record, Event, Kind, Who};
use crate::apps::clean;
use crate::lang;
use crate::model::{
    Entry, SysVals, A_CPU, A_DISK_R, A_DISK_W, A_GPU, A_MEM, D_DISK_ACT, D_TEMP, S_CPU, S_CPU_TEMP,
    S_DISK_ACT, S_DISK_R, S_DISK_W, S_MEM, S_MEM_TOTAL,
};
use crate::pack;
use crate::recorder::{lock, DeviceInfo, Notice, Shared, DEV_DISK, DEV_GPU};
use crate::ui::fmt;

/// A longer time between two values ends what was going on: nobody knows what happened.
const GAP: i64 = 5;
/// An event that goes on is brought up to date this often.
const AGAIN: i64 = 60;
/// A sensor is not told as a notification more often than this.
const QUIET: i64 = 1800;
/// Limits of the settings `temp_max_*`, °C.
const LIMITS: std::ops::RangeInclusive<u64> = 40..=120;

/// Says when a value has been high for long enough, and when it is over.
#[derive(Clone, Debug)]
pub struct Held {
    on: u64,
    off: u64,
    secs: i64,
    /// Below `off` this long, it is over.
    off_secs: i64,
    since: Option<i64>,
    active: bool,
    below: Option<i64>,
    /// The last time it was not below `off`.
    high: i64,
    last: Option<i64>,
    /// The last `Ended` was because it went down, and not because nothing is known.
    cooled: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    Idle,
    /// Now long enough; since when.
    Began(i64),
    Going,
    /// From when to when it was high.
    Ended(i64, i64),
}

impl Held {
    /// On after `secs` at `on` or above; off after 10 seconds below `off`.
    pub fn new(on: u64, off: u64, secs: i64) -> Held {
        Held {
            on,
            off,
            secs,
            off_secs: 10,
            since: None,
            active: false,
            below: None,
            high: 0,
            last: None,
            cooled: false,
        }
    }

    pub fn push(&mut self, t: i64, v: Option<u64>) -> Step {
        let gap = self.last.is_some_and(|l| t < l || t - l > GAP);
        self.last = Some(t);
        self.cooled = false;
        let mut ended = None;
        if gap || v.is_none() {
            ended = self.end();
        }
        let Some(v) = v else {
            return ended.unwrap_or(Step::Idle);
        };
        if !self.active {
            if v < self.on {
                self.since = None;
                return ended.unwrap_or(Step::Idle);
            }
            let since = *self.since.get_or_insert(t);
            if ended.is_none() && t - since >= self.secs {
                (self.active, self.high) = (true, t);
                return Step::Began(since);
            }
            return ended.unwrap_or(Step::Idle);
        }
        if v >= self.off {
            (self.below, self.high) = (None, t);
        } else if t - *self.below.get_or_insert(t) >= self.off_secs {
            self.cooled = true;
            return self.end().unwrap_or(Step::Idle);
        }
        Step::Going
    }

    fn end(&mut self) -> Option<Step> {
        let ended = self
            .since
            .filter(|_| self.active)
            .map(|since| Step::Ended(since, self.high));
        (self.since, self.below, self.active) = (None, None, false);
        ended
    }

    /// Whether use is added up: from the first value at the limit on.
    fn counts(&self, v: u64) -> bool {
        self.since.is_some() && (v >= self.on || self.active && v >= self.off)
    }
}

/// One of the three values that make a slowdown.
struct Measure {
    key: &'static str,
    name: &'static str,
    held: Held,
    /// What each app used while it was high, and the whole PC in the same seconds.
    used: HashMap<u32, u64>,
    total: u64,
    highest: u64,
    sum: u64,
    n: u64,
    subject: String,
    who: Who,
    told: i64,
}

impl Measure {
    fn new(key: &'static str, name: &'static str, on: u64, off: u64) -> Measure {
        Measure {
            key,
            name,
            held: Held::new(on, off, 30),
            used: HashMap::new(),
            total: 0,
            highest: 0,
            sum: 0,
            n: 0,
            subject: String::new(),
            who: Who::Nobody,
            told: 0,
        }
    }

    fn clear(&mut self) {
        self.used.clear();
        (self.total, self.highest, self.sum, self.n) = (0, 0, 0, 0);
    }

    fn detail(&self, shared: &Shared) -> String {
        // lang: no
        let mut top: Vec<_> = self.used.iter().filter(|u| *u.1 > 0).collect();
        top.sort_unstable_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        let percent = |v: u64| (v * 100 / self.total.max(1)).min(100);
        let mut out = format!(
            "Measure: {}\nHighest: {}%\nAverage: {}%",
            self.name,
            self.highest / 100,
            self.sum / self.n.max(1) / 100
        );
        if let Some(&(&app, &used)) = top.first() {
            out += &format!("\nMost: {} ({}%)", app_name(shared, app), percent(used));
        }
        let next = top.iter().skip(1).take(2);
        let next: Vec<_> = next.map(|u| app_name(shared, *u.0)).collect();
        if !next.is_empty() {
            out += &format!("\nAlso: {}", next.join(", "));
        }
        out
    }

    fn event(&self, shared: &Shared, since: i64, until: i64, n: u32) -> Event {
        Event {
            t: since,
            until,
            kind: Kind::Slow,
            who: self.who.clone(),
            key: self.key.into(),
            subject: self.subject.clone(),
            detail: self.detail(shared),
            n,
        }
    }
}

/// A temperature sensor: the processor, or a device by its ID.
type Sensor = (u8, u32);
const PROCESSOR: Sensor = (u8::MAX, 0);

struct Heat {
    held: Held,
    limit: u64,
    name: String,
    highest: u64,
    app: String,
    told: i64,
    notified: Option<i64>,
}

pub struct Slow {
    measures: [Measure; 3],
    heat: HashMap<Sensor, Heat>,
}

impl Default for Slow {
    fn default() -> Slow {
        Slow {
            measures: [
                // lang: no
                Measure::new("cpu", "Processor", 9000, 8500),
                Measure::new("mem", "Memory", 9000, 8500),
                Measure::new("disk", "Disk", 9500, 9000),
            ],
            heat: HashMap::new(),
        }
    }
}

fn app_name(shared: &Shared, app: u32) -> String {
    let apps = lock(&shared.apps);
    let name = apps.meta(app).map(|m| clean(&m.name, 128));
    name.unwrap_or_else(|| "Unknown app".into()) // lang: no
}

fn most(cur: &[Entry], field: usize) -> Option<u32> {
    let used = cur.iter().filter(|e| e.v[field] > 0);
    used.max_by_key(|e| e.v[field]).map(|e| e.id)
}

impl Slow {
    /// Called by the sampler for each row: its time, system values and packed device list.
    /// `cur` is every running app with its values, empty when they are not known.
    pub fn tick(&mut self, shared: &Arc<Shared>, t: i64, sys: &SysVals, dev: &[u8], cur: &[Entry]) {
        // shortcut: at exit an open event ends where it was last brought up to date, up to 60 s
        // short.
        self.slowdowns(shared, t, sys, dev, cur);
        self.temperatures(shared, t, sys, dev, cur);
    }

    fn slowdowns(
        &mut self,
        shared: &Arc<Shared>,
        t: i64,
        sys: &SysVals,
        dev: &[u8],
        cur: &[Entry],
    ) {
        let v = &sys.v;
        let mem = v[S_MEM].zip(v[S_MEM_TOTAL]).filter(|m| m.1 > 0);
        let disk = v[S_DISK_R].zip(v[S_DISK_W]).map(|(r, w)| r + w);
        let values = [
            (v[S_CPU], v[S_CPU]),
            (mem.map(|(used, all)| used * 10_000 / all), v[S_MEM]),
            (v[S_DISK_ACT], disk),
        ];
        for (i, (m, (value, whole))) in self.measures.iter_mut().zip(values).enumerate() {
            match m.held.push(t, value) {
                Step::Ended(since, until) => record(shared, m.event(shared, since, until, 0)),
                Step::Going if t - m.told >= AGAIN => {
                    m.told = t;
                    record(
                        shared,
                        m.event(shared, m.held.since.unwrap_or(t), m.held.high, 0),
                    );
                }
                _ => {}
            }
            if m.held.since.is_none() {
                if !m.used.is_empty() || m.n > 0 {
                    m.clear();
                }
                continue;
            }
            let Some(value) = value.filter(|&v| m.held.counts(v)) else {
                continue;
            };
            m.highest = m.highest.max(value);
            m.sum += value;
            m.n += 1;
            m.total += whole.unwrap_or(0);
            for e in cur {
                let used = match i {
                    0 => e.v[A_CPU],
                    1 => e.v[A_MEM],
                    _ => e.v[A_DISK_R] + e.v[A_DISK_W],
                };
                *m.used.entry(e.id).or_default() += used;
            }
            // Began: the first value of this second is counted by now.
            if m.held.active && m.held.since.is_some_and(|s| t - s == m.held.secs) {
                let top = m.used.iter().filter(|u| *u.1 > 0);
                let top = top.max_by_key(|u| (*u.1, u32::MAX - u.0)).map(|u| *u.0);
                m.who = top.map_or(Who::Nobody, Who::App);
                let disk = (i == 2).then(|| busiest_disk(shared, dev)).flatten();
                m.subject = match (disk, top) {
                    (Some(disk), _) => disk,
                    (None, Some(app)) => app_name(shared, app),
                    (None, None) => m.name.into(),
                };
                m.told = t;
                record(shared, m.event(shared, t - m.held.secs, t, 1));
            }
        }
    }

    fn temperatures(
        &mut self,
        shared: &Arc<Shared>,
        t: i64,
        sys: &SysVals,
        dev: &[u8],
        cur: &[Entry],
    ) {
        // Without a setting there is no limit, and nothing is said.
        let limits = {
            let all = lock(&shared.settings);
            ["temp_max_cpu", "temp_max_gpu", "temp_max_disk"].map(|key| {
                let limit = all.get(key).and_then(|v| v.parse::<u64>().ok());
                limit.filter(|l| LIMITS.contains(l)).map(|l| l * 10)
            })
        };
        let [cpu, gpu, disk] = limits;
        if limits == [None; 3] {
            self.heat.clear();
            return;
        }
        let mut values = Vec::new();
        if let Some(limit) = cpu {
            let name = || Some("Processor".to_owned()); // lang: no
            values.push((PROCESSOR, sys.v[S_CPU_TEMP], limit, name()));
        }
        if gpu.is_some() || disk.is_some() {
            let devices = pack::decode(dev).map(|d| d.1).unwrap_or_default();
            let live = lock(&shared.live);
            for e in devices {
                let Some(d) = live.details.devices.iter().find(|d| d.id == e.id) else {
                    continue;
                };
                let limit = match d.kind {
                    DEV_GPU => gpu,
                    DEV_DISK => disk,
                    _ => None,
                };
                let Some(limit) = limit else {
                    continue;
                };
                // 0 is unknown.
                let value = Some(e.v[D_TEMP]).filter(|&v| v > 0);
                values.push(((d.kind, e.id), value, limit, Some(clean(&d.name, 128))));
            }
        }
        for (sensor, value, limit, name) in values {
            let held = || Held {
                off_secs: 60,
                ..Held::new(limit - 30, limit - 50, 60)
            };
            let heat = self.heat.entry(sensor).or_insert_with(|| Heat {
                held: held(),
                limit,
                name: name.unwrap_or_default(),
                highest: 0,
                app: String::new(),
                told: 0,
                notified: None,
            });
            // A new limit starts over: what was high under the old one says nothing now.
            if heat.limit != limit {
                (heat.held, heat.limit) = (held(), limit);
            }
            let step = heat.held.push(t, value);
            if heat.held.since.is_none() && !matches!(step, Step::Ended(..)) {
                heat.highest = 0;
            }
            heat.highest = heat.highest.max(value.unwrap_or(0));
            let field = match sensor.0 {
                u8::MAX => Some(A_CPU),
                DEV_GPU => Some(A_GPU),
                _ => None,
            };
            match step {
                Step::Began(since) => {
                    let app = field.and_then(|f| most(cur, f));
                    heat.app = app.map_or(String::new(), |a| app_name(shared, a));
                    heat.told = t;
                    record(shared, heat.event(sensor, Kind::TempHigh, since, t, 1));
                    if heat.notified.is_none_or(|n| t - n >= QUIET) {
                        heat.notified = Some(t);
                        let part = match sensor {
                            PROCESSOR => t!("Processor"),
                            _ => &heat.name,
                        };
                        let temp = fmt::temp(value.unwrap_or(heat.highest));
                        // lang: max 120
                        let mut text = tf!("{part} is at {temp}.", part = part, temp = temp);
                        if !heat.app.is_empty() {
                            let more = tf!("{app} uses it the most.", app = heat.app);
                            text = format!("{text} {more}");
                        }

                        shared.notify(Notice::Say {
                            title: Kind::TempHigh.title().into(),
                            text,
                            warning: true,
                        });
                    }
                }
                Step::Going if t - heat.told >= AGAIN => {
                    heat.told = t;
                    let since = heat.held.since.unwrap_or(t);
                    let until = heat.held.high;
                    record(shared, heat.event(sensor, Kind::TempHigh, since, until, 0));
                }
                Step::Ended(since, until) => {
                    record(shared, heat.event(sensor, Kind::TempHigh, since, until, 0));
                    // A sensor that fails, or a gap, is not "back to normal".
                    if heat.held.cooled {
                        record(shared, heat.event(sensor, Kind::TempOk, t, t, 1));
                    }
                    heat.highest = 0;
                }
                _ => {}
            }
        }
    }
}

impl Heat {
    fn event(&self, sensor: Sensor, kind: Kind, t: i64, until: i64, n: u32) -> Event {
        // lang: no
        let temps = [self.highest, self.limit].map(|t| lang::english(|| fmt::temp(t)));
        let mut detail = format!("Highest: {}\nLimit: {}", temps[0], temps[1]);
        if !self.app.is_empty() {
            detail += &format!("\nApp: {}", self.app);
        }
        Event {
            t,
            until,
            kind,
            who: Who::Nobody,
            key: match sensor {
                PROCESSOR => "cpu".into(),
                (DEV_GPU, id) => format!("gpu {id}"),
                (_, id) => format!("disk {id}"),
            },
            subject: self.name.clone(),
            detail,
            n,
        }
    }
}

/// The name of the disk with the most active time.
fn busiest_disk(shared: &Shared, dev: &[u8]) -> Option<String> {
    let devices = pack::decode(dev).ok()?.1;
    let live = lock(&shared.live);
    // A GPU has values of its own in the same places.
    let disks = devices.iter().filter_map(|e| {
        let mine = |d: &&DeviceInfo| d.id == e.id && d.kind == DEV_DISK;
        let disk = live.details.devices.iter().find(mine)?;
        Some((e.v[D_DISK_ACT], disk))
    });
    disks.max_by_key(|d| d.0).map(|d| clean(&d.1.name, 128))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::store::{page, Filter};
    use crate::events::{on_db, test_writer};
    use crate::recorder::WriterMsg;

    /// Pushes `v` once a second from `from` to `to`, and gives the last answer.
    fn run(h: &mut Held, from: i64, to: i64, v: u64) -> Step {
        (from..=to).fold(Step::Idle, |_, t| h.push(t, Some(v)))
    }

    #[test]
    fn held() {
        let mut h = Held::new(90, 85, 30);
        assert_eq!(run(&mut h, 0, 29, 95), Step::Idle);
        assert_eq!(h.push(30, Some(95)), Step::Began(0));
        // Between off and on it goes on; flapping does not end it.
        assert_eq!(h.push(31, Some(86)), Step::Going);
        assert_eq!(run(&mut h, 32, 41, 80), Step::Going);
        assert_eq!(h.push(42, Some(80)), Step::Ended(0, 31));
        assert!(h.cooled);
        // One second below starts the 30 s again.
        assert_eq!(run(&mut h, 43, 60, 95), Step::Idle);
        h.push(61, Some(89));
        assert_eq!(run(&mut h, 62, 91, 95), Step::Idle);
        assert_eq!(h.push(92, Some(95)), Step::Began(62));
        assert_eq!(h.push(100, Some(95)), Step::Ended(62, 92), "a gap");
        assert!(!h.cooled);
        assert_eq!(run(&mut h, 101, 130, 95), Step::Began(100));
        assert_eq!(h.push(131, None), Step::Ended(100, 130));
    }

    fn sys(cpu: u64, temp: Option<u64>) -> SysVals {
        let mut s = SysVals::default();
        s.v[S_CPU] = Some(cpu);
        s.v[S_CPU_TEMP] = temp;
        s
    }

    #[test]
    fn a_slowdown_and_a_temperature_are_recorded() {
        let (shared, dir, thread) = test_writer("slow");
        let mut slow = Slow::default();
        let mut app = Entry {
            id: 7,
            ..Entry::default()
        };
        app.v[A_CPU] = 5000;
        // No limit set: hot says nothing.
        for t in 0..200 {
            slow.tick(&shared, t, &sys(100, Some(990)), &[], &[app]);
        }
        lock(&shared.settings).insert("temp_max_cpu".into(), "90".into());
        for t in 200..=260 {
            slow.tick(&shared, t, &sys(10_000, Some(871)), &[], &[app]);
        }
        // 2 °C below the limit goes on; below 85 °C for 60 s it is over.
        for t in 261..=330 {
            slow.tick(&shared, t, &sys(10_000, Some(880)), &[], &[app]);
        }
        for t in 331..=391 {
            slow.tick(&shared, t, &sys(100, Some(800)), &[], &[app]);
        }
        let all = on_db(&shared, |c| page(c, &Filter::default(), None, 20).unwrap()).unwrap();
        let mut got: Vec<_> = all
            .iter()
            .map(|s| (s.ev.kind as u8, s.ev.t, s.ev.until, s.ev.n))
            .collect();
        got.sort_unstable();
        let want = [
            (Kind::TempHigh as u8, 200, 330, 1),
            (Kind::TempOk as u8, 391, 391, 1),
            (Kind::Slow as u8, 200, 330, 1),
        ];
        assert_eq!(got, want);
        let slowdown = all.iter().find(|s| s.ev.kind == Kind::Slow).unwrap();
        assert!(slowdown.ev.detail.contains("Most: Unknown app (50%)"));
        assert_eq!(lock(&shared.notices).len(), 1);
        shared.writer.get().unwrap().send(WriterMsg::Stop).unwrap();
        thread.join().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn what_is_stored_is_the_same_in_every_language() {
        let shared = Shared::new(None);
        for mut m in Slow::default().measures {
            (m.total, m.highest, m.sum, m.n) = (100, 9876, 9500, 1);
            m.used = HashMap::from([(1, 60), (2, 30)]);
            let lines = crate::events::stored_lines(|| m.detail(&shared));
            assert_eq!(lines.lines().count(), 5, "{lines}");
        }
        for app in ["", "Unknown app", "Memory"] {
            let heat = Heat {
                held: Held::new(900, 850, 60),
                limit: 900,
                name: "Processor".into(),
                highest: 912,
                app: app.into(),
                told: 0,
                notified: None,
            };
            let lines = || heat.event(PROCESSOR, Kind::TempHigh, 1, 2, 1).detail;
            assert!(crate::events::stored_lines(lines).starts_with("Highest: 91"));
        }
    }

    #[test]
    #[ignore = "timing"]
    fn tick_speed() {
        let shared = Shared::new(None);
        let mut slow = Slow::default();
        let begun = std::time::Instant::now();
        for t in 0..100_000 {
            slow.tick(&shared, t, &sys(100, None), &[], &[]);
        }
        let each = begun.elapsed() / 100_000;
        println!("{each:?}");
        assert!(each < std::time::Duration::from_micros(2));
    }

    #[test]
    fn a_device_is_named() {
        let shared = Shared::new(None);
        lock(&shared.live).details.devices.push(DeviceInfo {
            id: 3,
            kind: DEV_DISK,
            key: "k".into(),
            name: "Disk 0".into(),
        });
        let mut e = Entry {
            id: 3,
            mask: 1 << D_DISK_ACT,
            ..Entry::default()
        };
        e.v[D_DISK_ACT] = 9900;
        let dev = pack::encode(&[e], true);
        assert_eq!(busiest_disk(&shared, &dev).as_deref(), Some("Disk 0"));
    }
}
