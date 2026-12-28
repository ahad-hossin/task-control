//! Temperatures and watts: the sensor thread. P4.
//!
//! The thread keeps running totals of energy, and `Sensors::take` works out what came to them since
//! the last time. So a reading that comes too late for its second is in the next one, not lost.

pub mod driver;
pub mod meters;
pub mod pawnio;
pub mod split;
pub mod temps;

use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::Win32::System::SystemInformation::{GetSystemFirmwareTable, RSMB};

use crate::model::{Row, S_E_CPU, S_E_EST, S_E_GPU};
use crate::recorder::{lock, Reply, Shared, WriterMsg, DEV_DISK, DEV_GPU};
use crate::sample::{go_first, gpu::Gpus};
use pawnio::{Pawn, State};
use split::Idle;

/// A source that failed is tried again after this long, and new devices are looked for as often.
const MINUTE: Duration = Duration::from_secs(60);
/// A source is switched off after this many failures in a row.
const MAX_FAILS: u32 = 3;
/// A temperature is shown for this long after it was read.
const TEMP_FRESH: Duration = Duration::from_secs(3);
/// The time between two readings of a graphics card.
const PART: Duration = Duration::from_millis(1000 / meters::SAMPLES as u64);
/// A reading is made this long before the request it is for, which comes a second after the last.
/// So it is there in time without the sampler having to wait, and still is of the same second.
const LEAD: Duration = Duration::from_millis(20);
/// Energy that covers more than this would put it all into one row.
const ENERGY_SPAN: Duration = Duration::from_millis(2500);

/// One reading of everything. `None` is unknown.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Out {
    /// 0.1 °C.
    pub cpu_temp: Option<u32>,
    /// Kind and key of the device as in `recorder::DeviceInfo`, and 0.1 °C.
    pub temps: Vec<(u8, String, u32)>,
    /// 0.1 J in the last second.
    pub e_cpu: Option<u64>,
    pub e_gpu: Option<u64>,
    /// 0.1 % of the power limit of the GPU.
    pub gpu_pct: Option<u32>,
    /// Watts of CPU and GPU when idle, 0.1 W.
    pub idle: (u32, u32),
    /// Settings and parts for the estimates.
    pub set: split::Set,
}

impl Out {
    /// Temperature of one device, 0.1 °C.
    pub fn temp(&self, kind: u8, key: &str) -> Option<u32> {
        let mine = |t: &&(u8, String, u32)| t.0 == kind && t.1 == key;
        self.temps.iter().find(mine).map(|t| t.2)
    }
}

/// A running total of energy in 0.1 J, and when it was read.
type Total = (Instant, u64);

/// What the thread knows. It is replaced piece by piece and never taken away.
#[derive(Default)]
struct Found {
    cpu: Option<Total>,
    gpu: Option<Total>,
    /// When `out` was filled in. Its energies stay empty.
    at: Option<Instant>,
    out: Out,
    /// Watts of CPU and GPU when idle, 0.1 W, once they are known.
    idle: [Option<u32>; 2],
}

#[derive(Default)]
struct Desk {
    /// Number of the newest request.
    seq: u64,
    stop: bool,
    found: Found,
}

#[derive(Default)]
struct Link {
    desk: Mutex<Desk>,
    wake: Condvar,
}

/// The sampler's side of the thread. Nothing here waits, but for `stop`.
pub struct Sensors {
    link: Arc<Link>,
    thread: Option<JoinHandle<()>>,
    done: Receiver<()>,
    /// The totals at the last `take`.
    cpu: Option<Total>,
    gpu: Option<Total>,
}

/// Starts the sensor thread, which works only when it is asked to.
pub fn start(shared: &Arc<Shared>) -> Sensors {
    let link = Arc::new(Link::default());
    let (tx, done) = channel();
    let (theirs, shared) = (link.clone(), shared.clone());
    let run = move || sensor_thread(&theirs, &shared, tx);
    let thread = std::thread::Builder::new()
        .name("sensors".into())
        .spawn(run);
    Sensors {
        link,
        thread: thread.ok(),
        done,
        cpu: None,
        gpu: None,
    }
}

/// Energy of one second in 0.1 J, from the total now and the one before. `None`: not known.
fn per_second(last: &mut Option<Total>, now: Option<Total>) -> Option<u64> {
    let now = now?;
    let then = last.replace(now)?;
    let covers = now.0.saturating_duration_since(then.0);
    if covers.is_zero() || covers > ENERGY_SPAN {
        return None;
    }
    // A driver that starts again counts from zero.
    let used = now.1.checked_sub(then.1)?;
    // Not divided by the exact time: a second that is a little long is followed by a short one,
    // and this way they add up to what the meter says. After a missed second one of the two is
    // unknown and this row gets its half.
    let seconds = if covers < Duration::from_millis(1500) {
        1
    } else {
        2
    };
    Some(used / seconds)
}

impl Sensors {
    /// Asks for the next reading, once a second.
    pub fn request(&mut self) {
        lock(&self.link.desk).seq += 1;
        self.link.wake.notify_all();
    }

    /// The newest reading that has not been taken. `None` is unknown.
    pub fn take(&mut self) -> Option<Out> {
        let desk = lock(&self.link.desk);
        let found = &desk.found;
        let e_cpu = per_second(&mut self.cpu, found.cpu);
        let e_gpu = per_second(&mut self.gpu, found.gpu);
        let fresh = found.at.is_some_and(|at| at.elapsed() < TEMP_FRESH);
        if !fresh && e_cpu.is_none() && e_gpu.is_none() {
            return None;
        }
        // Until a minute has shown what idle is, all of it counts as idle: too little goes to the
        // apps then, never too much.
        let idle = |i: usize, e: Option<u64>| found.idle[i].unwrap_or(e.unwrap_or(0) as u32);
        let known = |t: &Out| if fresh { t.clone() } else { Out::default() };
        Some(Out {
            e_cpu,
            e_gpu,
            idle: (idle(0, e_cpu), idle(1, e_gpu)),
            set: found.out.set.clone(),
            ..known(&found.out)
        })
    }

    /// Ends the thread and waits for it, at most 500 ms.
    pub fn stop(mut self) {
        lock(&self.link.desk).stop = true;
        self.link.wake.notify_all();
        // One stuck in a driver is left behind: it holds nothing that must be saved.
        if self.done.recv_timeout(Duration::from_millis(500)).is_ok() {
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }
}

/// Something to read that can fail or be missing.
struct Source<T> {
    open: Option<T>,
    fails: u32,
    /// Not opened before this.
    retry: Option<Instant>,
}

impl<T> Source<T> {
    const fn new() -> Source<T> {
        Source {
            open: None,
            fails: 0,
            retry: None,
        }
    }

    /// Reads it, after opening it if it is not. Switched off for a minute when it cannot be
    /// opened, and after three failures in a row.
    fn read<R>(
        &mut self,
        now: Instant,
        open: impl FnOnce() -> Option<T>,
        read: impl FnOnce(&mut T) -> Option<R>,
    ) -> Option<R> {
        if self.open.is_none() {
            if self.retry.is_some_and(|r| now < r) {
                return None;
            }
            (self.open, self.fails) = (open(), 0);
            self.retry = Some(now + MINUTE);
        }
        let got = read(self.open.as_mut()?);
        self.fails = if got.is_some() { 0 } else { self.fails + 1 };
        if self.fails >= MAX_FAILS {
            self.open = None;
            self.retry = Some(now + MINUTE);
        }
        got
    }
}

/// Averages of whole minutes, from a running total.
#[derive(Default)]
struct Minutes(Option<Total>);

impl Minutes {
    /// 0.1 W, when a minute is over. A minute with a gap, as after a sleep, does not count.
    fn add(&mut self, now: Option<Total>) -> Option<u32> {
        let now = now?;
        let from = *self.0.get_or_insert(now);
        let time = now.0.saturating_duration_since(from.0);
        if time < MINUTE {
            return None;
        }
        self.0 = Some(now);
        if time > MINUTE + Duration::from_secs(5) {
            return None;
        }
        let used = now.1.checked_sub(from.1)?;
        Some((used as f64 / time.as_secs_f64()).round() as u32)
    }
}

/// The watts when idle of CPU and GPU, kept in the setting `idle_watts`.
#[derive(Default)]
struct Idles {
    idle: [Idle; 2],
    minutes: [Minutes; 2],
    /// Brings what is stored, once the history file is open.
    stored: Option<Receiver<Option<String>>>,
    /// The file is open and what it knew is in `idle`, so it may be written.
    keep: bool,
}

impl Idles {
    fn start(shared: &Shared) -> Idles {
        let (tx, rx) = channel();
        shared.write_db(Box::new(move |db| {
            let _ = tx.send(db.get_setting("idle_watts")?);
            Ok(Reply::Done)
        }));
        Idles {
            stored: Some(rx),
            ..Idles::default()
        }
    }

    /// The text to store, if it is another than before.
    fn add(&mut self, now: i64, totals: [Option<Total>; 2]) -> Option<String> {
        let mut changed = false;
        match self.stored.as_ref().map(Receiver::try_recv) {
            Some(Ok(text)) => {
                let text = text.unwrap_or_default();
                for (mine, old) in self.idle.iter_mut().zip(text.split('|')) {
                    let new = std::mem::replace(mine, Idle::load(old));
                    if let Some(w) = new.watts() {
                        mine.push(now, w);
                        changed = true;
                    }
                }
                (self.stored, self.keep) = (None, true);
            }
            Some(Err(TryRecvError::Disconnected)) => self.stored = None,
            _ => {}
        }
        for (i, total) in totals.into_iter().enumerate() {
            if let Some(avg) = self.minutes[i].add(total) {
                let before = self.idle[i].clone();
                self.idle[i].push(now, avg);
                changed |= self.idle[i] != before;
            }
        }
        let text = || self.idle.each_ref().map(Idle::save).join("|");
        (changed && self.keep).then(text)
    }
}

/// Memory modules in the firmware's table (type 17), without the empty places. `None`: not there.
fn modules(table: &[u8]) -> Option<u32> {
    // A header of 8 bytes, then entries: type, length, two bytes number, fields, and texts that
    // end with two zeros.
    let (mut at, mut n) = (8, 0);
    while let Some(&[kind, len]) = table.get(at..at + 2) {
        let fields = table.get(at..at + usize::from(len).max(4))?;
        if kind == 17 {
            let size = [*fields.get(12)?, *fields.get(13)?];
            n += u32::from(size != [0, 0]);
        }
        let texts = &table[at + fields.len()..];
        at += fields.len() + texts.windows(2).position(|w| w == [0, 0])? + 2;
    }
    (n > 0).then_some(n)
}

fn firmware() -> Vec<u8> {
    // SAFETY: plain calls; the buffer is passed with its length.
    unsafe {
        let mut buf = vec![0; GetSystemFirmwareTable(RSMB, 0, None) as usize];
        let len = GetSystemFirmwareTable(RSMB, 0, Some(&mut buf)) as usize;
        buf.truncate(len);
        buf
    }
}

fn setting(shared: &Shared, key: &str) -> Option<String> {
    lock(&shared.settings).get(key).cloned()
}

fn store(shared: &Shared, key: &str, value: String) {
    if let Some(w) = shared.writer.get() {
        let _ = w.send(WriterMsg::Setting(key.into(), value));
    }
}

/// Of the power supply, percent.
fn efficiency(shared: &Shared) -> u32 {
    let set = setting(shared, "psu_efficiency").and_then(|s| s.trim().parse().ok());
    set.filter(|e| (50..=100).contains(e)).unwrap_or(90)
}

/// Watts of motherboard and fans, and since when that is the estimate. The setting `board_watts`
/// is both numbers.
fn board(shared: &Shared) -> (u32, i64) {
    let read = |s: String| {
        let (watts, since) = s.split_once(' ')?;
        Some((watts.parse().ok()?, since.parse().ok()?))
    };
    let set = setting(shared, "board_watts").and_then(read);
    set.unwrap_or((25, 0))
}

fn unix_now() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |d| d.as_secs() as i64)
}

/// Everything the thread reads from.
struct Work {
    shared: Arc<Shared>,
    cpu: Source<meters::Cpu>,
    nvidia: Source<meters::Nvidia>,
    pawn: Source<Pawn>,
    gpus: Gpus,
    disks: temps::Disks,
    /// When new devices were looked for.
    looked: Option<Instant>,
    idles: Idles,
    ram: u32,
}

impl Work {
    fn new(shared: Arc<Shared>) -> Work {
        Work {
            cpu: Source::new(),
            nvidia: Source::new(),
            pawn: Source::new(),
            gpus: Gpus::default(),
            disks: temps::Disks::default(),
            looked: None,
            idles: Idles::start(&shared),
            ram: modules(&firmware()).unwrap_or(2),
            shared,
        }
    }

    /// One more reading of the graphics cards between two requests. What it finds is in the total
    /// that the next request gives.
    fn sample(&mut self) {
        if let Some(n) = &mut self.nvidia.open {
            n.add(Instant::now(), &self.gpus.perf());
        }
    }

    /// One reading of everything. The energies come first and are handed over at once: they are
    /// wanted in this second, and a slow disk must not hold them up.
    fn read(&mut self, link: &Link) {
        let now = Instant::now();
        let look = self.looked.is_none_or(|l| now - l >= MINUTE);
        if look {
            self.looked = Some(now);
            self.gpus.refresh();
        }
        let total = |e: Option<u64>| Some((Instant::now(), e?));
        let perf = self.gpus.perf();
        let gpu = total(
            self.nvidia
                .read(now, meters::Nvidia::open, |n| n.add(now, &perf)),
        );
        let cpu = total(self.cpu.read(now, meters::Cpu::open, meters::Cpu::read));
        let text = self.idles.add(unix_now(), [cpu, gpu]);
        {
            let found = &mut lock(&link.desk).found;
            (found.cpu, found.gpu) = (cpu, gpu);
            found.idle = self.idles.idle.each_ref().map(Idle::watts);
        }
        if let Some(text) = text {
            store(&self.shared, "idle_watts", text);
        }

        if look {
            self.disks.refresh();
        }
        let disks = self.disks.read().into_iter();
        let gpus = perf
            .iter()
            .filter_map(|p| Some((DEV_GPU, p.0.clone(), p.1?)));
        let out = Out {
            cpu_temp: self.cpu_temp(now),
            temps: gpus.chain(disks.map(|d| (DEV_DISK, d.0, d.1))).collect(),
            gpu_pct: perf.iter().filter_map(|p| p.2).max(),
            set: self.set(),
            ..Out::default()
        };
        let found = &mut lock(&link.desk).found;
        (found.out, found.at) = (out, Some(Instant::now()));
    }

    fn cpu_temp(&mut self, now: Instant) -> Option<u32> {
        let tell = |state| *lock(&self.shared.cpu_temp) = state;
        if setting(&self.shared, "cpu_temp").as_deref() != Some("1") {
            self.pawn.retry = None;
            if self.pawn.open.take().is_some() {
                tell(State::Off);
            }
            return None;
        }
        if *lock(&self.shared.cpu_temp) == State::Working {
            self.pawn.retry = None; // the user has just switched it on
        }
        let was_open = self.pawn.open.is_some();
        let open = || match Pawn::open() {
            Ok(p) => Some(p),
            Err(why) => {
                tell(why);
                None
            }
        };
        let temp = self.pawn.read(now, open, Pawn::cpu_temp);
        if temp.is_some() {
            if !matches!(*lock(&self.shared.cpu_temp), State::Ready { .. }) {
                tell(driver::ready());
            }
        } else if was_open && self.pawn.open.is_none() {
            tell(State::NoAnswer(
                t!("The driver gives no temperature").into(),
            ));
        }
        temp
    }

    fn set(&self) -> split::Set {
        let live = lock(&self.shared.live);
        let devices = live.details.devices.iter();
        let id = |key: &str| {
            let mut mine = devices.clone().filter(|d| d.kind == DEV_DISK);
            mine.find(|d| d.key == key).map(|d| d.id)
        };
        let parts = self.disks.parts().into_iter();
        let disks = parts.filter_map(|(key, part)| Some((id(&key)?, part)));
        let asleep = self.disks.asleep();
        split::Set {
            ram: self.ram,
            disks: disks.collect(),
            asleep: asleep.iter().filter_map(|key| id(key)).collect(),
            board_w: board(&self.shared).0,
            efficiency: efficiency(&self.shared),
        }
    }
}

fn sensor_thread(link: &Link, shared: &Arc<Shared>, done: Sender<()>) {
    // As the sampler: when other programs use up every processor, the watts are wanted most.
    go_first();
    let mut work = Work::new(shared.clone());
    let (mut seq, mut read) = (0u64, None::<Instant>);
    // The parts of the second after a request that are still to come, and when the next is due.
    let (mut parts, mut next) = (0u32, Instant::now());
    let mut _rounds = 0u64;
    loop {
        let asked = {
            let mut desk = lock(&link.desk);
            loop {
                if desk.stop {
                    break None;
                }
                if desk.seq != seq {
                    seq = desk.seq;
                    break Some(true);
                }
                let left = next.saturating_duration_since(Instant::now());
                desk = if parts == 0 {
                    link.wake.wait(desk).unwrap_or_else(|e| e.into_inner())
                } else if left.is_zero() {
                    break Some(false);
                } else {
                    let wait = link.wake.wait_timeout(desk, left);
                    wait.unwrap_or_else(|e| e.into_inner()).0
                };
            }
        };
        let now = Instant::now();
        let due = match asked {
            None => break,
            Some(true) => {
                (parts, next) = (meters::SAMPLES, now + PART - LEAD);
                // The first request, or one that comes before the reading made for it.
                read.is_none_or(|r| now - r > Duration::from_millis(500))
            }
            Some(false) => {
                (parts, next) = (parts - 1, next + PART);
                parts == 0
            }
        };
        if due {
            work.read(link);
            read = Some(now);
            _rounds += 1;
        } else if asked == Some(false) {
            work.sample();
        }
    }
    drop(work);
    #[cfg(test)]
    shared.hooks.report("sensors", _rounds);
    let _ = done.send(());
}

/// How long to wait for the thread to let the driver go or take it up.
const DRIVER_WAIT: Duration = Duration::from_secs(5);

/// The switch in Settings. Blocks, so run it through `Shared::work`. Installs the driver if there
/// is none, so ask the user first; switching off removes it again if it is ours. `Shared::cpu_temp`
/// says how it went.
pub fn set_cpu_temp(shared: &Arc<Shared>, on: bool) -> Result<(), String> {
    let tell = |state| *lock(&shared.cpu_temp) = state;
    if !on {
        store(shared, "cpu_temp", "0".into());
        tell(State::Off);
        let until = Instant::now() + DRIVER_WAIT;
        loop {
            match driver::remove() {
                // It may still be the sensor thread that has it open.
                Ok(driver::Removal::InUse) if Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(250));
                }
                Ok(_) => return Ok(()),
                Err(why) => return Err(why),
            }
        }
    }
    tell(State::Working);
    let refused = |state: State| {
        let why = words(&state);
        tell(state);
        Err(why)
    };
    match Pawn::open() {
        Ok(_) => {}
        Err(State::NotInstalled) => {
            if let Err(why) = driver::install() {
                tell(State::NotInstalled);
                return Err(why);
            }
        }
        Err(state) => return refused(state),
    }
    store(shared, "cpu_temp", "1".into());
    let until = Instant::now() + DRIVER_WAIT;
    while Instant::now() < until && !shared.wait_stop(Duration::from_millis(50)) {
        let state = lock(&shared.cpu_temp).clone();
        match state {
            State::Working => {}
            State::Ready { .. } => return Ok(()),
            _ => return Err(words(&state)),
        }
    }
    Ok(())
}

fn words(state: &State) -> String {
    match state {
        State::NoAnswer(why) => why.clone(),
        State::Unsupported => t!("This processor is not supported").into(),
        State::NotInstalled => t!("The driver is not installed").into(),
        _ => t!("CPU temperature is off").into(),
    }
}

/// Average watts without motherboard and fans over the last minute of `ring`, in mW, from the rows
/// after `since`, in which these counted as `board_w`. `None`: fewer than 30 s are known.
///
/// Where the watts of the graphics card are not known at all, they end up in the estimate for the
/// board, as everything does that is not in the sum.
fn without_board<'a>(
    ring: impl DoubleEndedIterator<Item = &'a Row> + Clone,
    since: i64,
    board_w: u32,
) -> Option<u64> {
    let last = ring.clone().next_back()?.t;
    let rows = ring.filter(|r| r.t > last - 60 && r.t > since);
    let gpu = rows.clone().any(|r| r.sys.v[S_E_GPU].is_some());
    let known = rows.filter_map(|r| {
        let v = &r.sys.v;
        let gpu = if gpu { v[S_E_GPU]? } else { 0 };
        Some(v[S_E_CPU]? + v[S_E_EST]? + gpu)
    });
    let (n, dj) = known.fold((0, 0), |(n, sum), e| (n + 1, sum + e));
    (n >= 30).then(|| (dj * 100 / n).saturating_sub(u64::from(board_w) * 1000))
}

/// Works out and stores the watts of motherboard and fans from a wall meter reading. `None`: there
/// is no reading any more. Stores the reading too, as `wall_watts`.
pub fn calibrate(shared: &Arc<Shared>, wall_w: Option<u32>) -> Result<u32, String> {
    let watts = match wall_w {
        None => 25,
        Some(wall @ 1..=5000) => {
            let (board_w, since) = board(shared);
            let live = lock(&shared.live);
            // A new estimate reaches the rows within a few seconds.
            let rest = without_board(live.ring.iter(), since + 3, board_w);
            drop(live);
            let rest = rest.ok_or(t!("Not enough readings yet. Try again in a minute."))?;
            split::board_from_wall(wall, efficiency(shared), rest)
        }
        Some(_) => return Err(t!("Enter a reading from 1 to 5000 watts.").into()),
    };
    store(shared, "board_watts", format!("{watts} {}", unix_now()));
    store(
        shared,
        "wall_watts",
        wall_w.map_or(String::new(), |w| w.to_string()),
    );
    Ok(watts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::SysVals;
    use crate::recorder::in_child;

    fn at(ms: u64) -> Instant {
        static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        *START.get_or_init(Instant::now) + Duration::from_millis(ms)
    }

    #[test]
    fn energy_per_second() {
        let mut last = None;
        let mut next = |ms, total: u64| per_second(&mut last, Some((at(ms), total)));
        assert_eq!(next(0, 1000), None, "a baseline");
        assert_eq!(next(1000, 1900), Some(900));
        // Seconds that are not exact add up to what the meter says.
        assert_eq!(next(2100, 2900), Some(1000));
        assert_eq!(next(3000, 3700), Some(800));
        assert_eq!(next(3000, 3700), None, "nothing new");
        // The second before was missed: its half is not known, and this row has its own.
        assert_eq!(next(5000, 5700), Some(1000));
        assert_eq!(next(7600, 9000), None, "more than 2.5 s");
        assert_eq!(next(8600, 9900), Some(900));
        // The driver has started again.
        assert_eq!(next(9600, 100), None);
        assert_eq!(next(10_600, 1000), Some(900));
        assert_eq!(per_second(&mut last, None), None);
        assert_eq!(per_second(&mut last, Some((at(12_600), 3000))), Some(1000));
    }

    #[test]
    fn a_source_is_switched_off_after_three_failures() {
        let mut s: Source<u32> = Source::new();
        let opened = std::cell::Cell::new(0);
        let mut read = |ms, ok: bool| {
            let open = || {
                opened.set(opened.get() + 1);
                Some(7)
            };
            s.read(at(ms), open, |v| ok.then_some(*v))
        };
        assert_eq!(read(0, true), Some(7));
        assert_eq!([read(1000, false), read(2000, false)], [None; 2]);
        assert_eq!(read(3000, true), Some(7));
        for ms in [4000, 5000, 6000] {
            assert_eq!(read(ms, false), None);
        }
        // Off now, for a minute.
        assert_eq!(read(7000, true), None);
        assert_eq!(read(65_900, true), None);
        assert_eq!(opened.get(), 1);
        assert_eq!(read(66_000, true), Some(7));
        assert_eq!(opened.get(), 2);

        // One that is not there is looked for once a minute.
        let mut none: Source<u32> = Source::new();
        let tries = (0..180).filter(|&s| {
            let mut tried = false;
            none.read(
                at(s * 1000),
                || {
                    tried = true;
                    None
                },
                |v| Some(*v),
            );
            tried
        });
        assert_eq!(tries.count(), 3);
    }

    #[test]
    fn averages_of_minutes() {
        let mut m = Minutes::default();
        // 90 W.
        let mut add = |ms, total: Option<u64>| m.add(total.map(|t| (at(ms), t)));
        for s in 0..60 {
            assert_eq!(add(s * 1000, Some(s * 900)), None);
        }
        assert_eq!(add(60_000, Some(54_000)), Some(900));
        assert_eq!(add(61_000, None), None);
        assert_eq!(add(120_500, Some(114_500)), Some(1000));
        // Asleep in between, or the counter began again.
        assert_eq!(add(400_000, Some(115_000)), None);
        assert_eq!(add(460_000, Some(5)), None);
        assert_eq!(add(520_000, Some(60_005)), Some(1000));
    }

    /// Idle watts of the last run count, but are not overwritten before they are known.
    #[test]
    fn idle_watts_are_kept() {
        let minute = |i: &mut Idles, n: u64, watts: u64| {
            i.add(
                1_798_295_400,
                [Some((at(n * 60_000), n * 600 * watts)), None],
            )
        };
        let (tx, rx) = channel();
        let mut i = Idles {
            stored: Some(rx),
            ..Idles::default()
        };
        minute(&mut i, 0, 80);
        assert_eq!(minute(&mut i, 1, 80), None, "the file is not open yet");
        assert_eq!(i.idle[0].watts(), Some(800));
        let week = 1_798_295_400 / (7 * 86_400);
        tx.send(Some(format!("{week}:500:|{week}:200:300")))
            .unwrap();
        let text = minute(&mut i, 2, 80).unwrap();
        assert_eq!(text, format!("{week}:500:|{week}:200:300"));
        assert_eq!(minute(&mut i, 3, 80), None, "nothing new");
        i.minutes[0] = Minutes::default();
        minute(&mut i, 4, 0);
        let text = i.add(1_798_295_400, [Some((at(300_000), 24_000)), None]);
        assert_eq!(text.unwrap(), format!("{week}:400:|{week}:200:300"));

        // Without a file nothing is stored.
        let (tx, rx) = channel();
        i.stored = Some(rx);
        i.keep = false;
        drop(tx);
        assert_eq!(i.add(0, [None; 2]), None);
        assert!(i.stored.is_none());
    }

    #[test]
    fn memory_modules() {
        let entry = |kind: u8, size: u16, texts: &[u8]| {
            let mut e = vec![kind, 20, 0, 0];
            e.resize(20, 0);
            e[12..14].copy_from_slice(&size.to_le_bytes());
            e.extend(texts);
            e
        };
        let mut table = vec![0; 8];
        table.extend(entry(4, 9, b"CPU\0AM5\0\0"));
        for (size, texts) in [
            (16_384, &b"DIMM 0\0\0"[..]),
            (0, b"\0\0"),
            (0x7fff, b"\0\0"),
        ] {
            table.extend(entry(17, size, texts));
        }
        table.extend([127, 4, 0, 0, 0, 0]);
        assert_eq!(modules(&table), Some(2));
        assert_eq!(modules(&table[..40]), None);
        assert_eq!(modules(&[]), None);
        // Whatever the bytes are, it ends.
        for i in 8..table.len() {
            table[i] = 0;
            modules(&table);
        }
        let real = modules(&firmware());
        println!("memory modules here: {real:?}");
    }

    #[test]
    fn board_and_fans_from_the_wall() {
        let row = |t, gpu| {
            let mut sys = SysVals::default();
            sys.v[S_E_CPU] = Some(800);
            (sys.v[S_E_GPU], sys.v[S_E_EST]) = (gpu, Some(400));
            Row {
                t,
                sys,
                ..Row::default()
            }
        };
        let rows: Vec<Row> = (0..100).map(|t| row(t, Some(300))).collect();
        // 80 + 30 + 40 W, of which 25 W were the board.
        assert_eq!(without_board(rows.iter(), 0, 25), Some(125_000));
        assert_eq!(split::board_from_wall(200, 90, 125_000), 55);
        // After a change only the rows since then count.
        assert_eq!(without_board(rows.iter(), 69, 25), Some(125_000));
        assert_eq!(without_board(rows.iter(), 70, 25), None, "29 s");
        assert_eq!(without_board([].iter(), 0, 25), None);
        // Seconds without the card are left out, unless it is never known.
        let some: Vec<Row> = (0..60)
            .map(|t| row(t, (t % 2 == 0).then_some(300)))
            .collect();
        assert_eq!(without_board(some.iter(), -1, 25), Some(125_000));
        let none: Vec<Row> = (0..60).map(|t| row(t, None)).collect();
        assert_eq!(without_board(none.iter(), -1, 25), Some(95_000));

        let shared = Shared::new(None);
        lock(&shared.live).ring.extend(rows);
        let (tx, msgs) = channel();
        let _ = shared.writer.set(tx);
        assert_eq!(calibrate(&shared, Some(200)), Ok(55));
        for msg in msgs.try_iter() {
            if let WriterMsg::Setting(key, value) = msg {
                lock(&shared.settings).insert(key, value);
            }
        }
        assert_eq!(setting(&shared, "wall_watts").unwrap(), "200");
        assert_eq!(board(&shared).0, 55);
        assert!((unix_now() - board(&shared).1).abs() < 5);
        // The rows still have the old estimate in them.
        assert!(calibrate(&shared, Some(200))
            .unwrap_err()
            .contains("Try again"));
        assert!(calibrate(&shared, Some(0)).is_err());
        assert_eq!(calibrate(&shared, None), Ok(25));
        lock(&shared.settings).insert("board_watts".into(), "x".into());
        assert_eq!(board(&shared), (25, 0));
        for (text, percent) in [("80", 80), ("0", 90), ("", 90), ("101", 90)] {
            lock(&shared.settings).insert("psu_efficiency".into(), text.into());
            assert_eq!(efficiency(&shared), percent);
        }
    }

    /// What the thread found reaches the sampler, and not for longer than it is true.
    #[test]
    fn take_without_a_thread() {
        let (_, done) = channel();
        let mut s = Sensors {
            link: Arc::default(),
            thread: None,
            done,
            cpu: None,
            gpu: None,
        };
        let begun = Instant::now();
        assert_eq!(s.take(), None);
        let put = |s: &Sensors, ago: u64, cpu: u64| {
            let found = &mut lock(&s.link.desk).found;
            found.cpu = Some((begun + Duration::from_secs(cpu / 900), cpu));
            found.at = Instant::now().checked_sub(Duration::from_secs(ago));
            found.out.temps = vec![(DEV_GPU, "g".into(), 390)];
            found.out.set.efficiency = 90;
        };
        put(&s, 0, 900);
        let o = s.take().unwrap();
        assert_eq!((o.e_cpu, o.temp(DEV_GPU, "g")), (None, Some(390)));
        assert_eq!(o.temp(DEV_DISK, "g"), None);
        put(&s, 0, 1800);
        let o = s.take().unwrap();
        // No minute has shown yet what idle is.
        assert_eq!(
            (o.e_cpu, o.idle, o.set.efficiency),
            (Some(900), (900, 0), 90)
        );
        lock(&s.link.desk).found.idle = [Some(250), Some(100)];
        put(&s, 5, 2700);
        let o = s.take().unwrap();
        assert_eq!((o.e_cpu, o.idle), (Some(900), (250, 100)));
        assert_eq!(o.temps, [], "too old");
        assert_eq!(s.take(), None);
        s.stop();
    }

    /// The real thread on any machine: it answers, stops, and leaves no handle.
    #[test]
    fn thread_answers_and_stops() {
        in_child("sensors::tests::child_thread");
    }

    #[test]
    #[ignore = "run in a child process by thread_answers_and_stops"]
    fn child_thread() {
        let shared = Shared::new(None);
        let handles = || {
            use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
            let mut n = 0;
            unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut n) }.unwrap();
            n
        };
        let mut first = 0;
        for i in 0..5 {
            let mut s = start(&shared);
            let begun = Instant::now();
            let got = loop {
                s.request();
                std::thread::sleep(Duration::from_millis(20));
                if let Some(o) = s.take() {
                    break o;
                }
                assert!(begun.elapsed() < Duration::from_secs(5));
            };
            assert_eq!((got.cpu_temp, got.set.board_w), (None, 25));
            assert!(got.set.ram > 0);
            let begun = Instant::now();
            s.stop();
            assert!(begun.elapsed() < Duration::from_millis(400));
            if i == 1 {
                first = handles();
            }
        }
        println!("handles {first} -> {}", handles());
        assert!(handles() <= first + 3);
    }

    /// The whole thread for 20 s as the sampler drives it: prints every reading, and what it costs.
    #[test]
    #[ignore = "prints the sensors of this PC"]
    fn pc_sensors() {
        use windows::Win32::System::WindowsProgramming::QueryProcessCycleTime;
        let cycles = || {
            let mut n = 0;
            let me = unsafe { windows::Win32::System::Threading::GetCurrentProcess() };
            unsafe { QueryProcessCycleTime(me, &mut n) }.unwrap();
            n as f64
        };
        let shared = Shared::new(None);
        let mut disks = crate::sample::disk::Disks::default();
        disks.refresh();
        let mut s = start(&shared);
        let begun = Instant::now();
        let (mut from, mut known) = (0.0, 0);
        for i in 1..=20 {
            s.request();
            let asked = Instant::now();
            // The sampler asks for the result once the disks and graphics cards are read.
            std::thread::sleep(Duration::from_millis(5));
            let o = s.take();
            if i == 5 {
                from = cycles();
            }
            known += u32::from(o.as_ref().is_some_and(|o| o.e_cpu.is_some()));
            if let Some(o) = &o {
                // Without the serial numbers.
                let temps = o
                    .temps
                    .iter()
                    .map(|t| (t.1.split(['|', '&']).next().unwrap(), t.2));
                println!(
                    "{:?}: CPU {:?}, GPU {:?} in 0.1 J, {:?} in 0.1 % of its limit, {:?}",
                    asked - begun,
                    o.e_cpu,
                    o.e_gpu,
                    o.gpu_pct,
                    temps.collect::<Vec<_>>()
                );
            }
            std::thread::sleep((begun + Duration::from_secs(i)) - Instant::now());
        }
        let used = cycles() - from;
        s.stop();
        println!("{known} of 20 s with CPU watts");
        println!("{:.2} million cycles a second", used / 15.0 / 1e6);
        println!("thread time: {:?}", lock(&shared.hooks.cpu));
        assert!(known >= 17);
    }

    /// Real rows of the recorder: the watts are in them, in the same second, and add up.
    #[test]
    #[ignore = "records this PC for 12 s"]
    fn pc_rows_add_up() {
        use crate::model::{A_ENERGY, S_E_LOSS};
        use crate::sample::{spawn, Ctx, SamplerCmd};
        let shared = Shared::new(None);
        let (tx, rows) = channel();
        let _ = shared.writer.set(tx);
        let (cmd, cmds) = channel();
        let sampler = spawn(Ctx {
            shared: shared.clone(),
            cmds,
        });
        // Idle watts of an earlier run, so that the apps get something at once.
        let dir = crate::recorder::test_dir("rows");
        let mut db = crate::db::open(&dir).unwrap().0.unwrap();
        let week = unix_now() / (7 * 86_400);
        let idle = format!("{week}:600:|{week}:200:");
        db.set_setting("idle_watts", &idle).unwrap();
        let begun = Instant::now();
        let (mut n, mut known) = (0, 0);
        while begun.elapsed() < Duration::from_secs(12) {
            let Ok(msg) = rows.recv_timeout(Duration::from_secs(3)) else {
                break;
            };
            match msg {
                WriterMsg::Db(job, _) => drop(job(&mut db)),
                WriterMsg::Row(row) => {
                    let v = &row.sys.v;
                    let apps = crate::pack::decode(&row.apps).unwrap().1;
                    let apps: u64 = apps.iter().map(|e| e.v[A_ENERGY]).sum();
                    println!(
                        "CPU {:?}, GPU {:?}, estimate {:?}, loss {:?}, apps {apps}",
                        v[S_E_CPU], v[S_E_GPU], v[S_E_EST], v[S_E_LOSS]
                    );
                    assert!(apps <= v[S_E_CPU].unwrap_or(0) + v[S_E_GPU].unwrap_or(0));
                    n += 1;
                    known += u32::from(v[S_E_CPU].is_some() && v[S_E_LOSS].is_some());
                }
                _ => {}
            }
        }
        let _ = cmd.send(SamplerCmd::Stop);
        sampler.join().unwrap();
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
        println!("{known} of {n} rows with watts");
        assert!(n >= 9 && known + 2 >= n);
    }
}
