//! Sampler thread loop and tick timing. T9.
//!
//! Three parts: `Engine` turns what one tick read into a row and holds no system call, so every
//! rule about time and identity is tested without a live system; `Sampler` does the reading; the
//! probe thread reads disks and GPUs, the two sources that can hang on a driver.

mod by_dev;
pub mod delta;
pub mod disk;
pub mod gpu;
pub mod nt;
pub mod sys;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows::Win32::System::Power::{
    CallNtPowerInformation, ProcessorInformation, PROCESSOR_POWER_INFORMATION,
};
use windows::Win32::System::Threading::{
    GetActiveProcessorCount, GetCurrentThread, GetProcessTimes, OpenProcess,
    QueryFullProcessImageNameW, SetThreadPriority, ALL_PROCESSOR_GROUPS, PROCESS_NAME_WIN32,
    PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, THREAD_PRIORITY_HIGHEST,
};

use crate::alerts;
use crate::control;
use crate::etw::{self, Source};
use crate::events::slow::Slow;
use crate::frames;
use crate::model::{
    keep_gone, Entry, ProcKey, ProcMore, ProcNow, Row, SysVals, A_CPU, A_DISK_R, A_DISK_W,
    A_FRAMES, A_FRAME_US, A_GPU, A_MEM, A_NET_RX, A_NET_TX, A_PROCS, A_SLOW_US, A_VRAM, D_DISK_ACT,
    D_DISK_R, D_DISK_W, D_GPU, D_TEMP, D_VRAM, D_VRAM_TOTAL, NF, S_COMMIT_KB, S_CPU, S_DISK_ACT,
    S_DISK_R, S_DISK_W, S_E_CPU, S_E_GPU, S_GPU, S_HANDLES, S_MEM, S_MEM_TOTAL, S_NET_RX, S_NET_TX,
    S_PROCS, S_THREADS, S_VRAM, S_VRAM_TOTAL,
};
use crate::pack;
use crate::recorder::{lock, Notice, Shared, WriterMsg, DEV_DISK, DEV_GPU};
use crate::rollup::sparse;
use crate::sensors::{self, split::Power, Sensors};
use crate::system::pagefile;
use crate::ui::WM_TICK;

use by_dev::ByDev;
use delta::{clamp_cpu, diff, ProcState};
use disk::{DiskRaw, Disks};
use gpu::{GpuRaw, Gpus, ProcGpu, ProcGpuUse};
use nt::{ProcRaw, Snapshot};
use sys::{SysProbe, SysRaw};

/// Rows kept in `Live::ring`: 5 minutes and a margin.
const RING: usize = 330;
/// How long a tick waits for the probe thread before it records disks and GPUs as unknown.
const PROBE_WAIT: Duration = Duration::from_millis(250);
/// A probe result older than this is not used.
const PROBE_FRESH: Duration = Duration::from_secs(2);
/// A probe result that covers more than this many seconds would put them all into one row.
const PROBE_SPAN: f64 = 2.5;
const REFRESH: Duration = Duration::from_secs(60);
/// A dead trace is started again after this long, doubling up to `NET_RETRY_MAX`.
const NET_RETRY: Duration = Duration::from_secs(2);
const NET_RETRY_MAX: Duration = Duration::from_secs(600);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SamplerCmd {
    Suspend,
    Resume,
    ClockChanged,
    /// The user pauses recording. `watch`: rules for apps stay active.
    Pause {
        watch: bool,
    },
    Unpause,
    Stop,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TickTime {
    Normal(i64),
    /// The clock moved back to this time.
    Back(i64),
}

pub struct Ctx {
    pub shared: Arc<Shared>,
    pub cmds: Receiver<SamplerCmd>,
}

/// Starts the sampler thread. Rows go to `shared.writer`, which must be set before this call.
/// The thread ends on `SamplerCmd::Stop`, or when every sender of `cmds` is gone.
pub fn spawn(ctx: Ctx) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("sampler".into())
        .spawn(move || Sampler::new(ctx.shared).run(ctx.cmds))
        .expect("the sampler thread could not be started")
}

/// `wall` is Unix seconds; `last_t` is the `t` of the previous tick.
pub fn tick_time(wall: f64, last_t: i64) -> TickTime {
    let t = wall.round() as i64;
    if t <= last_t - 2 {
        TickTime::Back(t)
    } else {
        // Two ticks that round to the same second, or to one before, still move forward.
        TickTime::Normal(t.max(last_t + 1))
    }
}

/// True when the counters must be read again as a baseline. Both arguments are seconds since the last tick.
pub fn needs_reset(mono_gap: f64, wall_delta: f64) -> bool {
    mono_gap > 3.0 || (wall_delta - mono_gap).abs() > 2.0
}

/// When the tick after one at `now` (wall clock `wall`) runs. `next` is when this one was due.
///
/// Ticks follow the monotonic clock but sit near the whole seconds of the wall clock, where
/// rounding the wall time gives the same second whichever way the thread is delayed. A tick that
/// is more than a quarter second away from there is moved back onto it.
fn next_tick(next: Instant, now: Instant, wall: f64) -> Instant {
    let next = next + Duration::from_secs(1);
    let mut ahead = 1.0 - wall.rem_euclid(1.0);
    if ahead < 0.5 {
        ahead += 1.0;
    }
    let ideal = now + Duration::from_secs_f64(ahead);
    let off = if next > ideal {
        next - ideal
    } else {
        ideal - next
    };
    if off > Duration::from_millis(250) {
        ideal
    } else {
        next
    }
}

/// A process handle that is closed when its last user lets go of it.
pub(crate) struct ProcHandle(HANDLE);

// SAFETY: a process handle is a number valid in every thread of the process.
unsafe impl Send for ProcHandle {}
unsafe impl Sync for ProcHandle {}

impl Drop for ProcHandle {
    fn drop(&mut self) {
        // SAFETY: the handle came from `OpenProcess` and is closed only here.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Puts the current thread ahead of ordinary programs. When they use up every processor, a tick
/// would otherwise come seconds late, and that is the time a user wants to look at afterwards.
pub(crate) fn go_first() {
    // SAFETY: plain call on the current thread. Failing leaves the priority as it is.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
}

fn filetime(t: FILETIME) -> i64 {
    ((t.dwHighDateTime as i64) << 32) | t.dwLowDateTime as i64
}

/// Path of a new process, its handle if GPU use can be read through it, and `nt::is_gui`.
///
/// A process that cannot be opened, or whose ID belongs to another program by now, is named by
/// its image name. A handle with only the limited right is not kept: the graphics kernel answers
/// for it as for a process that never used the GPU, which would be recorded as zero use. Nor is one
/// of a process without threads: that is the copy of a program from which a memory dump is written.
/// It never ends by itself, so with a handle to it, it would stay and block the program's file.
fn open(p: &ProcRaw) -> (String, Option<Arc<ProcHandle>>, bool) {
    let bare = || {
        if p.image.is_empty() {
            "<unknown>".to_string()
        } else {
            p.image.clone()
        }
    };
    // SAFETY: plain calls; every buffer is a local of the size passed with it.
    unsafe {
        let (h, full) = match OpenProcess(PROCESS_QUERY_INFORMATION, false, p.key.pid) {
            Ok(h) => (h, true),
            Err(_) => match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, p.key.pid) {
                Ok(h) => (h, false),
                Err(_) => return (bare(), None, false),
            },
        };
        let h = ProcHandle(h);
        let mut t = [FILETIME::default(); 4];
        let [created, exited, kernel, user] = &mut t;
        if GetProcessTimes(h.0, created, exited, kernel, user).is_err()
            || filetime(t[0]) != p.key.start
        {
            return (bare(), None, false);
        }
        // The longest path there is: a program could hide in one that does not fit, because
        // without its path it would be taken for a part of Windows that has no file.
        let mut buf = [0u16; 32768];
        let mut len = buf.len() as u32;
        let named =
            QueryFullProcessImageNameW(h.0, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let path = match named {
            Ok(()) => String::from_utf16_lossy(&buf[..len as usize]),
            Err(_) => bare(),
        };
        let gui = nt::is_gui(h.0);
        (path, (full && p.threads > 0).then(|| Arc::new(h)), gui)
    }
}

/// Current speed of the fastest logical processor, MHz.
fn cpu_mhz() -> Option<u32> {
    let mut info = [PROCESSOR_POWER_INFORMATION::default(); 256];
    let n = (unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) } as usize).min(info.len());
    let bytes = (n * size_of::<PROCESSOR_POWER_INFORMATION>()) as u32;
    // SAFETY: the buffer holds `bytes` bytes.
    let status = unsafe {
        CallNtPowerInformation(
            ProcessorInformation,
            None,
            0,
            Some(info.as_mut_ptr().cast()),
            bytes,
        )
    };
    status.is_ok().then_some(())?;
    info[..n].iter().map(|i| i.CurrentMhz).max()
}

/// One result of the probe thread.
#[derive(Default)]
pub(crate) struct ProbeOut {
    /// The request this answers.
    seq: u64,
    at: Option<Instant>,
    /// Seconds since the read before this one, which is the time the byte counts cover.
    pub covers: f64,
    pub disks: Vec<DiskRaw>,
    pub gpus: Vec<GpuRaw>,
    /// Processes with GPU use or dedicated memory. Every other asked process used none.
    pub procs: Vec<(ProcKey, ProcGpuUse)>,
    /// With more than one adapter: process, place of the adapter in `gpus`, and use in 0.01%.
    pub cards: Vec<(ProcKey, usize, u64)>,
    /// False when no adapter could be asked about processes.
    pub procs_known: bool,
}

type HandleList = Vec<(ProcKey, Arc<ProcHandle>)>;

#[derive(Default)]
struct ProbeState {
    seq: u64,
    /// A new process list, if it changed since the thread last took one.
    handles: Option<HandleList>,
    stop: bool,
    out: ProbeOut,
}

#[derive(Default)]
struct ProbeShared {
    state: Mutex<ProbeState>,
    wake: Condvar,
}

/// The sampler's side of the probe thread. Nothing here waits for longer than `PROBE_WAIT`, and
/// nothing queues up while the thread hangs: a request replaces the one before it.
struct Probe {
    sh: Arc<ProbeShared>,
    thread: Option<JoinHandle<()>>,
    done: Receiver<()>,
    seq: u64,
    used: u64,
    /// The thread answered the request before this one in time, so it is worth waiting for.
    healthy: bool,
}

impl Probe {
    fn start(shared: Arc<Shared>) -> Probe {
        let sh = Arc::new(ProbeShared::default());
        let (tx, done) = channel();
        let theirs = sh.clone();
        let thread = std::thread::Builder::new()
            .name("probe".into())
            .spawn(move || probe_thread(&theirs, &shared, tx))
            .ok();
        Probe {
            sh,
            thread,
            done,
            seq: 0,
            used: 0,
            healthy: true,
        }
    }

    fn request(&mut self, handles: Option<HandleList>) {
        let mut st = lock(&self.sh.state);
        self.healthy = st.out.seq == self.seq;
        st.seq += 1;
        self.seq = st.seq;
        if handles.is_some() {
            st.handles = handles;
        }
        self.sh.wake.notify_all();
    }

    /// Moves the newest unused result into `out`. False if there is none that can be used: disks
    /// and GPUs are then unknown for this tick.
    fn take(&mut self, out: &mut ProbeOut) -> bool {
        let mut st = lock(&self.sh.state);
        if self.healthy {
            let until = Instant::now() + PROBE_WAIT;
            while st.out.seq != self.seq {
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                st = match self.sh.wake.wait_timeout(st, left) {
                    Ok((g, _)) => g,
                    Err(e) => e.into_inner().0,
                };
            }
        }
        let fresh = st.out.at.is_some_and(|at| at.elapsed() < PROBE_FRESH);
        if st.out.seq == self.used || !fresh {
            return false;
        }
        self.used = st.out.seq;
        std::mem::swap(&mut st.out, out);
        st.out.seq = out.seq;
        st.out.at = None;
        out.covers < PROBE_SPAN
    }

    fn stop(mut self) {
        lock(&self.sh.state).stop = true;
        self.sh.wake.notify_all();
        // A thread stuck in a driver is left behind: it holds nothing that must be saved.
        if self.done.recv_timeout(Duration::from_millis(500)).is_ok() {
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }
}

fn probe_thread(sh: &ProbeShared, _shared: &Shared, done: Sender<()>) {
    go_first();
    let (mut disks, mut gpus) = (Disks::default(), Gpus::default());
    let mut procs: Vec<(ProcKey, Arc<ProcHandle>, ProcGpu)> = Vec::new();
    let mut out = ProbeOut::default();
    let (mut seq, mut last, mut refreshed) = (0u64, None::<Instant>, None::<Instant>);
    let mut _rounds = 0u64;
    loop {
        let list = {
            let mut st = lock(&sh.state);
            while st.seq == seq && !st.stop {
                st = sh.wake.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            if st.stop {
                break;
            }
            seq = st.seq;
            st.handles.take()
        };
        if let Some(list) = list {
            // Each process keeps its previous reading, which its next GPU figure is measured from.
            let mut old: HashMap<ProcKey, ProcGpu> =
                procs.drain(..).map(|(k, _, s)| (k, s)).collect();
            procs.extend(list.into_iter().map(|(k, h)| {
                let state = old.remove(&k).unwrap_or_default();
                (k, h, state)
            }));
        }
        #[cfg(test)]
        while _shared.hooks.probe_hang.load(Relaxed) && !lock(&sh.state).stop {
            std::thread::sleep(Duration::from_millis(20));
        }
        let now = Instant::now();
        if refreshed.is_none_or(|r| now - r >= REFRESH) {
            disks.refresh();
            gpus.refresh();
            refreshed = Some(now);
        }
        out.disks = disks.read();
        out.gpus = gpus.read_total();
        out.procs.clear();
        out.cards.clear();
        out.procs_known = true;
        for (key, handle, state) in &mut procs {
            let cards = &mut out.cards;
            let each = |at, part| cards.push((*key, at, part));
            match gpus.read_process_by(handle.0, state, each) {
                Some(u) if u.gpu.unwrap_or(0) > 0 || u.vram > 0 => out.procs.push((*key, u)),
                Some(_) => {}
                None => {
                    out.procs_known = false;
                    break;
                }
            }
        }
        out.covers = last.map_or(f64::MAX, |l| (now - l).as_secs_f64());
        last = Some(now);
        out.seq = seq;
        out.at = Some(Instant::now());
        _rounds += 1;
        std::mem::swap(&mut lock(&sh.state).out, &mut out);
        sh.wake.notify_all();
    }
    #[cfg(test)]
    _shared.hooks.report("probe", _rounds);
    let _ = done.send(());
}

/// Why the sampler stands still. Sleep and pause end each on their own.
#[derive(Default)]
struct Stand {
    asleep: bool,
    /// `Some(watch)` while the user has paused.
    paused: Option<bool>,
}

impl Stand {
    fn take(&mut self, cmd: &SamplerCmd) {
        match cmd {
            SamplerCmd::Suspend => self.asleep = true,
            SamplerCmd::Resume => self.asleep = false,
            SamplerCmd::Pause { watch } => self.paused = Some(*watch),
            SamplerCmd::Unpause => self.paused = None,
            _ => {}
        }
    }

    /// Nothing at all to do until the next command.
    fn idle(&self) -> bool {
        self.asleep || self.paused == Some(false)
    }
}

/// A trace session and its restarts.
struct Trace<S: Source> {
    trace: Option<etw::Trace<S>>,
    /// `Notice::SourceOff` to give when it does not work.
    name: Option<&'static str>,
    retry_at: Instant,
    delay: Duration,
    up_since: Instant,
    told: bool,
}

impl<S: Source> Trace<S> {
    fn new(name: Option<&'static str>) -> Trace<S> {
        let now = Instant::now();
        Trace {
            trace: None,
            name,
            retry_at: now,
            delay: NET_RETRY,
            up_since: now,
            told: false,
        }
    }

    fn running(&self) -> bool {
        self.trace.is_some()
    }

    /// Events since the last call.
    fn events(&self) -> u32 {
        self.trace.as_ref().map_or(0, |t| t.events())
    }

    /// Bytes per key since the last call. `None` when they are not known for this
    /// interval: no trace, a trace that started or ended inside it, or events that Windows dropped.
    fn drain(&mut self, shared: &Shared) -> Option<Vec<(S::Key, u64, u64)>> {
        let now = Instant::now();
        if let Some(t) = &self.trace {
            let bytes = t.drain();
            let lost = t.lost();
            if t.is_running() {
                return (lost == Some(0)).then_some(bytes);
            }
            // Somebody stopped the session. One that keeps dying is reported and retried ever later.
            self.trace = None;
            if now - self.up_since > NET_RETRY_MAX {
                self.delay = NET_RETRY;
            } else {
                self.tell(shared);
            }
            self.wait(now);
        } else if now >= self.retry_at {
            match etw::Trace::start() {
                Ok(t) => {
                    self.trace = Some(t);
                    self.up_since = now;
                    self.told = false;
                }
                Err(_) => {
                    self.tell(shared);
                    self.wait(now);
                }
            }
        }
        None
    }

    fn wait(&mut self, now: Instant) {
        self.retry_at = now + self.delay;
        self.delay = (self.delay * 2).min(NET_RETRY_MAX);
    }

    fn tell(&mut self, shared: &Shared) {
        if !std::mem::replace(&mut self.told, true) {
            if let Some(name) = self.name {
                shared.notify(Notice::SourceOff(name));
            }
        }
    }
}

/// What one tick read. `None` is unknown.
pub(crate) struct Input<'a> {
    /// Seconds on the monotonic clock. Elapsed time and rates come from here, never from `wall`.
    pub mono: f64,
    /// Unix seconds. Only names the row.
    pub wall: f64,
    /// A command asked for a new baseline.
    pub reset: bool,
    /// The process list and `Snapshot::time` from before it was taken. `None`: the snapshot failed.
    pub snap: Option<(&'a [ProcRaw], i64)>,
    pub sys: &'a SysRaw,
    pub probe: Option<&'a ProbeOut>,
    /// (process ID, received, sent).
    pub net: Option<&'a [(u32, u64, u64)]>,
    pub sensors: Option<&'a sensors::Out>,
    /// The frames of a game in this second.
    pub frames: Option<frames::Sec>,
}

/// Turns the readings of each tick into a row. Holds every counter of the previous tick and makes
/// no system call.
#[derive(Default)]
pub(crate) struct Engine {
    pub cores: u32,
    prev: HashMap<ProcKey, ProcState>,
    /// Running process to app ID. The caller adds every new process before `tick`; exits are removed here.
    pub procs: HashMap<ProcKey, u32>,
    /// Process ID to app, at this tick and at the one before: network bytes may arrive for a
    /// process that has just gone.
    pids: HashMap<u32, u32>,
    old_pids: HashMap<u32, u32>,
    /// What `sparse` last wrote per app.
    last: HashMap<u32, Entry>,
    /// Every running app with its values of this tick. Valid when `listed` is set.
    pub cur: Vec<Entry>,
    /// Every running process with an app, of this tick. Valid when `listed` is set.
    pub proc_now: Vec<ProcNow>,
    /// `ProcNow::more` is wanted.
    pub more: bool,
    slot: HashMap<u32, usize>,
    dev: Vec<Entry>,
    power: Power,
    pub sys: SysVals,
    /// (kind, key, ID) of every device that has an ID.
    pub devs: Vec<(u8, String, u32)>,
    /// `cur` was built by the last `tick`.
    pub listed: bool,
    /// A process left during the last `tick`.
    pub exited: bool,
    started: bool,
    /// The next row carries the full app list.
    full: bool,
    last_t: i64,
    mono: f64,
    wall: f64,
    /// `mono` of the last good snapshot: process counters cover the time since then.
    snap_mono: f64,
}

fn slot<'a>(cur: &'a mut Vec<Entry>, at: &mut HashMap<u32, usize>, app: u32) -> &'a mut Entry {
    let i = *at.entry(app).or_insert_with(|| {
        cur.push(Entry {
            id: app,
            ..Entry::default()
        });
        cur.len() - 1
    });
    &mut cur[i]
}

/// Sets the mask to the fields that are not zero: zero values are not written.
fn mask(e: &mut Entry) {
    e.mask = (0..NF).fold(0, |m, i| m | u32::from(e.v[i] != 0) << i);
}

impl Engine {
    /// The row of this tick, or `None` for a tick that is only a baseline: the first one, and
    /// the first after a command, a stall or a clock change.
    pub fn tick(&mut self, i: &Input) -> Option<Row> {
        let tt = tick_time(i.wall, self.last_t);
        let reset = i.reset
            || !self.started
            || needs_reset(i.mono - self.mono, i.wall - self.wall)
            || matches!(tt, TickTime::Back(_));
        (self.mono, self.wall, self.started) = (i.mono, i.wall, true);
        (self.listed, self.exited) = (false, false);
        let since_snap = i.mono - self.snap_mono;

        let deltas = i.snap.map(|(procs, prev_time)| {
            self.snap_mono = i.mono;
            diff(&mut self.prev, procs, prev_time)
        });
        if let Some(deltas) = &deltas {
            for d in deltas.iter().filter(|d| d.exited) {
                self.procs.remove(&d.key);
                self.exited = true;
            }
        }
        if reset {
            self.last_t = i.wall.round() as i64;
            self.full = true;
            // Without a snapshot the old counters are still there, and are no baseline.
            self.started = deltas.is_some();
            return None;
        }
        let TickTime::Normal(t) = tt else {
            return None; // `Back` is a reset
        };
        self.last_t = t;

        let s = &mut self.sys;
        *s = SysVals {
            n: 1,
            ..SysVals::default()
        };
        s.v[S_CPU] = i.sys.cpu;
        s.v[S_MEM] = i.sys.mem_kb;
        s.v[S_MEM_TOTAL] = i.sys.mem_total_kb;
        s.v[S_COMMIT_KB] = i.sys.commit_kb;
        s.v[S_NET_RX] = i.sys.net_rx;
        s.v[S_NET_TX] = i.sys.net_tx;
        let dev = self.devices(i.probe, i.sensors);

        let (Some(deltas), Some((procs, _))) = (deltas, i.snap) else {
            // The apps of this second are unknown. A list that cannot be read says so; an empty
            // one would say that nothing ran.
            self.full = true;
            self.power
                .apply(i.sensors, &mut self.sys, &self.dev, &mut []);
            return Some(Row {
                t: t - 1,
                sys: self.sys.clone(),
                dev,
                apps: Vec::new(),
                by_dev: Vec::new(),
            });
        };

        let elapsed = (since_snap.max(0.0) * 1e7) as u64;
        let (mut threads, mut handles) = (0u64, 0u64);
        for p in procs {
            threads += u64::from(p.threads);
            handles += u64::from(p.handles);
        }
        self.sys.v[S_PROCS] = Some(procs.len() as u64);
        self.sys.v[S_THREADS] = Some(threads);
        self.sys.v[S_HANDLES] = Some(handles);

        self.cur.clear();
        self.proc_now.clear();
        self.slot.clear();
        std::mem::swap(&mut self.pids, &mut self.old_pids);
        self.pids.clear();
        let whole = (u128::from(elapsed) * u128::from(self.cores)).max(1);
        let share = |cpu: u64| ((u128::from(cpu) * 10_000 / whole) as u64).min(10_000);
        // The deltas of the running processes come first, in the order of `procs`.
        for (d, p) in deltas.iter().zip(procs) {
            let Some(&app) = self.procs.get(&d.key) else {
                continue;
            };
            self.pids.insert(d.key.pid, app);
            let e = slot(&mut self.cur, &mut self.slot, app);
            let cpu = clamp_cpu(d.cpu_100ns, elapsed, self.cores);
            self.proc_now.push(ProcNow {
                key: d.key,
                parent: p.parent,
                app,
                cpu: share(cpu) as u16,
                mem_kb: d.mem_kb,
                more: self.more.then(|| ProcMore {
                    cpu: (u128::from(cpu) * 10_000_000 / whole) as u64,
                    read: d.read.unwrap_or(0),
                    write: d.write.unwrap_or(0),
                    threads: p.threads,
                    handles: p.handles,
                    prio: p.base_priority,
                    ..ProcMore::default()
                }),
            });
            e.v[A_CPU] += cpu;
            e.v[A_MEM] += d.mem_kb;
            e.v[A_PROCS] += 1;
            e.v[A_DISK_R] += d.read.unwrap_or(0);
            e.v[A_DISK_W] += d.write.unwrap_or(0);
        }
        if let Some(p) = i.probe.filter(|p| p.procs_known) {
            for (key, u) in &p.procs {
                if let Some(&app) = self.procs.get(key) {
                    let e = slot(&mut self.cur, &mut self.slot, app);
                    e.v[A_GPU] = (e.v[A_GPU] + u.gpu.unwrap_or(0)).min(10_000);
                    e.v[A_VRAM] += u.vram / 1024;
                    let own = self.proc_now.iter_mut().filter(|_| self.more);
                    let own = own.filter(|p| p.key == *key).find_map(|p| p.more.as_mut());
                    if let Some(own) = own {
                        own.gpu = u.gpu.unwrap_or(0);
                        own.vram_kb = u.vram / 1024;
                    }
                }
            }
        }
        for &(pid, rx, tx) in i.net.unwrap_or(&[]) {
            // Bytes of a process that no snapshot ever held, or whose app has no process left,
            // stay out of the app list. The system total counts them: it comes from the adapters.
            let app = self.pids.get(&pid).or_else(|| self.old_pids.get(&pid));
            if let Some(&at) = app.and_then(|a| self.slot.get(a)) {
                self.cur[at].v[A_NET_RX] += rx;
                self.cur[at].v[A_NET_TX] += tx;
            }
            let own = self.proc_now.iter_mut().filter(|_| self.more);
            let own = own.filter(|p| p.key.pid == pid);
            if let Some(own) = own.filter_map(|p| p.more.as_mut()).next() {
                own.rx += rx;
                own.tx += tx;
            }
        }
        for e in &mut self.cur {
            e.v[A_CPU] = share(e.v[A_CPU]);
        }
        self.power
            .apply(i.sensors, &mut self.sys, &self.dev, &mut self.cur);
        // An app without a process is not listed, and its frames are dropped.
        if let Some((s, &at)) = i.frames.and_then(|s| Some((s, self.slot.get(&s.app)?))) {
            let v = &mut self.cur[at].v;
            v[A_FRAMES] = u64::from(s.frames);
            v[A_FRAME_US] = u64::from(s.us);
            v[A_SLOW_US] = (u64::from(s.slow_us) * u64::from(s.us) + 500_000) / 1_000_000;
        }
        self.cur.iter_mut().for_each(mask);
        self.listed = true;

        let full = std::mem::take(&mut self.full) || (t - 1) % 60 == 0;
        let out = sparse(&mut self.last, &self.cur, full);
        Some(Row {
            t: t - 1,
            sys: self.sys.clone(),
            dev,
            apps: pack::encode(&out, full),
            by_dev: Vec::new(),
        })
    }

    /// Fills the disk and GPU totals and returns the device list, which holds every device in
    /// every row: rollup takes a device that is missing from a row as idle in it.
    fn devices(&mut self, probe: Option<&ProbeOut>, sensors: Option<&sensors::Out>) -> Vec<u8> {
        self.dev.clear();
        let Some(p) = probe else {
            return pack::encode(&[], true);
        };
        let s = &mut self.sys.v;
        let id = |kind: u8, key: &str| {
            let known = self.devs.iter().find(|d| d.0 == kind && d.1 == key);
            known.map(|d| d.2)
        };
        // 0 leaves the field out, which is "unknown".
        let temp = |kind: u8, key: &str| {
            let known = sensors.and_then(|s| s.temp(kind, key));
            known.map_or(0, u64::from)
        };
        if !p.disks.is_empty() {
            s[S_DISK_R] = Some(p.disks.iter().map(|d| d.read).sum());
            s[S_DISK_W] = Some(p.disks.iter().map(|d| d.write).sum());
            s[S_DISK_ACT] = p.disks.iter().filter_map(|d| d.active).max();
        }
        for d in &p.disks {
            let Some(id) = id(DEV_DISK, &d.key) else {
                continue;
            };
            let mut e = Entry {
                id,
                ..Entry::default()
            };
            e.v[D_DISK_R] = d.read;
            e.v[D_DISK_W] = d.write;
            e.v[D_DISK_ACT] = d.active.unwrap_or(0);
            e.v[D_TEMP] = temp(DEV_DISK, &d.key);
            mask(&mut e);
            self.dev.push(e);
        }
        if !p.gpus.is_empty() {
            // The busiest adapter; memory is added up (plan Q3).
            s[S_GPU] = p.gpus.iter().filter_map(|g| g.gpu).max();
            let sum = |f: fn(&GpuRaw) -> Option<u64>| {
                let known = p.gpus.iter().filter_map(f);
                known.reduce(|a, b| a + b)
            };
            s[S_VRAM] = sum(|g| g.vram_kb);
            s[S_VRAM_TOTAL] = sum(|g| g.vram_total_kb);
        }
        for g in &p.gpus {
            let Some(id) = id(DEV_GPU, &g.key) else {
                continue;
            };
            let mut e = Entry {
                id,
                ..Entry::default()
            };
            e.v[D_GPU] = g.gpu.unwrap_or(0);
            e.v[D_VRAM] = g.vram_kb.unwrap_or(0);
            e.v[D_VRAM_TOTAL] = g.vram_total_kb.unwrap_or(0);
            e.v[D_TEMP] = temp(DEV_GPU, &g.key);
            mask(&mut e);
            self.dev.push(e);
        }
        pack::encode(&self.dev, true)
    }
}

fn wall_now() -> f64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0.0, |d| d.as_secs_f64())
}

fn set_text(to: &mut Option<String>, from: Option<&String>) {
    if to.as_ref() != from {
        *to = from.cloned();
    }
}

struct Sampler {
    shared: Arc<Shared>,
    writer: Option<Sender<WriterMsg>>,
    start: Instant,
    snap: Snapshot,
    sys: SysProbe,
    engine: Engine,
    /// Handles that GPU use can be read through. Shared with the probe thread, so none is closed
    /// while it is in use there.
    handles: HashMap<ProcKey, Arc<ProcHandle>>,
    /// The probe thread has not been given the current handles yet.
    dirty: bool,
    probe: Probe,
    out: ProbeOut,
    sensors: Sensors,
    net: Trace<etw::Net>,
    frames: frames::Watch,
    by_dev: ByDev,
    watch: control::Watch,
    /// The app of each process while paused; the engine's own list stands still then.
    idle: HashMap<ProcKey, u32>,
    slow: Slow,
    alerts: alerts::Watch,
    /// Processes first seen in this tick, with their paths, and then with their apps.
    fresh: Vec<(ProcKey, String, bool)>,
    started: Vec<(ProcKey, u32)>,
    /// Apps that had a process at the last change, and scratch space for the next such set.
    running: HashSet<u32>,
    seen: HashSet<u32>,
    /// Apps with a process whose GPU use cannot be read.
    blind: HashSet<u32>,
    /// A process has ended since `Live::proc_now` was last listed.
    exits: bool,
    /// As in `Live`.
    gone: Vec<ProcNow>,
    /// Devices whose ID the writer has been asked for.
    asked: Vec<(u8, String)>,
    dev_seen: u32,
    minute: Option<u64>,
    mhz: Option<u32>,
}

impl Sampler {
    fn new(shared: Arc<Shared>) -> Sampler {
        Sampler {
            writer: shared.writer.get().cloned(),
            start: Instant::now(),
            snap: Snapshot::default(),
            sys: SysProbe::new(),
            engine: Engine {
                cores: unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) }.max(1),
                ..Engine::default()
            },
            handles: HashMap::new(),
            dirty: false,
            probe: Probe::start(shared.clone()),
            out: ProbeOut::default(),
            sensors: sensors::start(&shared),
            net: Trace::new(Some("net")),
            frames: frames::Watch::default(),
            by_dev: ByDev::new(),
            watch: control::Watch::default(),
            idle: HashMap::new(),
            slow: Slow::default(),
            alerts: alerts::Watch::default(),
            fresh: Vec::new(),
            started: Vec::new(),
            running: HashSet::new(),
            seen: HashSet::new(),
            blind: HashSet::new(),
            exits: false,
            gone: Vec::new(),
            asked: Vec::new(),
            // Differs from the first value, so the first tick reads the device IDs.
            dev_seen: u32::MAX,
            minute: None,
            mhz: None,
            shared,
        }
    }

    fn run(mut self, cmds: Receiver<SamplerCmd>) {
        go_first();
        let (mut next, mut reset, mut stand) = (Instant::now(), true, Stand::default());
        let mut _ticks = 0u64;
        loop {
            let cmd = if stand.idle() {
                Some(cmds.recv().unwrap_or(SamplerCmd::Stop))
            } else {
                match cmds.recv_timeout(next.saturating_duration_since(Instant::now())) {
                    Ok(c) => Some(c),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => Some(SamplerCmd::Stop),
                }
            };
            if let Some(cmd) = &cmd {
                stand.take(cmd);
            }
            match cmd {
                Some(SamplerCmd::Stop) => break,
                Some(SamplerCmd::Suspend) => {
                    self.frames.stop(&self.shared, true);
                    self.alerts.rest(&self.shared);
                }
                Some(SamplerCmd::Resume | SamplerCmd::Unpause) => {
                    (reset, next) = (true, Instant::now());
                }
                Some(SamplerCmd::ClockChanged) => reset = true,
                Some(SamplerCmd::Pause { .. }) => {
                    self.net = Trace::new(Some("net")); // ends the trace session
                    self.by_dev.stop();
                    self.frames.stop(&self.shared, false);
                    self.idle = self.engine.procs.clone();
                    self.alerts.rest(&self.shared);
                }
                None => {
                    match stand.paused {
                        Some(_) => self.watch_only(),
                        None => self.tick(std::mem::take(&mut reset)),
                    }
                    _ticks += 1;
                    next = next_tick(next, Instant::now(), wall_now());
                }
            }
        }
        // Stop order: the trace session ends here, before the writer is told to stop.
        drop(self.net.trace.take());
        self.by_dev.stop();
        self.frames.stop(&self.shared, true);
        self.probe.stop();
        self.sensors.stop();
        // What runs now was seen until now.
        if let (Some(w), false) = (&self.writer, self.running.is_empty()) {
            let _ = w.send(WriterMsg::Ended(self.running.drain().collect()));
        }
        #[cfg(test)]
        self.shared.hooks.report("sampler", _ticks);
    }

    fn send(&self, msg: WriterMsg) {
        if let Some(w) = &self.writer {
            let _ = w.send(msg);
        }
    }

    /// A paused second with `pause_rules` on: the process list and the app rules, nothing else.
    fn watch_only(&mut self) {
        let Ok(procs) = self.snap.take() else {
            return;
        };
        self.started.clear();
        for p in procs {
            self.idle.entry(p.key).or_insert_with(|| {
                let path = open(p).0; // before the lock: the window may want it
                let app = lock(&self.shared.apps).intern(&path);
                self.started.push((p.key, app));
                app
            });
        }
        let live: HashSet<ProcKey> = procs.iter().map(|p| p.key).collect();
        self.idle.retain(|k, _| live.contains(k));
        self.watch
            .tick(&self.shared, procs, &self.idle, &[], &self.started);
    }

    fn tick(&mut self, reset: bool) {
        let mono = self.start.elapsed().as_secs_f64();
        let wall = wall_now();
        let prev_time = self.snap.time();
        let taken = self.snap.take().is_ok();
        let procs = taken.then(|| self.snap.procs());

        let mut changed = false;
        self.started.clear();
        if let Some(procs) = procs {
            for p in procs {
                if !self.engine.procs.contains_key(&p.key) {
                    let (path, handle, gui) = open(p);
                    if let Some(h) = handle {
                        self.handles.insert(p.key, h);
                    }
                    self.fresh.push((p.key, path, gui));
                }
            }
            if !self.fresh.is_empty() {
                changed = true;
                let mut apps = lock(&self.shared.apps);
                for (key, path, gui) in self.fresh.drain(..) {
                    let app = apps.intern(&path);
                    apps.set_gui(app, gui);
                    self.engine.procs.insert(key, app);
                    self.started.push((key, app));
                }
                // `announce` names every app that starts, new or not.
                apps.take_new();
            }
        }
        self.dirty |= changed;
        let list = std::mem::take(&mut self.dirty).then(|| {
            let all = self.handles.iter().map(|(k, h)| (*k, h.clone()));
            all.collect::<HandleList>()
        });
        self.probe.request(list);
        self.sensors.request();

        let sys = self.sys.read();
        let net = self.net.drain(&self.shared);
        let probe_ok = self.probe.take(&mut self.out);
        let sensed = self.sensors.take();
        let gen = self.shared.dev_gen.load(Relaxed);
        if gen != self.dev_seen {
            self.dev_seen = gen;
            let live = lock(&self.shared.live);
            let devs = live.details.devices.iter();
            self.engine.devs = devs.map(|d| (d.kind, d.key.clone(), d.id)).collect();
        }
        // Before `Engine::tick`, which forgets the processes that have ended.
        let probed = probe_ok.then_some(&self.out);
        let (apps, devs) = (&self.engine.procs, &self.engine.devs);
        let threads = (&self.snap, procs);
        let uses = (self.by_dev).tick(&self.shared, threads, apps, probed, devs);
        self.engine.more = self.shared.want_procs.load(Relaxed);
        let frames = self.frames.tick(&self.shared, &self.engine.procs);
        let mut row = self.engine.tick(&Input {
            mono,
            wall,
            reset,
            snap: procs.map(|p| (p, prev_time)),
            sys: &sys,
            probe: probe_ok.then_some(&self.out),
            net: net.as_deref(),
            sensors: sensed.as_ref(),
            frames,
        });
        if let Some(row) = &mut row {
            row.by_dev = pack::encode_use(&uses);
        }
        // Without it these are the values of another second.
        let cur = if self.engine.listed {
            &self.engine.cur[..]
        } else {
            &[]
        };
        if let Some(procs) = procs {
            let apps = &self.engine.procs;
            self.watch
                .tick(&self.shared, procs, apps, cur, &self.started);
        }
        if let Some(row) = &row {
            self.slow.tick(&self.shared, row.t, &row.sys, &row.dev, cur);
            let now = alerts::Now {
                t: row.t,
                cores: self.engine.cores,
                sys: &row.sys,
                dev: &row.dev,
                cur,
                apps: &self.engine.procs,
                procs: &self.engine.proc_now,
                net: net.is_some(),
            };
            let gpu = probe_ok && self.out.procs_known;
            self.frames.second(&self.shared, &now, gpu);
            self.alerts.tick(&self.shared, &now);
        }

        if self.engine.exited {
            changed = true;
            self.dirty = true;
            let procs = &self.engine.procs;
            self.handles.retain(|k, _| procs.contains_key(k));
        }
        if changed {
            self.announce();
        }
        if probe_ok {
            self.ask_devices();
        }
        let cores = self.shared.want_cores.load(Relaxed);
        let cores = cores.then(|| self.sys.read_cores()).flatten();
        let minute = (mono / 60.0) as u64;
        if self.minute != Some(minute) {
            self.minute = Some(minute);
            self.mhz = cpu_mhz();
        }

        let page_files = pagefile::in_use();

        let steady = &self.shared.steady;
        let ready = match steady.want_ready.load(Relaxed) {
            true => self.snap.ready(),
            false => 0,
        };
        let full = self.out.disks.iter().filter(|d| d.active >= Some(9500));
        let slow = full.filter_map(|d| d.response_us).max();
        steady.sampled(ready, slow.filter(|_| probe_ok));

        self.exits |= self.engine.exited;
        let ended = self.engine.listed && std::mem::take(&mut self.exits);
        if ended {
            let before = lock(&self.shared.live).proc_now.clone();
            keep_gone(&mut self.gone, &before, &self.engine.proc_now);
        }

        // Everything that allocates or calls the system is done; the lock covers moves only.
        let for_ring = row.clone();
        let dropped;
        {
            let mut live = lock(&self.shared.live);
            let live = &mut *live;
            if let Some(r) = for_ring {
                live.ring.push_back(r);
            }
            dropped = (live.ring.len() > RING).then(|| live.ring.pop_front());
            if self.engine.listed {
                std::mem::swap(&mut live.now, &mut self.engine.cur);
                std::mem::swap(&mut live.proc_now, &mut self.engine.proc_now);
                if ended {
                    live.gone.clone_from(&self.gone);
                }
            }
            if row.is_some() {
                live.sys_now.clone_from(&self.engine.sys);
            }
            if changed {
                live.procs.clone_from(&self.engine.procs);
                live.unknown.gpu_apps.clone_from(&self.blind);
            }
            live.unknown.net = net.is_none();
            live.unknown.gpu = !(probe_ok && self.out.procs_known);
            live.unknown.disks_busy = self.by_dev.busy;
            live.unknown.energy = self.engine.sys.v[S_E_CPU].is_none();
            let d = &mut live.details;
            d.uptime_s = sys.uptime_s;
            d.cpu_mhz = self.mhz;
            d.mem_reserved_kb = sys.mem_reserved_kb;
            d.mem_cached_kb = sys.mem_cached_kb;
            d.page_files = page_files;
            let watts = self.engine.sys.v[S_E_GPU].is_some();
            let share = sensed.as_ref().and_then(|s| s.gpu_pct);
            d.gpu_power_pct = share.filter(|_| !watts);
            if probe_ok {
                d.disk_response_us = self.out.disks.iter().filter_map(|x| x.response_us).max();
                let gpu = self.out.gpus.first();
                set_text(&mut d.gpu_name, gpu.map(|g| &g.name));
                set_text(&mut d.gpu_driver, gpu.map(|g| &g.driver));
            }
            match cores {
                Some(c) => d.cores = c,
                None => d.cores.clear(),
            }
        }
        drop(dropped);

        if let Some(row) = row {
            self.send(WriterMsg::Row(row));
        }
        self.shared.post(WM_TICK);
    }

    /// Tells the writer which apps have their first process, so it can look at the file again:
    /// a program that updated itself in place keeps its path. Also tells it which apps have none
    /// any more. Called when processes came or went.
    fn announce(&mut self) {
        self.seen.clear();
        self.seen.extend(self.engine.procs.values().copied());
        let mut started = Vec::new();
        if self.seen.iter().any(|a| !self.running.contains(a)) {
            let apps = lock(&self.shared.apps);
            for id in self.seen.difference(&self.running) {
                if let Some(m) = apps.meta(*id) {
                    started.push((*id, m.path.clone()));
                }
            }
        }
        let ended: Vec<u32> = self.running.difference(&self.seen).copied().collect();
        if !ended.is_empty() {
            self.send(WriterMsg::Ended(ended));
        }
        std::mem::swap(&mut self.running, &mut self.seen);
        for (id, path) in started {
            self.send(WriterMsg::NewApp { id, path });
        }
        self.blind.clear();
        for (key, app) in &self.engine.procs {
            if !self.handles.contains_key(key) {
                self.blind.insert(*app);
            }
        }
    }

    /// Asks the writer, which owns the device table, for the ID of each device that has none.
    /// Until the answer is in `Details::devices` the device is left out of the rows.
    fn ask_devices(&mut self) {
        let disks = self.out.disks.iter().map(|d| (DEV_DISK, &d.key, &d.name));
        let gpus = self.out.gpus.iter().map(|g| (DEV_GPU, &g.key, &g.name));
        for (kind, key, name) in disks.chain(gpus) {
            let has = |d: &(u8, String, u32)| d.0 == kind && d.1 == *key;
            let asked = |d: &(u8, String)| d.0 == kind && d.1 == *key;
            if !self.engine.devs.iter().any(has) && !self.asked.iter().any(asked) {
                self.asked.push((kind, key.clone()));
                if let Some(w) = &self.writer {
                    let _ = w.send(WriterMsg::Device {
                        kind,
                        key: key.clone(),
                        name: name.clone(),
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rollup::reconstruct;

    const SEC: i64 = 10_000_000;

    fn proc(pid: u32, start: i64, cpu_ms: u64) -> ProcRaw {
        ProcRaw {
            key: ProcKey { pid, start },
            parent: 0,
            image: format!("p{pid}"),
            cpu_100ns: cpu_ms * 10_000,
            mem_kb: 1000,
            read: Some(0),
            write: Some(0),
            threads: 2,
            handles: 5,
            base_priority: 8,
        }
    }

    /// An engine with 4 processors where each process is its own app, numbered `apps[i].1`.
    struct Rig {
        e: Engine,
        mono: f64,
        wall: f64,
        snap_time: i64,
        frames: Option<frames::Sec>,
    }

    impl Rig {
        fn new() -> Rig {
            Rig {
                e: Engine {
                    cores: 4,
                    ..Engine::default()
                },
                mono: 50.0,
                wall: 1_000_000.0,
                snap_time: 0,
                frames: None,
            }
        }

        /// One tick a second later. `procs` pairs each process with its app; `None` is a failed snapshot.
        fn tick(
            &mut self,
            procs: Option<&[(ProcRaw, u32)]>,
            net: Option<&[(u32, u64, u64)]>,
        ) -> Option<Row> {
            self.step(1.0, 1.0, procs, net)
        }

        fn step(
            &mut self,
            mono: f64,
            wall: f64,
            procs: Option<&[(ProcRaw, u32)]>,
            net: Option<&[(u32, u64, u64)]>,
        ) -> Option<Row> {
            self.mono += mono;
            self.wall += wall;
            let raw: Option<Vec<ProcRaw>> =
                procs.map(|p| p.iter().map(|(r, _)| r.clone()).collect());
            for (r, app) in procs.unwrap_or(&[]) {
                self.e.procs.entry(r.key).or_insert(*app);
            }
            let prev_time = self.snap_time;
            if raw.is_some() {
                // As `Snapshot::time`: it moves only with a good snapshot.
                self.snap_time = (self.wall * 1e7) as i64;
            }
            self.e.tick(&Input {
                mono: self.mono,
                wall: self.wall,
                reset: false,
                snap: raw.as_deref().map(|r| (r, prev_time)),
                sys: &SysRaw {
                    cpu: Some(100),
                    ..SysRaw::default()
                },
                probe: None,
                net,
                sensors: None,
                frames: self.frames,
            })
        }
    }

    #[test]
    fn the_frames_of_a_game_are_written_to_its_app() {
        let mut rig = Rig::new();
        let procs = [(proc(100, 1, 10), 7)];
        rig.tick(Some(&procs), None);
        let sec = |app| frames::Sec {
            app,
            frames: 60,
            us: 500_000,
            slow_us: 30_000,
        };
        rig.frames = Some(sec(7));
        let row = rig.tick(Some(&procs), None).unwrap();
        assert_eq!(field(&row, 7, A_FRAMES), Some(60));
        assert_eq!(field(&row, 7, A_FRAME_US), Some(500_000));
        assert_eq!(field(&row, 7, A_SLOW_US), Some(15_000));
        // Of an app without a process: dropped. Not measured is left out, not 0.
        rig.frames = Some(sec(8));
        let row = rig.tick(Some(&procs), None).unwrap();
        assert_eq!(field(&row, 7, A_FRAMES), None);
    }

    fn apps(row: &Row) -> (bool, Vec<Entry>) {
        pack::decode(&row.apps).expect("readable app list")
    }

    fn field(row: &Row, app: u32, f: usize) -> Option<u64> {
        let e = apps(row).1.into_iter().find(|e| e.id == app)?;
        (e.mask >> f & 1 == 1).then_some(e.v[f])
    }

    /// Such a copy stayed in the process list, and its file locked, until this program ended.
    #[test]
    fn the_copy_of_a_program_is_not_held() {
        let mut snap = Snapshot::default();
        let procs = snap.take().unwrap();
        let me = procs.iter().find(|p| p.key.pid == std::process::id());
        let mut me = me.unwrap().clone();
        let (path, handle, _) = open(&me);
        assert!(handle.is_some());
        me.threads = 0;
        let copy = open(&me);
        assert!(copy.0 == path && copy.1.is_none());
    }

    #[test]
    fn every_process_is_listed_with_its_app_and_the_list_is_reused() {
        let mut r = Rig::new();
        let mut a = proc(10, 1, 0);
        a.parent = 4;
        let procs = |cpu| {
            let mut a = a.clone();
            a.cpu_100ns = cpu;
            [(a, 7), (proc(20, 1, 0), 7)]
        };
        r.tick(Some(&procs(0)), None);
        // One of 4 processors for the whole second.
        r.tick(Some(&procs(SEC as u64)), None);
        let now = |pid, parent, cpu| ProcNow {
            key: ProcKey { pid, start: 1 },
            parent,
            app: 7,
            cpu,
            mem_kb: 1000,
            more: None,
        };
        assert_eq!(r.e.proc_now, [now(10, 4, 2500), now(20, 0, 0)]);
        let at = r.e.proc_now.as_ptr();
        r.tick(Some(&procs(SEC as u64)), None);
        assert_eq!(r.e.proc_now.len(), 2);
        assert_eq!(r.e.proc_now.as_ptr(), at);
    }

    #[test]
    fn tick_time_cases() {
        assert_eq!(tick_time(100.4, 99), TickTime::Normal(100));
        assert_eq!(tick_time(100.4, 100), TickTime::Normal(101));
        assert_eq!(tick_time(99.2, 100), TickTime::Normal(101));
        assert_eq!(tick_time(98.0, 100), TickTime::Back(98));
    }

    #[test]
    fn sleep_and_pause_end_on_their_own() {
        use SamplerCmd::*;
        let after = |cmds: &[SamplerCmd]| {
            let mut s = Stand::default();
            cmds.iter().for_each(|c| s.take(c));
            (s.asleep, s.paused)
        };
        let pause = || Pause { watch: true };
        assert_eq!(after(&[pause(), Suspend, Resume]), (false, Some(true)));
        assert_eq!(after(&[Suspend, Unpause, Resume]), (false, None));
        assert_eq!(after(&[pause(), Suspend, Unpause]), (true, None));
    }

    /// Needs the trace session, so administrator rights.
    #[test]
    #[ignore = "needs admin"]
    fn admin_pause_stops_trace() {
        let listed = || {
            std::process::Command::new("logman")
                .args(["query", "TaskControl-Test-Kernel", "-ets"])
                .output()
                .expect("logman runs")
                .status
                .success()
        };
        let shared = Shared::new(None);
        let (tx, rows) = channel();
        let _ = shared.writer.set(tx);
        let (cmd, cmds) = channel();
        let thread = spawn(Ctx { shared, cmds });
        let row_within = |time: Duration| {
            let until = Instant::now() + time;
            loop {
                let left = until.saturating_duration_since(Instant::now());
                match rows.recv_timeout(left) {
                    Ok(WriterMsg::Row(r)) => return Some(r.t),
                    Ok(_) => {}
                    Err(_) => return None,
                }
            }
        };
        let before = row_within(Duration::from_secs(5)).expect("a row");
        assert!(listed());
        cmd.send(SamplerCmd::Pause { watch: true }).unwrap();
        while row_within(Duration::from_millis(100)).is_some() {}
        assert_eq!(row_within(Duration::from_secs(3)), None);
        assert!(!listed());
        cmd.send(SamplerCmd::Unpause).unwrap();
        let after = row_within(Duration::from_secs(5)).expect("rows go on");
        assert!(after - before >= 3, "a gap");
        cmd.send(SamplerCmd::Stop).unwrap();
        thread.join().unwrap();
    }

    #[test]
    fn needs_reset_cases() {
        assert!(!needs_reset(1.0, 1.0));
        assert!(needs_reset(3.5, 3.5));
        assert!(needs_reset(1.0, 3600.0));
        assert!(needs_reset(1.0, -30.0));
    }

    #[test]
    fn ticks_move_onto_whole_seconds_and_stay_there() {
        let now = Instant::now();
        let ms = Duration::from_millis;
        // On time and on the second: the monotonic schedule is kept.
        assert_eq!(next_tick(now, now + ms(5), 10.005), now + ms(1000));
        // 0.4 s off: moved to the next whole second.
        assert_eq!(next_tick(now, now, 10.4), now + ms(600));
        // Late by 0.6 s: the second that is 0.4 s away is skipped, so no two ticks round alike.
        assert_eq!(next_tick(now - ms(600), now, 10.6), now + ms(1400));
    }

    #[test]
    fn first_tick_is_a_baseline_and_the_next_row_is_full() {
        let mut r = Rig::new();
        let p = [(proc(10, 1, 5000), 7)];
        assert!(r.tick(Some(&p), None).is_none());
        let p = [(proc(10, 1, 5400), 7)];
        let row = r.tick(Some(&p), None).unwrap();
        assert_eq!(row.t, 1_000_001);
        assert!(apps(&row).0);
        // 0.4 s of CPU time in 1 s on 4 processors. The 5 s before the baseline are not counted.
        assert_eq!(field(&row, 7, A_CPU), Some(1000));
        assert_eq!(row.sys.v[S_PROCS], Some(1));
        assert_eq!(row.sys.v[S_THREADS], Some(2));
        // No probe result and no trace: unknown, not zero.
        assert_eq!(row.sys.v[S_DISK_R], None);
        assert_eq!(row.sys.v[S_GPU], None);
        assert_eq!(field(&row, 7, A_NET_RX), None);
    }

    #[test]
    fn failed_snapshot_between_two_good_ones() {
        let mut r = Rig::new();
        r.tick(Some(&[(proc(10, 1, 0), 7)]), None);
        let a = r.tick(Some(&[(proc(10, 1, 400), 7)]), None).unwrap();
        let b = r.tick(None, None).unwrap();
        let c = r.tick(Some(&[(proc(10, 1, 1200), 7)]), None).unwrap();
        assert_eq!((a.t + 1, b.t + 1), (b.t, c.t));

        // The failed second keeps its system values but says nothing about apps or processes.
        assert_eq!(b.sys.v[S_CPU], Some(100));
        assert_eq!(b.sys.v[S_PROCS], None);
        assert!(pack::decode(&b.apps).is_err());

        // 0.8 s of CPU time over the 2 s since the last good snapshot, not over 1 s.
        assert!(apps(&c).0, "the row after a failed snapshot is full");
        assert_eq!(field(&c, 7, A_CPU), Some(1000));
        // History reads the failed second as "no list", and the app is back in the next.
        let lists = reconstruct(&[a, b, c], true);
        assert_eq!((lists[0].len(), lists[1].len(), lists[2].len()), (1, 0, 1));
    }

    #[test]
    fn process_that_starts_and_ends_within_a_second() {
        let mut r = Rig::new();
        let stay = (proc(10, 1, 0), 7);
        r.tick(Some(std::slice::from_ref(&stay)), None);
        r.tick(Some(std::slice::from_ref(&stay)), None);

        // Never in a snapshot: only its network bytes show that process 99 existed.
        let row = r
            .tick(Some(std::slice::from_ref(&stay)), Some(&[(99, 500, 700)]))
            .unwrap();
        let (_, list) = apps(&row);
        assert!(list.iter().all(|e| e.id == 7), "{list:?}");
        assert_eq!(field(&row, 7, A_NET_RX), None);
        assert_eq!(r.e.procs.len(), 1);

        // In exactly one snapshot: it started inside the interval, so all its CPU time counts.
        let start = (r.wall * 1e7) as i64 + SEC / 2;
        let short = (proc(20, start, 200), 8);
        let row = r.tick(Some(&[stay.clone(), short]), None).unwrap();
        assert_eq!(field(&row, 8, A_CPU), Some(500));
        assert_eq!(field(&row, 8, A_PROCS), Some(1));
        assert!(r.e.listed);

        // Gone again: one exit marker, and nothing of it is kept.
        let row = r.tick(Some(std::slice::from_ref(&stay)), None).unwrap();
        assert_eq!(field(&row, 8, A_PROCS), Some(0));
        assert!(r.e.exited);
        assert_eq!(r.e.procs.len(), 1);
        let row = r.tick(Some(std::slice::from_ref(&stay)), None).unwrap();
        assert!(apps(&row).1.iter().all(|e| e.id != 8));
    }

    #[test]
    fn the_values_of_each_process_are_there_only_when_wanted() {
        let mut r = Rig::new();
        let procs = |cpu, read| {
            let mut a = proc(10, 1, cpu);
            a.read = Some(read);
            [(a, 7), (proc(20, 1, 0), 7)]
        };
        r.tick(Some(&procs(0, 0)), None);
        r.tick(Some(&procs(400, 500)), None);
        assert!(r.e.proc_now.iter().all(|p| p.more.is_none()));
        r.e.more = true;
        let net = [(10, 300, 20), (20, 1, 2)];
        let row = r.tick(Some(&procs(800, 4500)), Some(&net)).unwrap();
        let more: Vec<ProcMore> = r.e.proc_now.iter().map(|p| p.more.unwrap()).collect();
        assert_eq!((more[0].rx, more[0].tx, more[0].read), (300, 20, 4000));
        assert_eq!((more[0].threads, more[0].handles), (2, 5));
        // The app is the sum of them.
        let sum = |f: fn(&ProcMore) -> u64| more.iter().map(f).sum::<u64>();
        assert_eq!(field(&row, 7, A_NET_RX), Some(sum(|m| m.rx)));
        assert_eq!(field(&row, 7, A_DISK_R), Some(sum(|m| m.read)));
        assert_eq!(field(&row, 7, A_CPU), Some(sum(|m| m.cpu) / 1000));
    }

    #[test]
    fn id_reused_by_another_program() {
        let mut r = Rig::new();
        r.tick(Some(&[(proc(10, 1, 9000), 7)]), None);
        r.tick(Some(&[(proc(10, 1, 9000), 7)]), None);

        // Process ID 10 now belongs to a program that started inside the interval.
        let start = (r.wall * 1e7) as i64 + SEC / 2;
        let other = [(proc(10, start, 400), 8)];
        let row = r.tick(Some(&other), Some(&[(10, 300, 0)])).unwrap();
        // The old program is gone, and none of its 9 s of CPU time is taken for the new one's.
        assert_eq!(field(&row, 7, A_PROCS), Some(0));
        assert_eq!(field(&row, 7, A_CPU), None);
        assert_eq!(field(&row, 8, A_CPU), Some(1000));
        // Bytes counted under the ID go to the program that holds it now.
        assert_eq!(field(&row, 8, A_NET_RX), Some(300));
        assert!(r.e.exited);
        let old = ProcKey { pid: 10, start: 1 };
        assert!(!r.e.procs.contains_key(&old));
        assert_eq!(r.e.procs.len(), 1);
    }

    #[test]
    fn clock_set_back_and_forward() {
        let mut r = Rig::new();
        let p = |cpu| [(proc(10, 1, cpu), 7)];
        r.tick(Some(&p(0)), None);
        let a = r.tick(Some(&p(400)), None).unwrap();

        // One hour forward: no row for that tick, then a full one under the new time.
        assert!(r.step(1.0, 3601.0, Some(&p(800)), None).is_none());
        let b = r.tick(Some(&p(1200)), None).unwrap();
        assert_eq!(b.t, a.t + 3602);
        assert!(apps(&b).0);
        // Rates follow the monotonic clock: 0.4 s of CPU time in 1 s, whatever the wall clock did.
        assert_eq!(field(&b, 7, A_CPU), Some(1000));

        // Two hours back: the same. The rows that follow overwrite the overlap one by one.
        assert!(r.step(1.0, -7199.0, Some(&p(1600)), None).is_none());
        let c = r.tick(Some(&p(2000)), None).unwrap();
        assert_eq!(c.t, b.t - 7198);
        assert!(apps(&c).0);
        assert_eq!(field(&c, 7, A_CPU), Some(1000));
        let d = r.tick(Some(&p(2000)), None).unwrap();
        assert_eq!(d.t, c.t + 1);

        // A stall of 5 s with a steady clock is a gap, not one row holding 5 s of use.
        assert!(r.step(5.0, 5.0, Some(&p(9000)), None).is_none());
        let e = r.tick(Some(&p(9400)), None).unwrap();
        assert_eq!(field(&e, 7, A_CPU), Some(1000));
    }

    #[test]
    fn device_list_is_complete_and_unknown_without_a_probe_result() {
        let mut r = Rig::new();
        r.e.devs = vec![(DEV_DISK, "d1".into(), 3), (DEV_DISK, "d2".into(), 4)];
        let disk = |key: &str, read| DiskRaw {
            key: key.into(),
            name: key.into(),
            read,
            write: 0,
            active: Some(0),
            response_us: None,
        };
        let out = ProbeOut {
            disks: vec![disk("d1", 4096), disk("d2", 0), disk("new", 1)],
            ..ProbeOut::default()
        };
        r.e.sys = SysVals::default();
        let sensed = sensors::Out {
            temps: vec![(DEV_DISK, "d2".into(), 385), (DEV_GPU, "d1".into(), 600)],
            ..Default::default()
        };
        let dev = r.e.devices(Some(&out), Some(&sensed));
        let (full, list) = pack::decode(&dev).unwrap();
        // The idle disk is listed too. The one without an ID waits for the writer's answer.
        assert!(full);
        assert_eq!(list.iter().map(|e| e.id).collect::<Vec<_>>(), [3, 4]);
        // The temperature of another device is not taken for this one's.
        assert_eq!(list[0].mask >> D_TEMP & 1, 0);
        assert_eq!(list[1].v[D_TEMP], 385);
        assert_eq!(r.e.sys.v[S_DISK_R], Some(4097));
        assert_eq!(r.e.sys.v[S_GPU], None);

        r.e.sys = SysVals::default();
        let (_, list) = pack::decode(&r.e.devices(None, None)).unwrap();
        assert!(list.is_empty());
        assert_eq!(r.e.sys.v[S_DISK_R], None);
    }

    /// The real threads, without admin rights: a hanging probe thread costs disks and GPUs, and
    /// nothing else. Stopping does not wait for it.
    #[test]
    fn probe_thread_hangs_rows_continue() {
        crate::recorder::in_child("sample::tests::child_probe_hang");
    }

    #[test]
    #[ignore = "run in a child process by probe_thread_hangs_rows_continue"]
    fn child_probe_hang() {
        let shared = Shared::new(None);
        let (tx, rows) = channel();
        let _ = shared.writer.set(tx);
        let (cmd, cmds) = channel();
        let thread = spawn(Ctx {
            shared: shared.clone(),
            cmds,
        });
        let next_row = || loop {
            match rows.recv_timeout(Duration::from_secs(5)) {
                Ok(WriterMsg::Row(r)) => return r,
                Ok(_) => {}
                Err(e) => panic!("no row within 5 s: {e}"),
            }
        };
        let first = next_row();
        assert!(first.sys.v[S_PROCS].unwrap() > 3);
        assert!(lock(&shared.live).now.len() > 1);
        let me = std::process::id();
        assert!(lock(&shared.live)
            .proc_now
            .iter()
            .any(|p| p.key.pid == me && p.parent != 0 && p.mem_kb > 0));

        shared.hooks.probe_hang.store(true, Relaxed);
        // Results read before the hang may still be used for up to two rows.
        for _ in 0..4 {
            next_row();
        }
        let mut last = next_row();
        for _ in 0..2 {
            let row = next_row();
            // On a PC with every processor busy a tick may be late, but not by a new baseline.
            assert!(
                (last.t + 1..=last.t + 3).contains(&row.t),
                "{}",
                row.t - last.t
            );
            assert!(row.sys.v[S_CPU].is_some());
            assert_eq!(row.sys.v[S_DISK_R], None);
            assert_eq!(row.sys.v[S_GPU], None);
            assert!(pack::decode(&row.dev).unwrap().1.is_empty());
            last = row;
        }
        assert!(lock(&shared.live).unknown.gpu);

        let begun = Instant::now();
        cmd.send(SamplerCmd::Stop).unwrap();
        thread.join().unwrap();
        assert!(begun.elapsed() < Duration::from_secs(2));
        shared.hooks.probe_hang.store(false, Relaxed);
    }
}
