//! Which driver makes the PC stutter.
//!
//! When a device needs attention, Windows lets its driver run before everything else on that
//! processor. A driver that takes long there makes sound crackle and pictures hang. For half a
//! minute Windows reports each of these moments, and we add up how long each driver took.
//!
//! No driver is accused of what another one did: time in which it was interrupted itself does not
//! count, and what cannot be told apart is not given a name.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::core::{GUID, PCWSTR};
use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_NO_SYSTEM_RESOURCES};
use windows::Win32::System::Diagnostics::Etw::{
    EVENT_HEADER_FLAG_PROCESSOR_INDEX, EVENT_RECORD, EVENT_TRACE_FLAG, EVENT_TRACE_FLAG_DPC,
    EVENT_TRACE_FLAG_INTERRUPT,
};

use crate::etw::{self, session_guid, session_name, Source, Trace};
use crate::events::{self, Event, Kind, Who};
use crate::facts::{self, Facts, Sign};
use crate::lang;
use crate::recorder::{join_within, lock, Shared};
use crate::setup::plain;
use crate::system::services;
use crate::ui::fmt;

// The crate's function sits behind a feature that is not enabled, for this one call.
windows::core::link!("kernel32.dll" "system" fn QueryPerformanceFrequency(freq: *mut i64) -> i32);

/// How long a check takes, in seconds.
pub const SECS: u32 = 30;
/// From this time on in one go, in us, a driver is named. A picture at 144 Hz has 7 ms.
const LONG: u32 = 1000;
/// Drivers in the result.
const MOST: usize = 3;

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub enum State {
    #[default]
    Idle,
    Running {
        since: i64,
    },
    Done(Box<Found>),
    Failed(String),
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Driver {
    /// Empty: it could not be told which one it was.
    pub file: String,
    pub path: String,
    /// Only from a file with a valid signature.
    pub maker: String,
    pub longest_us: u32,
    /// Of all its turns, also the short ones.
    pub total_us: u64,
    /// How often it held a processor for 1 ms or longer.
    pub long: u32,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Found {
    pub t: i64,
    pub secs: u32,
    /// Those that held a processor for long, the longest first.
    pub drivers: Vec<Driver>,
    /// The longest turn of any driver.
    pub longest_us: u32,
    /// Events that Windows has dropped. Not zero: something may be missing.
    pub lost: u32,
}

// ----- Words -----

fn ms(us: u32) -> String {
    format!("{} ms", fmt::decimal(f64::from(us) / 1000.0, 1)) // lang: no
}

/// Parts of Windows through which the drivers of others work, by file name without its end.
const SHARED: [(&str, &str); 16] = [
    ("acpi", n!("This part of Windows handles power and temperature. The cause may be the BIOS of the PC.")),
    ("dxgkrnl", GRAPHICS),
    ("dxgmms2", GRAPHICS),
    ("hdaudbus", SOUND),
    ("portcls", SOUND),
    ("ndis", NETWORK),
    ("netio", NETWORK),
    ("tcpip", NETWORK),
    ("ntoskrnl", n!("This is Windows itself. The cause may be a driver it worked for.")),
    ("storport", n!("This part of Windows handles disks. The cause may be the driver of a disk or its controller.")),
    ("storahci", n!("This part of Windows handles disks. The cause may be a disk or its cable.")),
    ("stornvme", n!("This part of Windows handles disks. The cause may be a disk.")),
    ("usbhub3", USB),
    ("usbport", USB),
    ("usbxhci", USB),
    ("wdf01000", n!("Many drivers work through this part of Windows. The cause may be one of them.")),
];
const GRAPHICS: &str =
    n!("This part of Windows handles graphics. The cause may be the driver of the graphics card.");
const SOUND: &str =
    n!("This part of Windows handles sound. The cause may be the driver of a sound device.");
const NETWORK: &str = n!(
    "This part of Windows handles the network. The cause may be the driver of the network adapter."
);
const USB: &str =
    n!("This part of Windows handles USB. The cause may be a USB device or its driver.");

impl Driver {
    /// "nvlddmkm.sys (NVIDIA Corporation)"
    pub fn name(&self) -> String {
        match (self.file.is_empty(), self.maker.is_empty()) {
            (true, _) => t!("A driver that could not be named").into(),
            (_, true) => self.file.clone(),
            _ => format!("{} ({})", self.file, self.maker),
        }
    }

    pub fn words(&self) -> String {
        tn!(
            n = self.long,
            "{driver} held up a processor once, for {time}",
            "{driver} held up a processor {n} times, for up to {time}",
            driver = self.name(),
            time = ms(self.longest_us)
        )
    }

    /// The same for a list.
    fn line(&self) -> String {
        tn!(
            n = self.long,
            "{driver}: once, up to {time}",
            "{driver}: {n} times, up to {time}",
            driver = self.name(),
            time = ms(self.longest_us)
        )
    }

    /// What has to be known before this driver is taken for the cause. Empty: nothing.
    pub fn note(&self) -> &'static str {
        let stem = self.file.rsplit_once('.').map_or(&*self.file, |f| f.0);
        let known = SHARED.iter().find(|s| s.0.eq_ignore_ascii_case(stem));
        known.map_or("", |s| lang::get(s.1))
    }
}

impl Found {
    /// The answer in one sentence.
    pub fn title(&self) -> String {
        match (self.drivers.first(), self.lost) {
            (Some(d), _) => format!("{}.", d.words()),
            (None, 0) => tf!(
                "No driver held up the PC in these {secs} seconds.",
                secs = self.secs
            ),
            _ => t!("No driver was seen holding up the PC, but some moments are missing.").into(),
        }
    }

    /// What else there is to say, one thing a line.
    pub fn more(&self) -> Vec<String> {
        let mut out = Vec::new();
        let note = self.drivers.first().map_or("", Driver::note);
        if !note.is_empty() {
            out.push(note.into());
        }
        let others = self.drivers.iter().skip(1);
        out.extend(others.map(Driver::line));
        if self.drivers.is_empty() {
            out.push(tf!(
                "The longest turn of a driver took {time}. It is felt from about 1 ms on. If the PC \
                 stutters at other times, check again while it does.",
                time = ms(self.longest_us)
            ));
        } else if self.drivers[0].long < 3 {
            out.push(
                t!("That is rare, so it need not be what you notice. Check again while it stutters.")
                    .into(),
            );
        }
        if self.lost > 0 && !self.drivers.is_empty() {
            out.push(t!("Some moments are missing: there was too much to count.").into());
        }
        out
    }

    /// For the history, so in English.
    fn event(&self) -> Event {
        lang::english(|| self.event_now())
    }

    fn event_now(&self) -> Event {
        // lang: no
        let subject = match self.drivers.first() {
            Some(d) => d.words(),
            None => self.title().trim_end_matches('.').into(),
        };
        let drivers = self.drivers.iter().take(3);
        let mut detail: Vec<String> = drivers
            .flat_map(|d| {
                let path = (!d.path.is_empty()).then(|| format!("File: {}", d.path));
                std::iter::once(format!("Driver: {}", d.line())).chain(path)
            })
            .collect();
        detail.push(format!("Longest turn: {}", ms(self.longest_us)));
        detail.push(format!("Time: {} seconds", self.secs));
        if self.lost > 0 {
            let events = if self.lost == 1 { "event" } else { "events" };
            detail.push(format!("Not counted: {} {events}", self.lost));
        }
        Event {
            t: self.t,
            until: self.t + i64::from(self.secs),
            kind: Kind::Stutter,
            who: Who::Nobody,
            key: self.t.to_string(),
            subject,
            detail: detail.join("\n"),
            n: 1,
        }
    }
}

// ----- What the events say -----

const PERF_INFO: GUID = GUID::from_u128(0xce1dbfb4_137e_4da6_87b0_3f59aa102cbc);
/// The numbers of the events: threaded DPC, interrupt, DPC, timer DPC.
pub(crate) const KINDS: std::ops::RangeInclusive<u8> = 66..=69;
/// Turns that are kept of each processor, to know which were inside a later one.
const KEPT: usize = 1024;
/// Routines, as `etw::MAX_KEYS`.
const MOST_ROUTINES: usize = 16_384;

/// Begin of a turn and the address of its code. The begin has the clock of the raw time stamps.
fn parse(provider: &GUID, opcode: u8, data: &[u8]) -> Option<(i64, u64)> {
    if *provider != PERF_INFO || !KINDS.contains(&opcode) {
        return None;
    }
    let begin = i64::from_le_bytes(data.get(..8)?.try_into().ok()?);
    let routine = u64::from_le_bytes(data.get(8..16)?.try_into().ok()?);
    Some((begin, routine))
}

/// What one routine or one driver took.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub(crate) struct Load {
    long: u32,
    longest_us: u32,
    total_us: u64,
}

impl Load {
    fn add(&mut self, other: Load) {
        self.long += other.long;
        self.longest_us = self.longest_us.max(other.longest_us);
        self.total_us += other.total_us;
    }
}

#[derive(Default)]
pub(crate) struct Turns {
    by_routine: HashMap<u64, Load>,
    /// Of each processor, begin and end of the turns that no later one has held so far.
    cpus: Vec<Vec<(i64, i64)>>,
    /// How many of each of `KINDS` came.
    pub kinds: [u32; 4],
}

impl Turns {
    /// A turn of `routine` has ended. `freq`: steps of the clock in a second.
    fn add(&mut self, cpu: usize, routine: u64, begin: i64, end: i64, freq: i64) {
        // A turn of more than 10 s would have brought Windows down: the times are wrong.
        if begin <= 0 || end < begin || end - begin > 10 * freq {
            return;
        }
        if self.cpus.len() <= cpu {
            self.cpus.resize(cpu + 1, Vec::new());
        }
        // Interrupts that came in between have already ended. Their time is not that of this one.
        let before = &mut self.cpus[cpu];
        let mut inside = 0;
        while before.last().is_some_and(|b| b.0 >= begin) {
            inside += before.pop().map_or(0, |b| b.1 - b.0);
        }
        if before.len() >= KEPT {
            before.drain(..KEPT / 2);
        }
        before.push((begin, end));
        let us = (end - begin - inside).max(0) * 1_000_000 / freq;
        if self.by_routine.len() >= MOST_ROUTINES && !self.by_routine.contains_key(&routine) {
            return;
        }
        self.by_routine.entry(routine).or_default().add(Load {
            long: u32::from(us >= i64::from(LONG)),
            longest_us: us as u32,
            total_us: us as u64,
        });
    }
}

/// The turns of all drivers.
pub(crate) struct Dpc;

pub(crate) struct Heard {
    pub turns: Mutex<Turns>,
    freq: i64,
}

impl Default for Heard {
    fn default() -> Heard {
        let mut freq = 0;
        // SAFETY: the number outlives the call.
        unsafe { QueryPerformanceFrequency(&mut freq) };
        Heard {
            turns: Mutex::default(),
            freq: freq.max(1),
        }
    }
}

impl Source for Dpc {
    type Key = u32;
    type Extra = Heard;
    const NAME: PCWSTR = session_name!("TaskControl-Stutter", "TaskControl-Test-Stutter");
    const GUID: GUID = session_guid(0xa3f8c2d7_60b4_4e19_8d35_7be2104c9af6);
    const FLAG: EVENT_TRACE_FLAG =
        EVENT_TRACE_FLAG(EVENT_TRACE_FLAG_DPC.0 | EVENT_TRACE_FLAG_INTERRUPT.0);
    const RAW_TIME: bool = true;
    /// 32 MB, for half a minute: a busy PC with many processors has 100,000 events in a second.
    const BUFFERS: u32 = 512;

    fn event(shared: &etw::Shared<Dpc>, rec: &EVENT_RECORD, data: &[u8]) {
        let h = &rec.EventHeader;
        let opcode = h.EventDescriptor.Opcode;
        let Some((begin, routine)) = parse(&h.ProviderId, opcode, data) else {
            return;
        };
        let by_index = u32::from(h.Flags) & EVENT_HEADER_FLAG_PROCESSOR_INDEX != 0;
        // SAFETY: both parts of the union are plain numbers, and the flag says which one is meant.
        let cpu = unsafe {
            let at = &rec.BufferContext.Anonymous;
            match by_index {
                true => usize::from(at.ProcessorIndex),
                false => usize::from(at.Anonymous.ProcessorNumber),
            }
        };
        let heard = &shared.extra;
        let mut turns = heard.turns.lock().unwrap_or_else(PoisonError::into_inner);
        turns.kinds[usize::from(opcode - KINDS.start())] += 1;
        turns.add(cpu, routine, begin, h.TimeStamp, heard.freq);
    }
}

// ----- Whose code it is -----

/// The place of a driver in memory.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Module {
    base: u64,
    size: u64,
    /// As Windows writes it: `\SystemRoot\System32\drivers\x.sys`.
    path: String,
}

/// What runs in the kernel now. Without the right to debug, Windows gives no addresses, and the
/// list is empty.
pub(crate) fn modules() -> Vec<Module> {
    const SYSTEM_MODULES: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(11);
    let mut buf: Vec<u8> = Vec::new();
    // The list can grow between two calls.
    for _ in 0..8 {
        let mut need = 0;
        // SAFETY: the pointer and length describe `buf`.
        let status = unsafe {
            let to = buf.as_mut_ptr().cast();
            NtQuerySystemInformation(SYSTEM_MODULES, to, buf.len() as u32, &mut need)
        };
        if status.is_ok() {
            return parse_modules(&buf);
        }
        buf = vec![0; need as usize + 8 * MODULE];
    }
    Vec::new()
}

/// Bytes of `RTL_PROCESS_MODULE_INFORMATION` in 64-bit Windows.
const MODULE: usize = 296;

/// `RTL_PROCESS_MODULES`: a count, and from 8 on for each module at 16 its base, at 24 its size and
/// at 40 its path.
fn parse_modules(data: &[u8]) -> Vec<Module> {
    let n = data.first_chunk().map_or(0, |b| u32::from_le_bytes(*b)) as usize;
    let all = data.get(8..).unwrap_or_default().chunks_exact(MODULE);
    let one = |m: &[u8]| {
        let base = u64::from_le_bytes(m[16..24].try_into().ok()?);
        let size = u32::from_le_bytes(m[24..28].try_into().ok()?);
        let path = m[40..].split(|b| *b == 0).next()?;
        (base != 0).then(|| Module {
            base,
            size: size.into(),
            path: String::from_utf8_lossy(path).into_owned(),
        })
    };
    all.take(n).filter_map(one).collect()
}

/// The driver that has `routine`, if that is sure: before and after the check it was the same one.
fn owner<'a>(before: &'a [Module], after: &'a [Module], routine: u64) -> Option<&'a str> {
    let find = |all: &'a [Module]| {
        let has = |m: &&Module| m.base <= routine && routine - m.base < m.size;
        all.iter().find(has).map(|m| m.path.as_str())
    };
    match (find(before), find(after)) {
        (Some(a), Some(b)) if a != b => None,
        (a, b) => a.or(b),
    }
}

/// The turns of each driver, by its path. An empty path has those of nobody known.
fn by_driver(turns: &Turns, before: &[Module], after: &[Module]) -> Vec<(String, Load)> {
    let mut all: HashMap<&str, Load> = HashMap::new();
    for (routine, load) in &turns.by_routine {
        let path = owner(before, after, *routine).unwrap_or_default();
        all.entry(path).or_default().add(*load);
    }
    let mut all: Vec<_> = all.into_iter().map(|(p, l)| (p.to_string(), l)).collect();
    all.sort_by_key(|d| (std::cmp::Reverse(d.1.longest_us), d.0.clone()));
    all
}

/// Who a driver is from. What a file without a valid signature says of itself is no proof, and
/// "Hardware Compatibility" only passes on the drivers of others.
fn maker(f: &Facts) -> String {
    match f.sign {
        Sign::Valid if !f.company.is_empty() => f.company.clone(),
        Sign::Valid => f.signer.clone(),
        _ => String::new(),
    }
}

fn found(t: i64, secs: u32, turns: &[(String, Load)], lost: u32, read: fn(&str) -> Facts) -> Found {
    let long = turns.iter().filter(|d| d.1.long > 0).take(MOST);
    let drivers = long.map(|(path, load)| {
        let path = services::full(path);
        Driver {
            file: path.rsplit('\\').next().unwrap_or_default().into(),
            maker: if path.is_empty() {
                String::new()
            } else {
                maker(&read(&path))
            },
            path,
            longest_us: load.longest_us,
            total_us: load.total_us,
            long: load.long,
        }
    });
    Found {
        t,
        secs,
        drivers: drivers.collect(),
        longest_us: turns.iter().map(|d| d.1.longest_us).max().unwrap_or(0),
        lost,
    }
}

// ----- The check -----

/// The thread of the check, and what ends it early.
static RUN: Mutex<Option<(Arc<AtomicBool>, JoinHandle<()>)>> = Mutex::new(None);

const STEP: Duration = Duration::from_millis(250);

/// Starts a check. False when none was started.
pub fn start(s: &Arc<Shared>) -> bool {
    let mut run = lock(&RUN);
    let mut state = lock(&s.stutter);
    if matches!(*state, State::Running { .. }) {
        return false;
    }
    let before = run.take();
    let end = Arc::new(AtomicBool::new(false));
    let (shared, ended) = (s.clone(), end.clone());
    let since = unix_now();
    let thread = std::thread::Builder::new().name("stutter".into());
    let thread = thread.spawn(move || {
        // One that was stopped a moment ago may still hold the session.
        if let Some((_, thread)) = before {
            let _ = thread.join();
        }
        let result = check(&shared, &ended, since);
        let mut state = lock(&shared.stutter);
        if ended.load(Relaxed) {
            return; // the state is no longer about this one
        }
        *state = match result {
            Some(Ok(found)) => {
                events::record(&shared, found.event());
                State::Done(Box::new(found))
            }
            Some(Err(why)) => State::Failed(why),
            None => State::Idle,
        };
    });
    match thread {
        Ok(thread) => {
            *run = Some((end, thread));
            *state = State::Running { since };
            true
        }
        Err(e) => {
            *state = State::Failed(tf!("The check could not start. {why}", why = e));
            false
        }
    }
}

/// `None` when it was stopped.
fn check(s: &Shared, ended: &AtomicBool, since: i64) -> Option<Result<Found, String>> {
    let before = modules();
    if before.is_empty() {
        return Some(Err(lang::get(NO_RIGHTS).into()));
    }
    let trace = match Trace::<Dpc>::start() {
        Ok(trace) => trace,
        Err(e) => return Some(Err(why_not(e, &etw::system_loggers()))),
    };
    let (start, mut last) = (Instant::now(), Instant::now());
    while start.elapsed() < Duration::from_secs(SECS.into()) {
        if s.wait_stop(STEP) || ended.load(Relaxed) {
            return None;
        }
        if !trace.is_running() {
            return Some(Err(t!("Another program ended the check.").into()));
        }
        // Every driver seems to take long while the PC sleeps.
        if last.elapsed() > Duration::from_secs(5) {
            return Some(Err(t!(
                "The PC was asleep or stood still during the check."
            )
            .into()));
        }
        last = Instant::now();
    }
    let lost = trace.lost().unwrap_or(1);
    let turns = std::mem::take(&mut *lock(&trace.extra().turns));
    drop(trace);
    if turns.by_routine.is_empty() {
        return Some(Err(t!("Windows reported nothing about its drivers.").into()));
    }
    let all = by_driver(&turns, &before, &modules());
    Some(Ok(found(since, SECS, &all, lost, facts::read)))
}

const NO_RIGHTS: &str = n!("Task Control has to run as administrator for this.");

fn why_not(e: windows::core::Error, running: &[String]) -> String {
    if e.code() == ERROR_ACCESS_DENIED.to_hresult() {
        lang::get(NO_RIGHTS).into()
    } else if e.code() == ERROR_NO_SYSTEM_RESOURCES.to_hresult() {
        let others = running.iter().filter(|n| !n.starts_with("TaskControl-"));
        let names = others.map(String::as_str).collect::<Vec<_>>().join(", ");
        tf!(
            "Too many programs measure Windows at the same time. Close one of them. These run now: {names}.",
            names = names
        )
    } else {
        tf!("The check could not start. {why}", why = plain(e))
    }
}

/// Stops the check, if there is one.
pub fn cancel(s: &Shared) {
    let run = lock(&RUN);
    let mut state = lock(&s.stutter);
    if matches!(*state, State::Running { .. }) {
        if let Some((end, _)) = &*run {
            end.store(true, Relaxed);
        }
        *state = State::Idle;
    }
}

/// At the end of the program: returns once the session is gone.
pub fn stop(s: &Shared) {
    cancel(s);
    let run = lock(&RUN).take();
    if let Some((_, thread)) = run {
        if !join_within(thread, Duration::from_secs(2)) {
            clean_up();
        }
    }
}

/// Stops a trace session that a crash left behind.
pub fn clean_up() {
    let _ = Trace::<Dpc>::stop_orphan();
}

fn unix_now() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
mod tests;
