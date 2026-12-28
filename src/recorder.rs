//! Joins sampler output into rows, the live ring, and the writer thread. T9.
//!
//! The writer thread owns the only database connection and never waits on anything but its
//! channel: the file is opened by a helper thread, and file names and stamps are read by another,
//! because both can take seconds. Their results come back as messages.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, ErrorCode, OpenFlags};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_MODE_BACKGROUND_END,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::ai;
use crate::alerts;
use crate::apps::{self, Registry};
use crate::block;
use crate::control;
use crate::db::{self, AppRow, Db, OpenOutcome};
use crate::events;
use crate::facts::{self, Facts};
use crate::frames;
use crate::freeze;
use crate::lang;
use crate::links;
use crate::model::{Entry, Level, Measure, ProcKey, ProcNow, Row, SysVals};
use crate::place::Place;
use crate::sample::{self, SamplerCmd};
use crate::sensors;
use crate::steady;
use crate::stutter;
use crate::system::{self, pagefile};
use crate::totals;
use crate::ui::graph::Pt;
use crate::ui::{fmt, WM_NOTICE, WM_QUERY_DONE, WM_SETTINGS, WM_TICK};
use crate::uninstall;
use crate::update;

/// Until a file that could not be read is tried again.
const AGAIN: Duration = Duration::from_secs(600);
/// Rows are committed this often, so a crash loses about this much.
const COMMIT: Duration = Duration::from_secs(10);
/// The same while the PC is overloaded.
const COMMIT_LATE: Duration = Duration::from_secs(60);
/// Most rows kept while they cannot be written: one hour.
const MAX_ROWS: usize = 3600;
/// How long a stop waits for the control thread.
const CONTROL_WAIT: Duration = Duration::from_millis(500);
/// `kind` of the device rows that only hold an ID free after a recovery.
const DEV_SPARE: u8 = 255;

/// Locks without giving up on a poisoned mutex: what it guards is plain data that stays usable.
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn unix_now() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |d| d.as_secs() as i64)
}

// `kind` values of `DeviceInfo` and of the `device` table.
pub const DEV_DISK: u8 = 0;
pub const DEV_GPU: u8 = 1;
/// A volume: the key is its GUID path, the name as in `C: Windows`. Only for the table `space`.
pub const DEV_VOLUME: u8 = 2;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DeviceInfo {
    /// ID in the `device` table and in the packed `dev` list.
    pub id: u32,
    pub kind: u8,
    /// Stable key of the device, as `DiskRaw::key` and `GpuRaw::key`.
    pub key: String,
    pub name: String,
}

/// Live values that are shown but not stored.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Details {
    pub uptime_s: Option<u64>,
    pub cpu_mhz: Option<u32>,
    pub mem_reserved_kb: Option<u64>,
    pub mem_cached_kb: Option<u64>,
    /// The page files in use. Not in the history. `None`: Windows does not say.
    pub page_files: Option<Vec<pagefile::File>>,
    pub disk_response_us: Option<u64>,
    pub gpu_name: Option<String>,
    pub gpu_driver: Option<String>,
    /// 0.1 % of the GPU's power limit. Only while its watts are not known.
    pub gpu_power_pct: Option<u32>,
    /// Every device seen in this run that has an ID. Kept by the writer thread.
    pub devices: Vec<DeviceInfo>,
    /// Use per logical processor in 0.01%. Filled only while `Shared::want_cores` is set.
    pub cores: Vec<u16>,
}

/// Per-app values that could not be read at the last tick. They are left out of `Live::now` and
/// of the row, where a missing value reads as zero, so anything showing them must look here first.
///
/// shortcut: stored rows cannot say this; the packed format has no "unknown" for an app field.
/// Give it a field bit when history must tell unknown from zero.
#[derive(Default)]
pub struct Unknown {
    /// Network bytes of every app: no trace, or Windows dropped events.
    pub net: bool,
    /// GPU use and VRAM of every app: no answer from the graphics kernel in time.
    pub gpu: bool,
    /// Apps with a process that may not be asked about its GPU use.
    pub gpu_apps: HashSet<u32>,
    /// Which app uses which disk: there is too much disk activity to tell.
    pub disks_busy: bool,
    /// Energy of every app: the watts of the CPU are not known.
    pub energy: bool,
}

#[derive(Default)]
pub struct Live {
    /// Last 330 S1 rows, in the same packed form as the database.
    pub ring: VecDeque<Row>,
    pub now: Vec<Entry>,
    pub sys_now: SysVals,
    pub details: Details,
    /// Running process to app ID.
    pub procs: HashMap<ProcKey, u32>,
    /// The same processes with their parent and load.
    pub proc_now: Vec<ProcNow>,
    /// Those that have ended and that a running one came from: see `model::keep_gone`.
    pub gone: Vec<ProcNow>,
    pub unknown: Unknown,
}

pub struct Shared {
    /// `None` when the data folder was refused: live view only, nothing is stored.
    pub data_dir: Option<PathBuf>,
    /// Where the data should be, and why it is not used if it is not. Set once, at the start.
    pub place: OnceLock<Place>,
    pub live: Mutex<Live>,
    pub apps: Mutex<Registry>,
    pub notices: Mutex<Vec<Notice>>,
    /// Query answers, each with its request ID. The UI takes them on `WM_QUERY_DONE`.
    pub replies: Mutex<Vec<(u64, Reply)>>,
    /// Controller window handle, 0 while there is none.
    pub ui_hwnd: AtomicIsize,
    pub recording: AtomicBool,
    /// Set while the per-core view is open.
    pub want_cores: AtomicBool,
    /// Set while the table of processes is seen: `ProcNow::more` is filled in.
    pub want_procs: AtomicBool,
    /// Set once by `spawn_writer`.
    pub writer: OnceLock<Sender<WriterMsg>>,
    /// Set once by whoever starts the sampler.
    pub sampler: OnceLock<Sender<SamplerCmd>>,
    /// Set once by `start`. Send with `control::ask` when an answer is wanted.
    pub control: OnceLock<Sender<control::Job>>,
    /// The same for a thread that only ends programs: see `control::ask`.
    pub ender: OnceLock<Sender<control::Job>>,
    /// Whether the PC is overloaded.
    pub steady: steady::State,
    /// Goes up whenever `Details::devices` changes.
    pub dev_gen: AtomicU32,
    /// What is in force. Written by the control thread, which then raises `rules_gen`.
    pub rules: Mutex<control::Rules>,
    pub rules_gen: AtomicU32,
    /// Last use per app, by `control::Activity`, in Unix seconds. 0 is never, `i64::MAX` is now.
    pub activity: Mutex<HashMap<u32, [i64; 4]>>,
    /// Apps with a window, as `list::Looker` last saw them. `None` before it has looked.
    pub windowed: Mutex<Option<HashSet<u32>>>,
    /// The windows it has seen, by the ID of their process.
    pub windows: Mutex<HashMap<u32, crate::apps::Shown>>,
    /// Events that have not been read, and a number that goes up whenever an event changes. Set
    /// by `events::store`.
    pub unread: AtomicU32,
    pub events_gen: AtomicU32,
    /// Flags of the AI that wait for the user, and a number that goes up whenever a flag changes.
    pub flags_waiting: AtomicU32,
    pub flags_gen: AtomicU32,
    /// The same for the alerts of Task Control itself.
    pub alerts_waiting: AtomicU32,
    pub alerts_gen: AtomicU32,
    pub alerts: alerts::State,
    /// How AI access is doing. Set by `ai::follow` and its thread, which then raise `flags_gen`.
    pub ai_access: Mutex<ai::Access>,
    pub cpu_temp: Mutex<sensors::pawnio::State>,
    pub frames: Mutex<frames::Live>,
    /// `None` while no game is measured.
    pub play: Mutex<Option<frames::Play>>,
    pub known: frames::known::State,
    pub stutter: Mutex<stutter::State>,
    /// All of the table `meta` once the file is open, kept current by `WriterMsg::Setting`.
    /// `WM_SETTINGS` is posted after each change. What the database keeps there for itself is as
    /// it was when the file was opened: do not use it.
    pub settings: Mutex<HashMap<String, String>>,
    /// Whether the history could be opened. Set once, when that is known.
    pub history: OnceLock<bool>,
    /// A look for a new version, or its download.
    pub update: Mutex<update::State>,
    /// The user has paused recording: detectors and sensors stand still.
    pub paused: AtomicBool,
    /// The app that is being uninstalled. Changed by the thread "uninstall".
    pub uninstall: Mutex<Option<uninstall::Flow>>,
    /// How that thread is told to stop, and which flow is the present one.
    pub(crate) uninstall_ctl: uninstall::Ctl,
    /// Set at the end, and what wakes those in `wait_stop` and `wait_look`.
    ending: Mutex<Ending>,
    ended: Condvar,
    #[cfg(test)]
    pub hooks: Hooks,
}

#[derive(Default)]
struct Ending {
    end: bool,
    /// Look for updates now.
    look: bool,
}

/// SQL of another module, run on the writer thread outside of a transaction. `Db::conn` gives the
/// connection. The answer reaches whoever asked for one; a job without one returns `Reply::Done`.
///
/// While the file cannot be used the job is dropped without running, so the other end of a
/// channel inside it is told by the channel being closed.
pub type DbJob = Box<dyn FnOnce(&mut Db) -> rusqlite::Result<Reply> + Send>;

impl Shared {
    /// `data_dir` must be a folder this process may trust: `Guard::data_dir`, or a test's own.
    pub fn new(data_dir: Option<PathBuf>) -> Arc<Shared> {
        Arc::new(Shared {
            recording: AtomicBool::new(data_dir.is_some()),
            data_dir,
            place: OnceLock::new(),
            live: Mutex::default(),
            apps: Mutex::default(),
            notices: Mutex::default(),
            replies: Mutex::default(),
            ui_hwnd: AtomicIsize::new(0),
            want_cores: AtomicBool::new(false),
            want_procs: AtomicBool::new(false),
            writer: OnceLock::new(),
            sampler: OnceLock::new(),
            control: OnceLock::new(),
            ender: OnceLock::new(),
            steady: steady::State::default(),
            dev_gen: AtomicU32::new(0),
            rules: Mutex::default(),
            rules_gen: AtomicU32::new(0),
            activity: Mutex::default(),
            windowed: Mutex::default(),
            windows: Mutex::default(),
            unread: AtomicU32::new(0),
            events_gen: AtomicU32::new(0),
            flags_waiting: AtomicU32::new(0),
            flags_gen: AtomicU32::new(0),
            alerts_waiting: AtomicU32::new(0),
            alerts_gen: AtomicU32::new(0),
            alerts: alerts::State::default(),
            ai_access: Mutex::default(),
            cpu_temp: Mutex::default(),
            frames: Mutex::default(),
            play: Mutex::default(),
            known: Default::default(),
            stutter: Mutex::default(),
            settings: Mutex::default(),
            history: OnceLock::new(),
            update: Mutex::default(),
            paused: AtomicBool::new(false),
            uninstall: Mutex::default(),
            uninstall_ctl: Default::default(),
            ending: Mutex::default(),
            ended: Condvar::new(),
            #[cfg(test)]
            hooks: Hooks::default(),
        })
    }

    /// Stores a notice and tells the controller window.
    pub fn notify(&self, notice: Notice) {
        lock(&self.notices).push(notice);
        self.post(WM_NOTICE);
    }

    /// Posts `msg` to the controller window, if there is one.
    pub fn post(&self, msg: u32) {
        let hwnd = self.ui_hwnd.load(Relaxed);
        if hwnd != 0 {
            // SAFETY: posting to a window that is gone fails and does nothing else.
            let _ = unsafe { PostMessageW(Some(HWND(hwnd as _)), msg, WPARAM(0), LPARAM(0)) };
        }
    }

    /// A request ID that no other request of this process has. The top 8 bits are the owner, a
    /// number of the plan of phase 2, section 2.1.
    pub fn new_id(owner: u8) -> u64 {
        // Monitor and the window count their own requests from 1; these can never meet them.
        static NEXT: AtomicU64 = AtomicU64::new(1 << 40);
        u64::from(owner) << 56 | NEXT.fetch_add(1, Relaxed)
    }

    /// Asks the database and returns the request ID the answer will have. `None` when there is no
    /// writer.
    pub fn ask(&self, owner: u8, q: Query) -> Option<u64> {
        let id = Shared::new_id(owner);
        self.writer.get()?.send(WriterMsg::Query(q, id)).ok()?;
        Some(id)
    }

    /// The same with SQL of the caller's own. `Reply::Failed` while the file cannot be used.
    pub fn ask_db(&self, owner: u8, job: DbJob) -> Option<u64> {
        let id = Shared::new_id(owner);
        self.writer.get()?.send(WriterMsg::Db(job, id)).ok()?;
        Some(id)
    }

    /// Runs `job` with nobody waiting for the answer. It waits while the file is being opened.
    pub fn write_db(&self, job: DbJob) {
        if let Some(writer) = self.writer.get() {
            let _ = writer.send(WriterMsg::Db(job, 0));
        }
    }

    /// Hands an answer to the window.
    pub fn reply(&self, id: u64, reply: Reply) {
        lock(&self.replies).push((id, reply));
        self.post(WM_QUERY_DONE);
    }

    /// Runs `job` on a thread of its own and answers with what it returns. `id` is from `new_id`.
    pub fn work(self: &Arc<Self>, id: u64, job: impl FnOnce() -> Reply + Send + 'static) {
        let shared = self.clone();
        let run = move || shared.reply(id, job());
        let thread = std::thread::Builder::new().name("work".into()).spawn(run);
        if thread.is_err() {
            self.reply(id, Reply::Failed);
        }
    }

    /// For a thread that has nothing to do for a while: returns after `at_most`, or at once with
    /// true when the program ends.
    pub fn wait_stop(&self, at_most: Duration) -> bool {
        let wait = self
            .ended
            .wait_timeout_while(lock(&self.ending), at_most, |ending| !ending.end);
        wait.unwrap_or_else(PoisonError::into_inner).0.end
    }

    /// The same for the one thread that also looks for updates: `Some(true)` when it has to do that
    /// before the time is over, `None` when the program ends.
    pub(crate) fn wait_look(&self, at_most: Duration) -> Option<bool> {
        let wait = self
            .ended
            .wait_timeout_while(lock(&self.ending), at_most, |e| !e.end && !e.look);
        let mut ending = wait.unwrap_or_else(PoisonError::into_inner).0;
        let look = std::mem::take(&mut ending.look);
        (!ending.end).then_some(look)
    }

    pub(crate) fn look_now(&self) {
        lock(&self.ending).look = true;
        self.ended.notify_all();
    }

    /// Lets every `wait_stop` return true from now on.
    pub(crate) fn end(&self) {
        lock(&self.ending).end = true;
        self.ended.notify_all();
    }

    /// The settings in `settings` are others than before.
    fn settings_changed(&self) {
        let of = |key| lock(&self.settings).get(key).cloned().unwrap_or_default();
        fmt::set_fahrenheit(of("temp_unit") == "f");
        self.steady.full.store(of(steady::FULL) == "1", Relaxed);
        lang::choose(&of(lang::SETTING));
        self.post(WM_SETTINGS);
    }
}

/// The setting that says how far the setup at the first start has come: see `ui::welcome`. Files from
/// before there was one do not have it.
pub const SETUP: &str = "setup";
/// Of a file that has just been created. Nobody has seen the setup yet.
pub const SETUP_NEW: &str = "new";

/// What tests switch or read inside the threads.
#[cfg(test)]
#[derive(Default)]
pub struct Hooks {
    /// Free disk space to report instead of the real figure. 0 is off.
    pub free: std::sync::atomic::AtomicU64,
    /// The probe thread stands still while this is set.
    pub probe_hang: AtomicBool,
    /// (thread, CPU time used, rounds done), written by each thread as it ends.
    pub cpu: Mutex<Vec<(&'static str, Duration, u64)>>,
}

#[cfg(test)]
impl Hooks {
    pub fn report(&self, thread: &'static str, rounds: u64) {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::Threading::GetThreadTimes;
        let mut t = [FILETIME::default(); 4];
        let [a, b, kernel, user] = &mut t;
        if unsafe { GetThreadTimes(GetCurrentThread(), a, b, kernel, user) }.is_ok() {
            let ticks =
                |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
            let cpu = Duration::from_nanos((ticks(t[2]) + ticks(t[3])) * 100);
            lock(&self.cpu).push((thread, cpu, rounds));
        }
    }
}

/// A database read done on the writer thread. Each variant mirrors the `Db` function of the same name.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Query {
    Graph {
        level: Level,
        from: i64,
        to: i64,
        buckets: u32,
        measure: Measure,
        /// One device instead of the total. Disk and GPU only.
        device: Option<u32>,
    },
    Rows {
        level: Level,
        from: i64,
        to: i64,
        max_rows: u32,
    },
    /// What apps did with one device. The answer is `Reply::Rows`.
    DevRows {
        level: Level,
        from: i64,
        to: i64,
        device: u32,
        width: i64,
    },
    Moment {
        level: Level,
        t: i64,
    },
    Bounds,
    /// The same for the rows in which the measure has a value.
    BoundsOf {
        measure: Measure,
        device: Option<u32>,
    },
    /// `Db::get_setting`.
    Setting(String),
}

#[allow(clippy::large_enum_variant)] // as `WriterMsg`
#[derive(Clone, PartialEq, Debug)]
pub enum Reply {
    Graph(Vec<Pt>),
    /// The device whose temperature was the highest, `None` for the CPU, and its points.
    Hottest(Option<u32>, Vec<Pt>),
    Rows(Vec<Row>),
    Moment(Option<(Row, Vec<Entry>)>),
    Bounds([Option<(i64, i64)>; 3]),
    Setting(Option<String>),
    /// A job without an answer is through.
    Done,
    App(Box<control::Look>),
    Action(control::Report),
    Events(Vec<events::Stored>),
    Marks(Vec<events::Mark>),
    Power(Vec<sensors::split::PowerPt>),
    /// See `Db::graph_ways`.
    Ways([Vec<Pt>; 2]),
    Costs(sensors::split::Costs),
    System(system::Answer),
    Freeze(freeze::Answer),
    Links(Result<Vec<links::Link>, String>),
    Totals(totals::Totals),
    Frames(Vec<frames::Pt>),
    /// The query could not be answered.
    Failed,
}

// A row is 544 bytes and one is sent per second: moving it beats a heap allocation.
#[allow(clippy::large_enum_variant)]
pub enum WriterMsg {
    /// An app has its first process: a new app, or one that starts again. The writer stores the
    /// path and has the file looked at, for the name and for an update in place.
    NewApp {
        id: u32,
        path: String,
    },
    /// Apps whose last process has ended.
    Ended(Vec<u32>),
    /// Asks for the ID of a device. The answer appears in `Details::devices`.
    Device {
        kind: u8,
        key: String,
        name: String,
    },
    Row(Row),
    /// Query and its request ID.
    Query(Query, u64),
    /// SQL of another module and its request ID, 0 when nobody waits.
    Db(DbJob, u64),
    Setting(String, String),
    Flush,
    Stop,
    /// From the writer's own helper threads.
    #[doc(hidden)]
    Done(Done),
}

/// A helper thread's result. Only this module can make one.
pub struct Done(Inner);

enum Inner {
    Opened(rusqlite::Result<(Option<Db>, OpenOutcome)>),
    /// What was read from the file of an app. `None`: it is the one that is known.
    Facts(u32, Option<Box<Facts>>),
    FilesDone,
}

/// What is told about a new alert outside the page "Alerts".
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct NewAlert {
    pub id: i64,
    pub cause: alerts::Cause,
    pub title: String,
    pub text: String,
    pub app: Option<u32>,
    /// What is recommended.
    pub act: Option<alerts::Act>,
    /// So many others are new too.
    pub more: u32,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Notice {
    DbRecovered(PathBuf),
    DbTooNew(u32),
    /// The data folder is not under our control, so it is not used.
    FolderRefused(PathBuf),
    /// The chosen data folder cannot be reached, as when its drive is missing.
    FolderMissing(PathBuf),
    /// Others were given rights to the data folder. `place::repair` takes them away.
    FolderRights(PathBuf),
    /// The history file could not be opened or replaced. Nothing is stored; the live view works.
    DbOff,
    /// Rows could not be written for an hour and the newest ones are being dropped.
    RowsDropped,
    DiskLow,
    DiskOk,
    SourceOff(&'static str),
    HotkeyTaken,
    /// So many flags of the AI wait. Told once.
    Flags(u32),
    /// The worst of what Task Control itself has just found. Told once.
    Alert(Box<NewAlert>),
    /// The AI client of this name wants to look and has not been allowed yet.
    AiAsks(String),
    /// Something to tell once, as a tray notification and not as a banner.
    Say {
        title: String,
        text: String,
        warning: bool,
    },
}

/// The stored apps, read without changing the file. `None` if they cannot be read.
///
/// The sampler hands out app IDs from its first tick, before the file is open (which takes
/// seconds after an unclean stop), so the IDs already stored have to be known by then. The file
/// can be of an older version here, so this names only columns that version 1 has.
fn stored_apps(dir: &Path) -> Option<Vec<AppRow>> {
    // The name `db::open` uses. Not `exists`, which also says no when it cannot tell.
    let path = dir.join("history.db");
    if matches!(path.try_exists(), Ok(false)) {
        return Some(Vec::new());
    }
    let read = || {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let mut stmt = conn.prepare("SELECT id,path,name,publisher FROM app ORDER BY id")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        rows.collect::<rusqlite::Result<Vec<AppRow>>>()
    };
    read().ok()
}

/// Low CPU, disk and memory priority for the current thread until dropped.
struct Background;

impl Background {
    fn begin() -> Background {
        // SAFETY: plain call on the current thread. Failing leaves the priority as it is.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
        Background
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END) };
    }
}

enum Store {
    /// A helper thread is opening the file. Rows are buffered.
    Opening,
    Ready(Db),
    /// Live view only.
    Off,
}

struct Writer {
    shared: Arc<Shared>,
    tx: Sender<WriterMsg>,
    store: Store,
    /// Highest app ID read from the file before it was opened. `None`: the apps could not be read.
    preread: Option<u32>,
    rows: Vec<Row>,
    dropping: bool,
    disk_ok: bool,
    last_commit: Instant,
    /// The wall-clock minute of the last rollup.
    rolled: i64,
    /// Apps whose file is to be looked at, and whether the helper thread is at work.
    jobs: Vec<(u32, String)>,
    files_busy: bool,
    /// File size and modified time per app, of the file its facts are from.
    stamps: HashMap<u32, (u64, i64)>,
    /// Apps whose file could not be read, and when that was tried last. It may pass: a program can
    /// keep its file to itself for a while.
    again: HashMap<u32, Instant>,
    /// When apps were last seen, as far as it is not stored yet. Written once a minute and at a
    /// stop or flush, because some apps start and end every second.
    seen: HashMap<u32, i64>,
    seen_due: bool,
    /// Asked for while the file was being opened.
    devs: Vec<(u8, String, String)>,
    waiting: Vec<DbJob>,
}

pub(crate) fn answer(db: &Db, q: &Query) -> rusqlite::Result<Reply> {
    Ok(match *q {
        Query::Graph {
            level,
            from,
            to,
            buckets,
            measure,
            device,
        } => Reply::Graph(db.graph(level, from, to, buckets, measure, device)?),
        Query::Rows {
            level,
            from,
            to,
            max_rows,
        } => Reply::Rows(db.rows(level, from, to, max_rows)?),
        Query::DevRows {
            level,
            from,
            to,
            device,
            width,
        } => Reply::Rows(db.dev_rows(level, from, to, device, width)?),
        Query::Moment { level, t } => Reply::Moment(db.moment(level, t)?),
        Query::Bounds => Reply::Bounds(db.bounds()?),
        Query::BoundsOf { measure, device } => Reply::Bounds(db.bounds_of(measure, device)?),
        Query::Setting(ref key) => Reply::Setting(db.get_setting(key)?),
    })
}

/// Facts come from any file on the PC: nothing in them reaches the database or the screen as it is.
fn cleaned(mut f: Facts) -> Facts {
    for s in [
        &mut f.name,
        &mut f.company,
        &mut f.signer,
        &mut f.country,
        &mut f.package,
        &mut f.version,
    ] {
        *s = apps::clean(s, apps::MAX_NAME);
    }
    f
}

/// Gives every device in a new, empty file the ID it had, so rows packed before a recovery and
/// rows packed after it name the same devices. A new file numbers its devices 1, 2, 3, ..., so
/// the gaps are filled with spare rows first. `None` if an ID still comes out different.
fn same_device_ids(db: &Db, mut old: Vec<DeviceInfo>) -> Option<Vec<DeviceInfo>> {
    old.sort_by_key(|d| d.id);
    let mut next = 1;
    for d in &old {
        while next < d.id {
            db.device_id(DEV_SPARE, &format!("spare-{next}"), "").ok()?;
            next += 1;
        }
        if db.device_id(d.kind, &d.key, &d.name).ok()? != d.id {
            return None;
        }
        next = d.id + 1;
    }
    Some(old)
}

impl Writer {
    fn new(shared: Arc<Shared>, tx: Sender<WriterMsg>, preread: Option<u32>) -> Writer {
        Writer {
            store: Store::Off,
            preread,
            rows: Vec::new(),
            dropping: false,
            disk_ok: true,
            last_commit: Instant::now(),
            rolled: 0,
            jobs: Vec::new(),
            files_busy: false,
            stamps: HashMap::new(),
            again: HashMap::new(),
            seen: HashMap::new(),
            seen_due: false,
            devs: Vec::new(),
            waiting: Vec::new(),
            shared,
            tx,
        }
    }

    /// Has the file opened on a thread of its own: after an unclean stop the whole file is
    /// checked first, and neither rows nor a stop may wait for that.
    fn open(&mut self) {
        let Some(dir) = self.shared.data_dir.clone() else {
            let _ = self.shared.history.set(false);
            return; // refused folder: live view only, and the caller has said why
        };
        let tx = self.tx.clone();
        let opener = move || {
            let _ = tx.send(WriterMsg::Done(Done(Inner::Opened(db::open(&dir)))));
        };
        match std::thread::Builder::new()
            .name("open".into())
            .spawn(opener)
        {
            Ok(_) => self.store = Store::Opening,
            Err(_) => self.off(Notice::DbOff),
        }
    }

    fn off(&mut self, why: Notice) {
        // Not after it was open once.
        let _ = self.shared.history.set(false);
        self.store = Store::Off;
        self.rows = Vec::new();
        self.waiting = Vec::new();
        self.shared.recording.store(false, Relaxed);
        self.shared.notify(why);
        // Nothing is stored, so the IDs only have to be stable for this run.
        for (kind, key, name) in std::mem::take(&mut self.devs) {
            self.device(kind, key, name);
        }
        self.read_files();
    }

    /// False once `Stop` has been handled.
    fn handle(&mut self, msg: WriterMsg) -> bool {
        match msg {
            WriterMsg::Row(row) => {
                self.read_again();
                if matches!(self.store, Store::Off) || !self.disk_ok {
                    // Not stored. The live ring has it.
                } else if self.rows.len() < MAX_ROWS {
                    self.rows.push(row);
                } else if !std::mem::replace(&mut self.dropping, true) {
                    self.shared.notify(Notice::RowsDropped);
                }
                let every = match self.shared.steady.waits() {
                    true => COMMIT_LATE,
                    false => COMMIT,
                };
                if self.last_commit.elapsed() >= every {
                    // Gives way to whatever the user is doing. A flush or a stop does not: Windows
                    // allows little time before it sleeps or ends the session.
                    let _low = Background::begin();
                    self.commit();
                }
            }
            WriterMsg::NewApp { id, path } => {
                let now = self.saw(&[id]);
                if let Store::Ready(db) = &self.store {
                    let _ = db.insert_app(id, &path, now);
                }
                self.jobs.push((id, path));
                self.read_files();
            }
            WriterMsg::Ended(apps) => {
                self.saw(&apps);
            }
            WriterMsg::Device { kind, key, name } => self.device(kind, key, name),
            WriterMsg::Query(q, id) => {
                let reply = match &self.store {
                    Store::Ready(db) => answer(db, &q).unwrap_or(Reply::Failed),
                    _ => Reply::Failed,
                };
                self.shared.reply(id, reply);
            }
            WriterMsg::Db(job, id) => self.job(job, id),
            WriterMsg::Setting(key, value) => {
                if let Store::Ready(db) = &self.store {
                    let _ = db.set_setting(&key, &value);
                }
                // It holds for this run also when it cannot be stored.
                if !db::RESERVED.contains(&key.as_str()) {
                    lock(&self.shared.settings).insert(key, value);
                    self.shared.settings_changed();
                }
            }
            WriterMsg::Flush => {
                self.seen_due = true;
                self.commit();
            }
            WriterMsg::Stop => {
                self.seen_due = true;
                self.commit();
                if let Store::Ready(db) = std::mem::replace(&mut self.store, Store::Off) {
                    db.close_clean();
                }
                return false;
            }
            WriterMsg::Done(Done(Inner::Opened(res))) => self.opened(res),
            WriterMsg::Done(Done(Inner::Facts(id, facts))) => {
                if let Some(facts) = facts {
                    let known = self.stamps.contains_key(&id);
                    if facts.sha256.is_some() {
                        self.stamps.insert(id, (facts.size, facts.mtime));
                        self.again.remove(&id);
                    } else {
                        self.again.insert(id, Instant::now());
                    }
                    // What is stored stays until the file can be compared with it.
                    let store = facts.sha256.is_some() || !known;
                    if let (Store::Ready(db), true) = (&mut self.store, store) {
                        // Before the update: it compares with what is stored.
                        events::apps::on_facts(&self.shared, db.conn(), id, &facts);
                        let _ = db.set_facts(id, &facts);
                    }
                    lock(&self.shared.apps).set_facts(id, &facts);
                }
                if let Some(control) = self.shared.control.get() {
                    let _ = control.send(control::Job::Known(id));
                }
            }
            WriterMsg::Done(Done(Inner::FilesDone)) => {
                self.files_busy = false;
                self.read_files();
            }
        }
        true
    }

    /// Notes that these apps are or were running now, and returns the time.
    fn saw(&mut self, ids: &[u32]) -> i64 {
        let now = unix_now();
        let mut apps = lock(&self.shared.apps);
        for &id in ids {
            apps.saw(id, now);
            self.seen.insert(id, now);
        }
        now
    }

    /// Runs the SQL of another module, or drops it: see `DbJob`.
    fn job(&mut self, job: DbJob, id: u64) {
        let reply = match &mut self.store {
            Store::Ready(db) => {
                let res = job(db);
                // A transaction it left open would hold up every row from now on.
                if !db.conn().is_autocommit() {
                    let _ = db.conn().execute_batch("ROLLBACK");
                }
                if res.as_ref().is_err_and(Db::is_corruption) {
                    self.recover();
                }
                res.unwrap_or(Reply::Failed)
            }
            Store::Opening if id == 0 => return self.waiting.push(job),
            _ => Reply::Failed,
        };
        if id != 0 {
            self.shared.reply(id, reply);
        }
    }

    fn opened(&mut self, res: rusqlite::Result<(Option<Db>, OpenOutcome)>) {
        if !matches!(self.store, Store::Opening) {
            return;
        }
        match res {
            Ok((Some(db), outcome)) => {
                // An old file whose apps could not be read first: IDs given out since the start
                // may belong to other apps in it, and stored history refers to the IDs.
                if outcome == OpenOutcome::Opened && self.preread.is_none() {
                    return self.off(Notice::DbOff);
                }
                let from = match outcome {
                    OpenOutcome::Opened => self.preread.unwrap_or(0),
                    _ => 0,
                };
                self.store = Store::Ready(db);
                if outcome == OpenOutcome::Created {
                    let mut all = lock(&self.shared.settings);
                    all.entry(SETUP.into()).or_insert(SETUP_NEW.into());
                    // Not for who begins another history: they may have kept all of the last one.
                    if !crate::place::is_noted() {
                        all.entry(db::KEEP.into()).or_insert(db::KEEP_NEW.into());
                    }
                }
                if !self.adopt(from) {
                    return self.off(Notice::DbOff);
                }
                let _ = self.shared.history.set(true);
                self.shared.post(WM_TICK); // for `Controller::say_alive`
                if let OpenOutcome::Recovered { kept } = outcome {
                    self.shared.notify(Notice::DbRecovered(kept));
                }
                for job in std::mem::take(&mut self.waiting) {
                    self.job(job, 0);
                }
                // What was buffered meanwhile, and a flush that came too early.
                self.commit();
                self.read_files();
            }
            Ok((None, OpenOutcome::TooNew(v))) => self.off(Notice::DbTooNew(v)),
            _ => self.off(Notice::DbOff),
        }
    }

    /// Brings a file that has just become ready in line with this run: apps with an ID above
    /// `from`, the devices under the IDs they have, the rules, and the settings. `from` is 0 for
    /// a file that is new.
    fn adopt(&mut self, from: u32) -> bool {
        let first_seen = |a: (u32, String), apps: &Registry| {
            let first = apps.meta(a.0).map_or(0, |m| m.first_seen);
            (a.0, a.1, first)
        };
        let apps: Vec<_> = {
            let reg = lock(&self.shared.apps);
            let all = reg.all().into_iter();
            all.map(|a| first_seen(a, &reg)).collect()
        };
        let known = lock(&self.shared.live).details.devices.clone();
        let Store::Ready(db) = &mut self.store else {
            return false;
        };
        // Without them there are only no alerts.
        let _ = alerts::adopt(&self.shared, db.conn());
        let now = unix_now();
        for (id, path, first) in apps.iter().filter(|a| a.0 > from) {
            let first = if *first == 0 { now } else { *first };
            let _ = db.insert_app(*id, path, first);
        }
        if from == 0 {
            // They are in force in Windows, and must not be lost with a damaged history.
            // Copied first: the window must not wait for the disk to get at them.
            let rules = lock(&self.shared.rules).list.clone();
            for rule in &rules {
                let _ = db.insert_rule(rule, now);
            }
        }
        // Those set in this run are newer than the file, or were in the one it replaces.
        let mine = lock(&self.shared.settings).clone();
        for (key, value) in &mine {
            if !db::RESERVED.contains(&key.as_str()) {
                let _ = db.set_setting(key, value);
            }
        }
        if let Ok(all) = db.all_settings() {
            lock(&self.shared.settings).extend(all);
        }
        if let Ok(facts) = db.load_facts() {
            // Facts that were never checked are read again even if the file is the same.
            let checked = facts.iter().filter(|f| f.sign != facts::Sign::Unknown);
            self.stamps = checked.filter_map(|f| Some((f.id, f.stamp?))).collect();
            lock(&self.shared.apps).load_facts(&facts);
        }
        if same_device_ids(db, known).is_none() {
            return false;
        }
        for (kind, key, name) in std::mem::take(&mut self.devs) {
            self.device(kind, key, name);
        }
        self.shared.settings_changed();
        true
    }

    fn device(&mut self, kind: u8, key: String, name: String) {
        let id = match &self.store {
            Store::Opening => return self.devs.push((kind, key, name)),
            Store::Ready(db) => match db.device_id(kind, &key, &name) {
                Ok(id) => Some(id),
                Err(_) => return,
            },
            Store::Off => None,
        };
        let mut live = lock(&self.shared.live);
        let list = &mut live.details.devices;
        let at = list.iter().position(|d| d.kind == kind && d.key == key);
        let old = at.map(|i| list.swap_remove(i).id);
        let free = list.iter().map(|d| d.id).max().unwrap_or(0) + 1;
        let id = id.or(old).unwrap_or(free);
        list.push(DeviceInfo {
            id,
            kind,
            key,
            name,
        });
        drop(live);
        self.shared.dev_gen.fetch_add(1, Relaxed);
    }

    /// Starts the helper thread for the waiting files, unless it is running. It lives only as
    /// long as it has work, and nothing ever waits for it: a file on a dead network drive can
    /// hold it for a minute, and must not hold a commit or a query. It waits for the history file
    /// to be open, which says what is known already.
    fn read_files(&mut self) {
        if self.files_busy || self.jobs.is_empty() || matches!(self.store, Store::Opening) {
            return;
        }
        let jobs: Vec<_> = std::mem::take(&mut self.jobs)
            .into_iter()
            .map(|(id, path)| {
                let known = self
                    .stamps
                    .get(&id)
                    .filter(|_| !self.again.contains_key(&id));
                (id, path, known.copied())
            })
            .collect();
        let (tx, shared) = (self.tx.clone(), self.shared.clone());
        let work = move || {
            let _low = Background::begin();
            for (id, path, known) in jobs {
                // Names and signatures can wait until the PC has time for them.
                while shared.steady.waits() && !shared.wait_stop(Duration::from_secs(1)) {}
                // An unchanged file keeps its facts.
                let same = known == Some(apps::file_stamp(&path).unwrap_or((0, 0)));
                let facts = (!same).then(|| Box::new(cleaned(facts::read(&path))));
                let _ = tx.send(WriterMsg::Done(Done(Inner::Facts(id, facts))));
            }
            let _ = tx.send(WriterMsg::Done(Done(Inner::FilesDone)));
        };
        let spawned = std::thread::Builder::new().name("files".into()).spawn(work);
        self.files_busy = spawned.is_ok();
    }

    /// Looks once more at the files that could not be read.
    fn read_again(&mut self) {
        let due = self.again.iter_mut().filter(|a| a.1.elapsed() >= AGAIN);
        for (&id, tried) in due {
            *tried = Instant::now();
            let path = lock(&self.shared.apps).meta(id).map(|m| m.path.clone());
            self.jobs.extend(path.map(|path| (id, path)));
        }
        self.read_files();
    }

    fn free_bytes(&self) -> Option<u64> {
        #[cfg(test)]
        match self.shared.hooks.free.load(Relaxed) {
            0 => {}
            n => return Some(n),
        }
        db::free_bytes(self.shared.data_dir.as_ref()?)
    }

    fn set_disk(&mut self, ok: bool) {
        if ok != self.disk_ok {
            self.disk_ok = ok;
            self.shared.recording.store(ok, Relaxed);
            let notice = if ok { Notice::DiskOk } else { Notice::DiskLow };
            self.shared.notify(notice);
        }
        if !ok {
            self.rows.clear();
        }
    }

    /// Writes the buffered rows, and rolls up once a minute. Rows that cannot be written now
    /// stay in the buffer for the next call.
    fn commit(&mut self) {
        self.last_commit = Instant::now();
        if !matches!(self.store, Store::Ready(_)) {
            return;
        }
        if let Some(free) = self.free_bytes() {
            self.set_disk(db::disk_ok(free, self.disk_ok));
        }
        let Store::Ready(db) = &mut self.store else {
            return;
        };
        if !self.disk_ok {
            return;
        }
        let now = unix_now();
        let mut res = db.write_rows(Level::S1, &self.rows);
        if res.is_ok() {
            self.rows.clear();
            self.dropping = false;
            // Soon after each whole minute, once `roll_and_prune` takes the minute that ended.
            if now / 60 != self.rolled && now % 60 >= 5 {
                self.rolled = now / 60;
                res = db.roll_and_prune(now);
                self.seen_due = true;
            }
        }
        if res.is_ok() && self.seen_due && !self.seen.is_empty() {
            res = db.set_last_seen(&self.seen);
            if res.is_ok() {
                self.seen.clear();
                self.seen_due = false;
            }
        }
        match res {
            Ok(()) => {}
            Err(e) if Db::is_corruption(&e) => self.recover(),
            // shortcut: if the file system reports "full" while it shows free space (a quota),
            // this flips between low and ok every commit; hold off longer if that is ever seen.
            Err(e) if e.sqlite_error_code() == Some(ErrorCode::DiskFull) => self.set_disk(false),
            // Busy, or anything else that may pass: the rows stay and go out with the next commit.
            Err(_) => {}
        }
    }

    /// The file is damaged: it is set aside and a new one takes its place.
    fn recover(&mut self) {
        let Store::Ready(db) = std::mem::replace(&mut self.store, Store::Off) else {
            return;
        };
        match db.recover() {
            Ok((db, kept)) => {
                self.store = Store::Ready(db);
                // Every app again under its ID, every device under its ID: the rows still in
                // the buffer and in the live ring were packed with them.
                if self.adopt(0) {
                    self.shared.notify(Notice::DbRecovered(kept));
                    // The new file has no facts yet.
                    self.jobs = lock(&self.shared.apps).all();
                    self.read_files();
                } else {
                    self.off(Notice::DbOff);
                }
            }
            Err(_) => self.off(Notice::DbOff),
        }
    }
}

/// Starts the writer thread, which owns the only database connection, and stores the sender in `shared.writer`.
///
/// Reads the stored apps into `shared.apps` before it returns, so start the sampler after it.
/// The thread ends on `WriterMsg::Stop`: it commits, marks the file as cleanly closed, and
/// answers every query still waiting with `Reply::Failed`.
pub fn spawn_writer(shared: Arc<Shared>) -> (Sender<WriterMsg>, JoinHandle<()>) {
    let (tx, rx) = channel();
    let _ = shared.writer.set(tx.clone());
    let stored = shared.data_dir.as_deref().map(stored_apps);
    let preread = match stored {
        Some(Some(rows)) => {
            let max = rows.iter().map(|r| r.0).max().unwrap_or(0);
            lock(&shared.apps).load(rows);
            Some(max)
        }
        _ => None,
    };
    let mut w = Writer::new(shared, tx.clone(), preread);
    let thread = std::thread::Builder::new()
        .name("writer".into())
        .spawn(move || run_writer(&mut w, &rx))
        .expect("the writer thread could not be started");
    (tx, thread)
}

fn run_writer(w: &mut Writer, rx: &Receiver<WriterMsg>) {
    w.open();
    serve(w, rx);
}

fn serve(w: &mut Writer, rx: &Receiver<WriterMsg>) {
    let mut _handled = 0u64;
    // Everything periodic rides on the rows, one a second: no timer and no polling.
    while let Ok(msg) = rx.recv() {
        _handled += 1;
        if !w.handle(msg) {
            break;
        }
    }
    while let Ok(msg) = rx.try_recv() {
        if let WriterMsg::Query(_, id) | WriterMsg::Db(_, id @ 1..) = msg {
            w.shared.reply(id, Reply::Failed);
        }
    }
    #[cfg(test)]
    w.shared.hooks.report("writer", _handled);
}

/// The running threads. See `start`.
pub struct Threads {
    shared: Arc<Shared>,
    sampler: JoinHandle<()>,
    events: events::Watcher,
    control: JoinHandle<()>,
    writer: JoinHandle<()>,
}

/// Starts recording: the writer thread, the control thread, the event detectors, and then the
/// sampler thread, which runs the probe thread, the sensors and the network trace.
/// `shared.writer`, `shared.control` and `shared.sampler` are set when this returns. Call it once
/// per `Shared`.
pub fn start(shared: Arc<Shared>) -> Threads {
    // Trace sessions that a crash left behind.
    frames::clean_up();
    stutter::clean_up();
    let (_, writer) = spawn_writer(shared.clone());
    let (tx, jobs) = channel();
    let _ = shared.control.set(tx);
    let control = control::spawn(shared.clone(), jobs, block::Api::default());
    let (tx, jobs) = channel();
    if control::spawn_ender(shared.clone(), jobs).is_ok() {
        let _ = shared.ender.set(tx);
    }
    let events = events::start(&shared);
    system::disks::watch(shared.clone());
    let (tx, cmds) = channel();
    let _ = shared.sampler.set(tx);
    let sampler = sample::spawn(sample::Ctx {
        shared: shared.clone(),
        cmds,
    });
    Threads {
        shared,
        sampler,
        events,
        control,
        writer,
    }
}

/// Waits for a thread to end. False if it has not after `at_most`: it is then left behind.
pub(crate) fn join_within(thread: JoinHandle<()>, at_most: Duration) -> bool {
    let until = Instant::now() + at_most;
    while !thread.is_finished() {
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    thread.join().is_ok()
}

impl Threads {
    /// The stop order: the flag for `wait_stop`; the sampler, which ends the probe thread, the
    /// sensors and the trace session; the event detectors; the control thread; and last the
    /// writer, which commits what it holds and marks the file as cleanly closed. Takes well
    /// under 3 seconds even with a hanging driver or a file that is still being opened.
    pub fn stop(self) {
        self.shared.end();
        stutter::stop(&self.shared);
        if let Some(tx) = self.shared.sampler.get() {
            let _ = tx.send(SamplerCmd::Stop);
        }
        let _ = self.sampler.join();
        self.events.stop();
        if let Some(tx) = self.shared.control.get() {
            let _ = tx.send(control::Job::Stop);
        }
        if let Some(tx) = self.shared.ender.get() {
            let _ = tx.send(control::Job::Stop); // it has nothing to save
        }
        join_within(self.control, CONTROL_WAIT);
        if let Some(tx) = self.shared.writer.get() {
            let _ = tx.send(WriterMsg::Stop);
        }
        let _ = self.writer.join();
    }
}

/// A new, empty folder for one test.
#[cfg(test)]
pub(crate) fn test_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("taskcontrol-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Runs the ignored test `name` in a process of its own and passes if it does. For tests that
/// start the real sampler: it opens a handle to every process, which would upset the tests that
/// watch this process's handle count.
#[cfg(test)]
pub(crate) fn in_child(name: &str) {
    let exe = std::env::current_exe().unwrap();
    let out = std::process::Command::new(exe)
        .args(["--exact", name, "--ignored", "--nocapture"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && text.contains("1 passed"),
        "{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack;
    use std::thread::sleep;

    const MIB: u64 = 1 << 20;

    /// A row `t` seconds into a stretch that began two minutes ago: old rows would be pruned.
    fn row(t: i64) -> Row {
        static BASE: OnceLock<i64> = OnceLock::new();
        Row {
            t: BASE.get_or_init(|| unix_now() - 120) + t,
            sys: SysVals {
                n: 1,
                ..SysVals::default()
            },
            dev: pack::encode(&[], true),
            apps: pack::encode(&[], true),
            by_dev: Vec::new(),
        }
    }

    fn read(dir: &Path) -> Connection {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY;
        Connection::open_with_flags(dir.join("history.db"), flags).unwrap()
    }

    fn int(dir: &Path, sql: &str) -> i64 {
        read(dir).query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// Returns once the writer has handled everything sent before, with the answer to `Bounds`.
    fn sync(shared: &Shared, tx: &Sender<WriterMsg>) -> Reply {
        let id = Shared::new_id(0xEE);
        tx.send(WriterMsg::Query(Query::Bounds, id)).unwrap();
        answer_to(shared, id)
    }

    /// Waits for the answer with this request ID.
    fn answer_to(shared: &Shared, id: u64) -> Reply {
        let begun = Instant::now();
        loop {
            let mut replies = lock(&shared.replies);
            if let Some(at) = replies.iter().position(|r| r.0 == id) {
                return replies.swap_remove(at).1;
            }
            drop(replies);
            assert!(
                begun.elapsed() < Duration::from_secs(20),
                "the writer does not answer"
            );
            sleep(Duration::from_millis(5));
        }
    }

    /// A writer thread whose file is open.
    fn ready(dir: &Path) -> (Arc<Shared>, Sender<WriterMsg>, JoinHandle<()>) {
        let shared = Shared::new(Some(dir.to_path_buf()));
        let (tx, thread) = spawn_writer(shared.clone());
        while sync(&shared, &tx) == Reply::Failed {
            sleep(Duration::from_millis(5));
        }
        (shared, tx, thread)
    }

    fn notices(shared: &Shared, n: &Notice) -> usize {
        lock(&shared.notices).iter().filter(|x| *x == n).count()
    }

    #[test]
    fn full_details_while_overloaded_are_a_setting() {
        let shared = Shared::new(None);
        shared.steady.set(Some(steady::Cause::Cpu));
        for (value, waits) in [("", true), ("1", false), ("0", true)] {
            lock(&shared.settings).insert(steady::FULL.into(), value.into());
            shared.settings_changed();
            assert_eq!(shared.steady.waits(), waits, "{value}");
        }
        lock(&shared.settings).insert(steady::FULL.into(), "0".into());
        shared.steady.set(None);
        assert!(!shared.steady.waits());
    }

    #[test]
    fn writer_stores_rows_and_closes_clean() {
        let dir = test_dir("rows");
        let shared = Shared::new(Some(dir.clone()));
        let (tx, thread) = spawn_writer(shared.clone());
        // Sent while the file is still being opened: buffered, not lost.
        for t in 0..25 {
            tx.send(WriterMsg::Row(row(t))).unwrap();
        }
        tx.send(WriterMsg::Flush).unwrap();
        tx.send(WriterMsg::Setting("theme".into(), "dark".into()))
            .unwrap();
        while sync(&shared, &tx) == Reply::Failed {
            sleep(Duration::from_millis(5));
        }
        tx.send(WriterMsg::Query(Query::Setting("theme".into()), 5))
            .unwrap();
        tx.send(WriterMsg::Stop).unwrap();
        thread.join().unwrap();
        assert_eq!(int(&dir, "SELECT count(*) FROM s1"), 25);
        assert_eq!(int(&dir, "SELECT value FROM meta WHERE key='clean'"), 1);
        let reply = (5, Reply::Setting(Some("dark".into())));
        assert!(lock(&shared.replies).contains(&reply));
        assert!(lock(&shared.notices).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn low_disk_stops_writing_until_there_is_room() {
        let dir = test_dir("lowdisk");
        let (shared, tx, thread) = ready(&dir);
        shared.hooks.free.store(500 * MIB, Relaxed);
        for t in 0..3 {
            tx.send(WriterMsg::Row(row(t))).unwrap();
        }
        tx.send(WriterMsg::Flush).unwrap();
        tx.send(WriterMsg::Row(row(3))).unwrap();
        tx.send(WriterMsg::Flush).unwrap();
        sync(&shared, &tx);
        assert_eq!(int(&dir, "SELECT count(*) FROM s1"), 0);
        assert_eq!(notices(&shared, &Notice::DiskLow), 1);
        assert!(!shared.recording.load(Relaxed));

        // 1.05 GiB is not enough to start again; 2 GiB is.
        shared.hooks.free.store(1075 * MIB, Relaxed);
        tx.send(WriterMsg::Flush).unwrap();
        sync(&shared, &tx);
        assert!(!shared.recording.load(Relaxed));
        shared.hooks.free.store(2048 * MIB, Relaxed);
        tx.send(WriterMsg::Flush).unwrap();
        for t in 10..13 {
            tx.send(WriterMsg::Row(row(t))).unwrap();
        }
        tx.send(WriterMsg::Flush).unwrap();
        sync(&shared, &tx);
        assert_eq!(int(&dir, "SELECT count(*) FROM s1"), 3);
        assert_eq!(int(&dir, "SELECT min(t) FROM s1"), row(10).t);
        assert_eq!(notices(&shared, &Notice::DiskOk), 1);
        assert_eq!(notices(&shared, &Notice::DiskLow), 1);
        assert!(shared.recording.load(Relaxed));
        tx.send(WriterMsg::Stop).unwrap();
        thread.join().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn busy_file_keeps_the_rows_for_the_next_commit() {
        let dir = test_dir("busy");
        let (shared, tx, thread) = ready(&dir);
        let other = Connection::open(dir.join("history.db")).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        for t in 0..3 {
            tx.send(WriterMsg::Row(row(t))).unwrap();
        }
        tx.send(WriterMsg::Flush).unwrap();
        sync(&shared, &tx);
        assert_eq!(int(&dir, "SELECT count(*) FROM s1"), 0);
        other.execute_batch("COMMIT").unwrap();
        tx.send(WriterMsg::Row(row(3))).unwrap();
        tx.send(WriterMsg::Flush).unwrap();
        sync(&shared, &tx);
        assert_eq!(int(&dir, "SELECT count(*) FROM s1"), 4);
        assert!(lock(&shared.notices).is_empty());
        tx.send(WriterMsg::Stop).unwrap();
        thread.join().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn buffer_holds_one_hour_and_says_when_rows_are_dropped() {
        let shared = Shared::new(None);
        let (tx, _rx) = channel();
        let mut w = Writer::new(shared.clone(), tx, Some(0));
        w.store = Store::Opening;
        for t in 0..3700 {
            assert!(w.handle(WriterMsg::Row(row(t))));
        }
        assert_eq!(w.rows.len(), 3600);
        assert_eq!(w.rows.last().unwrap().t, row(3599).t);
        assert_eq!(notices(&shared, &Notice::RowsDropped), 1);
    }

    #[test]
    fn recovery_keeps_apps_devices_and_buffered_rows() {
        let dir = test_dir("recover");
        let shared = Shared::new(Some(dir.clone()));
        let (a, b) = {
            let mut apps = lock(&shared.apps);
            (apps.intern(r"C:\A\a.exe"), apps.intern(r"C:\B\b.exe"))
        };
        let (tx, _rx) = channel();
        let mut w = Writer::new(shared.clone(), tx, Some(0));
        let (db, _) = db::open(&dir).unwrap();
        // An older device took ID 1, so the two of this run are 2 and 3.
        assert_eq!(
            db.unwrap().device_id(DEV_DISK, "gone", "Old disk").unwrap(),
            1
        );
        w.store = Store::Opening;
        w.opened(db::open(&dir));
        w.device(DEV_DISK, "k1".into(), "Disk 1".into());
        w.device(DEV_GPU, "g1".into(), "GPU 1".into());
        let ids = |s: &Shared| -> Vec<(u32, String)> {
            let live = lock(&s.live);
            let all = live.details.devices.iter();
            all.map(|d| (d.id, d.key.clone())).collect()
        };
        let before = ids(&shared);
        assert_eq!(before, [(2, "k1".to_string()), (3, "g1".to_string())]);
        w.handle(WriterMsg::Row(row(50)));
        w.commit();
        w.handle(WriterMsg::Row(row(51)));

        w.recover();
        let kept = match lock(&shared.notices).as_slice() {
            [Notice::DbRecovered(kept)] => kept.clone(),
            other => panic!("{other:?}"),
        };
        assert!(kept.exists() && kept.to_string_lossy().contains("history.damaged-"));
        assert!(shared.recording.load(Relaxed));
        // Row 51 was packed before the recovery and is written after it, under the same IDs.
        w.commit();
        assert_eq!(ids(&shared), before);
        let Store::Ready(db) = &w.store else {
            panic!("no database after the recovery");
        };
        assert_eq!(db.device_id(DEV_DISK, "k1", "Disk 1").unwrap(), 2);
        assert_eq!(db.device_id(DEV_GPU, "g1", "GPU 1").unwrap(), 3);
        let stored: Vec<(u32, String)> = db
            .load_apps()
            .unwrap()
            .into_iter()
            .map(|r| (r.0, r.1))
            .collect();
        assert_eq!(
            stored,
            [
                (a, r"C:\A\a.exe".to_string()),
                (b, r"C:\B\b.exe".to_string())
            ]
        );
        assert_eq!(db.bounds().unwrap()[0], Some((row(51).t, row(51).t)));
        assert!(!w.handle(WriterMsg::Stop));
        let _ = std::fs::remove_dir_all(dir);
    }

    fn setting(db: &mut Db, key: &str) -> Option<String> {
        db.get_setting(key).unwrap()
    }

    #[test]
    fn jobs_run_in_order_and_wait_for_the_file() {
        let dir = test_dir("jobs");
        let shared = Shared::new(Some(dir.clone()));
        let (tx, rx) = channel();
        let _ = shared.writer.set(tx.clone());
        let mut w = Writer::new(shared.clone(), tx, Some(0));
        w.store = Store::Opening;
        let step = |w: &mut Writer| assert!(w.handle(rx.recv().unwrap()));

        // While the file is being opened: a write waits, a question does not.
        shared.write_db(Box::new(|db| {
            assert_eq!(setting(db, "theme").as_deref(), Some("dark"));
            db.set_setting("order", "first")?;
            Ok(Reply::Done)
        }));
        shared.write_db(Box::new(|db| {
            assert_eq!(setting(db, "order").as_deref(), Some("first"));
            db.set_setting("order", "second")?;
            Ok(Reply::Done)
        }));
        let early = shared.ask_db(3, Box::new(|_| Ok(Reply::Done))).unwrap();
        let theme = WriterMsg::Setting("theme".into(), "dark".into());
        shared.writer.get().unwrap().send(theme).unwrap();
        (0..4).for_each(|_| step(&mut w));
        assert_eq!(answer_to(&shared, early), Reply::Failed);
        assert_eq!(early >> 56, 3);
        w.opened(db::open(&dir));

        // A job has the whole database and may leave a transaction open or fail: rows still go in.
        let late = shared.ask_db(
            4,
            Box::new(|db| {
                let order = setting(db, "order");
                db.conn().execute_batch("BEGIN; DELETE FROM meta")?;
                Ok(Reply::Setting(order))
            }),
        );
        let bad = shared.ask_db(
            4,
            Box::new(|db| {
                db.conn()
                    .execute_batch("BEGIN; DELETE FROM meta; nonsense")?;
                Ok(Reply::Done)
            }),
        );
        step(&mut w);
        step(&mut w);
        let second = Reply::Setting(Some("second".into()));
        assert_eq!(answer_to(&shared, late.unwrap()), second);
        assert_eq!(answer_to(&shared, bad.unwrap()), Reply::Failed);
        w.handle(WriterMsg::Row(row(1)));
        w.commit();
        assert_eq!(int(&dir, "SELECT count(*) FROM s1"), 1);
        assert_eq!(
            int(&dir, "SELECT count(*) FROM meta WHERE key='order'"),
            1,
            "what a job left open was stored"
        );

        // After the stop nothing runs, and whoever waits is told.
        assert!(!w.handle(WriterMsg::Stop));
        let ran = Arc::new(AtomicBool::new(false));
        let (told, waits) = channel::<()>();
        let mine = ran.clone();
        shared.write_db(Box::new(move |_| {
            mine.store(true, Relaxed);
            let _ = told.send(());
            Ok(Reply::Done)
        }));
        step(&mut w);
        assert!(waits.recv().is_err(), "the sender was not dropped");
        assert!(!ran.load(Relaxed));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn jobs_are_dropped_when_there_is_no_file() {
        let shared = Shared::new(None);
        let (tx, thread) = spawn_writer(shared.clone());
        let (told, waits) = channel::<()>();
        shared.write_db(Box::new(move |_| {
            let _ = told.send(());
            Ok(Reply::Done)
        }));
        assert!(waits.recv_timeout(Duration::from_secs(20)).is_err());
        let id = shared.ask_db(1, Box::new(|_| Ok(Reply::Done))).unwrap();
        assert_eq!(answer_to(&shared, id), Reply::Failed);
        let id = shared.ask(1, Query::Bounds).unwrap();
        assert_eq!(answer_to(&shared, id), Reply::Failed);
        // A setting still holds for this run.
        tx.send(WriterMsg::Setting("theme".into(), "dark".into()))
            .unwrap();
        tx.send(WriterMsg::Setting("m1_done".into(), "9".into()))
            .unwrap();
        tx.send(WriterMsg::Stop).unwrap();
        thread.join().unwrap();
        let settings = lock(&shared.settings).clone();
        assert_eq!(settings, HashMap::from([("theme".into(), "dark".into())]));
    }

    #[test]
    fn work_answers_from_a_thread_of_its_own() {
        let shared = Shared::new(None);
        let id = Shared::new_id(2);
        let here = std::thread::current().id();
        shared.work(id, move || {
            assert_ne!(std::thread::current().id(), here);
            Reply::Done
        });
        assert_eq!(answer_to(&shared, id), Reply::Done);
        // No control thread: no answer will come, and that is said at once.
        assert_eq!(control::ask(&shared, 1, control::Job::Look(1)), None);
    }

    #[test]
    fn recovery_keeps_rules_settings_and_first_seen() {
        let dir = test_dir("rules");
        let shared = Shared::new(Some(dir.clone()));
        let (tx, _rx) = channel();
        let mut w = Writer::new(shared.clone(), tx, Some(0));
        w.store = Store::Opening;
        let app = lock(&shared.apps).intern(r"C:\A\a.exe");
        w.opened(db::open(&dir));
        w.handle(WriterMsg::NewApp {
            id: app,
            path: r"C:\A\a.exe".into(),
        });
        w.handle(WriterMsg::Setting("theme".into(), "dark".into()));
        let rule = |id, kind, value, undo, origin| control::Rule {
            id,
            kind,
            path: format!(r"C:\A\{id}.exe"),
            value,
            undo,
            origin,
            holds: true,
        };
        lock(&shared.rules).list = vec![
            rule(4, control::RuleKind::Priority, 3, Some(32), None),
            rule(9, control::RuleKind::Disable, 0, None, Some(4)),
        ];
        w.stamps.insert(app, (1, 2));
        let first = lock(&shared.apps).meta(app).unwrap().first_seen;
        assert!(first > 0);
        lock(&shared.apps).load_facts(&[db::StoredFacts {
            id: app,
            first_seen: 77,
            ..Default::default()
        }]);

        w.recover();
        assert!(w.stamps.is_empty() && w.files_busy, "facts are read again");
        let Store::Ready(db) = &mut w.store else {
            panic!("no database after the recovery");
        };
        let mut stmt = db
            .conn()
            .prepare("SELECT id,kind,path,value,undo,origin FROM rule ORDER BY id")
            .unwrap();
        type Stored = (i64, i64, String, i64, Option<i64>, Option<i64>);
        let rules: Vec<Stored> = stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            rules,
            [
                (4, 3, r"C:\A\4.exe".into(), 3, Some(32), None),
                (9, 1, r"C:\A\9.exe".into(), 0, None, Some(4)),
            ]
        );
        drop(stmt);
        assert_eq!(setting(db, "theme").as_deref(), Some("dark"));
        // Known before the damage, so it is not news after it.
        assert_eq!(db.load_facts().unwrap()[0].first_seen, 77);
        assert!(!w.handle(WriterMsg::Stop));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn apps_are_read_from_files_of_both_versions() {
        for version in [1, 2] {
            let dir = test_dir(&format!("preread-{version}"));
            assert_eq!(stored_apps(&dir), Some(Vec::new()));
            let (db, _) = db::open(&dir).unwrap();
            let db = db.unwrap();
            db.insert_app(3, r"C:\A\a.exe", 5).unwrap();
            db.close_clean();
            if version == 1 {
                let conn = Connection::open(dir.join("history.db")).unwrap();
                conn.execute_batch(
                    "CREATE TABLE old(id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE COLLATE NOCASE,
                       name TEXT, publisher TEXT, file_size INTEGER, file_mtime INTEGER,
                       first_seen INTEGER NOT NULL);
                     INSERT INTO old SELECT id,path,name,publisher,file_size,file_mtime,first_seen FROM app;
                     DROP TABLE app; ALTER TABLE old RENAME TO app;",
                )
                .unwrap();
            }
            let row = (3, r"C:\A\a.exe".to_string(), None, None);
            assert_eq!(stored_apps(&dir), Some(vec![row]));
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn known_facts_are_not_read_again() {
        let dir = test_dir("facts");
        let path = std::env::current_exe().unwrap();
        let path = path.to_str().unwrap().to_string();
        let (size, mtime) = apps::file_stamp(&path).unwrap();
        // One app that was checked before, and the same file as one that never was.
        let (db, _) = db::open(&dir).unwrap();
        let db = db.unwrap();
        for (id, path, sign) in [
            (1, path.clone(), facts::Sign::Valid),
            (2, path.replacen(r":\", r":\.\", 1), facts::Sign::Unknown),
        ] {
            db.insert_app(id, &path, 5).unwrap();
            let known = Facts {
                name: "Known".into(),
                signer: "Signer".into(),
                sign,
                size,
                mtime,
                ..Facts::default()
            };
            db.set_facts(id, &known).unwrap();
        }
        db.close_clean();

        let shared = Shared::new(Some(dir.clone()));
        let (control, jobs) = channel();
        let _ = shared.control.set(control);
        let (tx, thread) = spawn_writer(shared.clone());
        for (id, path) in lock(&shared.apps).all() {
            tx.send(WriterMsg::NewApp { id, path }).unwrap();
        }
        // The control thread hears of both, once what is known is in the registry.
        for id in [1, 2] {
            let job = jobs.recv_timeout(Duration::from_secs(20)).unwrap();
            assert_eq!(job, control::Job::Known(id));
        }
        let meta = |id| lock(&shared.apps).meta(id).unwrap().clone();
        assert_eq!((meta(1).name.as_str(), meta(1).by()), ("Known", "Signer"));
        assert_eq!(meta(1).first_seen, 5);
        assert_ne!(meta(2).name, "Known");
        // Seen is written with the rows.
        tx.send(WriterMsg::Ended(vec![1])).unwrap();
        tx.send(WriterMsg::Flush).unwrap();
        tx.send(WriterMsg::Stop).unwrap();
        thread.join().unwrap();
        let recent = format!(
            "SELECT count(*) FROM app WHERE last_seen>{}",
            unix_now() - 60
        );
        assert_eq!(int(&dir, &recent), 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_file_that_cannot_be_read_is_tried_again() {
        let dir = test_dir("facts-again");
        let file = dir.join("a.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &file).unwrap();
        let path = file.to_str().unwrap().to_string();
        let shared = Shared::new(None);
        let app = lock(&shared.apps).intern(&path);
        let (tx, rx) = channel();
        let mut w = Writer::new(shared.clone(), tx, Some(0));
        let done = |w: &mut Writer| loop {
            let msg = rx.recv_timeout(Duration::from_secs(20)).expect("it waits");
            let last = matches!(msg, WriterMsg::Done(Done(Inner::FilesDone)));
            w.handle(msg);
            if last {
                return lock(&shared.apps).meta(app).unwrap().sign;
            }
        };
        let held = crate::open::tests::hold(&file).unwrap();
        w.handle(WriterMsg::NewApp { id: app, path });
        assert_eq!(done(&mut w), facts::Sign::Unknown);
        drop(held);
        w.handle(WriterMsg::Row(row(1)));
        assert!(!w.files_busy, "at once, and so every second");
        *w.again.get_mut(&app).unwrap() = Instant::now().checked_sub(AGAIN).unwrap();
        w.handle(WriterMsg::Row(row(2)));
        assert_eq!(done(&mut w), facts::Sign::None);
        assert!(w.again.is_empty() && w.stamps.contains_key(&app));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An installation waits for this.
    #[test]
    fn it_is_known_whether_the_history_is_open() {
        let dir = test_dir("known");
        let (shared, tx, thread) = ready(&dir);
        assert_eq!(shared.history.get(), Some(&true));
        tx.send(WriterMsg::Stop).unwrap();
        thread.join().unwrap();
        // A refused folder.
        let shared = Shared::new(None);
        let (tx, thread) = spawn_writer(shared.clone());
        sync(&shared, &tx);
        assert_eq!(shared.history.get(), Some(&false));
        tx.send(WriterMsg::Stop).unwrap();
        thread.join().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn wait_stop_ends_early_only_at_the_end() {
        let shared = Shared::new(None);
        assert!(!shared.wait_stop(Duration::from_millis(20)));
        let theirs = shared.clone();
        let waits = std::thread::spawn(move || theirs.wait_stop(Duration::from_secs(60)));
        sleep(Duration::from_millis(50));
        shared.end();
        assert!(waits.join().unwrap());
        assert!(shared.wait_stop(Duration::from_secs(60)));
    }

    #[test]
    fn a_look_wakes_only_who_waits_for_it() {
        let shared = Shared::new(None);
        assert_eq!(shared.wait_look(Duration::from_millis(20)), Some(false));
        let (a, b) = (shared.clone(), shared.clone());
        let looks = std::thread::spawn(move || a.wait_look(Duration::from_secs(60)));
        let waits = std::thread::spawn(move || b.wait_stop(Duration::from_secs(60)));
        sleep(Duration::from_millis(50));
        shared.look_now();
        assert_eq!(looks.join().unwrap(), Some(true));
        // Once, also if nobody waited when it was asked for.
        assert_eq!(shared.wait_look(Duration::ZERO), Some(false));
        shared.look_now();
        assert_eq!(shared.wait_look(Duration::from_secs(60)), Some(true));
        assert!(!waits.is_finished());
        shared.end();
        assert!(waits.join().unwrap());
        shared.look_now();
        assert_eq!(shared.wait_look(Duration::from_secs(60)), None);
    }

    /// The sampler ends first and the writer last, also when the control thread never comes back.
    #[test]
    fn threads_end_in_order_even_if_one_hangs() {
        for hang in [false, true] {
            let dir = test_dir(&format!("order-{hang}"));
            let (shared, tx, writer) = ready(&dir);
            let order = Arc::new(Mutex::new(Vec::new()));
            let (cmd, cmds) = channel();
            let _ = shared.sampler.set(cmd);
            let (theirs, log) = (shared.clone(), order.clone());
            let sampler = std::thread::spawn(move || {
                assert_eq!(cmds.recv().unwrap(), SamplerCmd::Stop);
                assert!(theirs.wait_stop(Duration::ZERO), "the flag comes first");
                // Its last rows and jobs still reach the writer.
                tx.send(WriterMsg::Row(row(1))).unwrap();
                lock(&log).push("sampler");
            });
            let (job, jobs) = channel();
            let _ = shared.control.set(job);
            let log = order.clone();
            let (release, held) = channel::<()>();
            let control = std::thread::spawn(move || {
                assert_eq!(jobs.recv().unwrap(), control::Job::Stop);
                lock(&log).push("control");
                if hang {
                    // Far longer than a stop may take, and not for ever if it waits after all.
                    let _ = held.recv_timeout(Duration::from_secs(120));
                    lock(&log).push("control done");
                }
            });
            let threads = Threads {
                events: events::start(&shared),
                shared,
                sampler,
                control,
                writer,
            };
            let begun = Instant::now();
            threads.stop();
            // Only a lower bound holds on a busy PC: a hung thread is given its time.
            let took = begun.elapsed();
            assert!(!hang || took >= CONTROL_WAIT, "{took:?}");
            // A busy PC may not have run it at all yet.
            while lock(&order).len() < 2 {
                std::thread::sleep(Duration::from_millis(10));
            }
            // No "control done": the stop did not wait for the hung thread.
            assert_eq!(*lock(&order), ["sampler", "control"]);
            assert_eq!(int(&dir, "SELECT count(*) FROM s1"), 1);
            assert_eq!(int(&dir, "SELECT value FROM meta WHERE key='clean'"), 1);
            drop(release);
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn stop_while_a_query_is_waiting() {
        let dir = test_dir("stopquery");
        let shared = Shared::new(Some(dir.clone()));
        let (tx, rx) = channel();
        let mut w = Writer::new(shared.clone(), tx.clone(), Some(0));
        w.store = Store::Opening;
        w.opened(db::open(&dir));
        tx.send(WriterMsg::Row(row(7))).unwrap();
        tx.send(WriterMsg::Query(Query::Bounds, 1)).unwrap();
        tx.send(WriterMsg::Stop).unwrap();
        tx.send(WriterMsg::Query(Query::Bounds, 2)).unwrap();
        tx.send(WriterMsg::Row(row(8))).unwrap();
        let begun = Instant::now();
        serve(&mut w, &rx);
        assert!(begun.elapsed() < Duration::from_secs(3));
        // The one before the stop is answered, the one behind it is told that it will not be.
        let replies = lock(&shared.replies).clone();
        assert_eq!(replies, [(1, Reply::Bounds([None; 3])), (2, Reply::Failed)]);
        assert_eq!(int(&dir, "SELECT count(*) FROM s1"), 1);
        assert_eq!(int(&dir, "SELECT value FROM meta WHERE key='clean'"), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn file_that_cannot_be_used_means_live_only_with_a_notice() {
        // The data folder is a file: it cannot be opened.
        let dir = test_dir("nofolder");
        let blocked = dir.join("data");
        std::fs::write(&blocked, b"x").unwrap();
        let shared = Shared::new(Some(blocked));
        let (tx, thread) = spawn_writer(shared.clone());
        while notices(&shared, &Notice::DbOff) == 0 {
            sleep(Duration::from_millis(5));
        }
        tx.send(WriterMsg::Row(row(1))).unwrap();
        tx.send(WriterMsg::Device {
            kind: DEV_DISK,
            key: "k".into(),
            name: "Disk".into(),
        })
        .unwrap();
        assert_eq!(sync(&shared, &tx), Reply::Failed);
        assert!(!shared.recording.load(Relaxed));
        // The live view still gets a device ID.
        assert_eq!(lock(&shared.live).details.devices[0].id, 1);
        tx.send(WriterMsg::Stop).unwrap();
        thread.join().unwrap();

        // A file of a later version is left alone.
        let newer = test_dir("toonew");
        drop(db::open(&newer).unwrap());
        let conn = Connection::open(newer.join("history.db")).unwrap();
        conn.execute_batch("PRAGMA user_version=99").unwrap();
        drop(conn);
        let before = std::fs::read(newer.join("history.db")).unwrap();
        let shared = Shared::new(Some(newer.clone()));
        let (tx, thread) = spawn_writer(shared.clone());
        while notices(&shared, &Notice::DbTooNew(99)) == 0 {
            sleep(Duration::from_millis(5));
        }
        assert_eq!(shared.history.get(), Some(&false));
        tx.send(WriterMsg::Row(row(1))).unwrap();
        tx.send(WriterMsg::Stop).unwrap();
        thread.join().unwrap();
        assert_eq!(std::fs::read(newer.join("history.db")).unwrap(), before);
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(newer);
    }

    #[test]
    fn app_name_and_publisher_come_from_the_helper_thread() {
        let dir = test_dir("files");
        let (shared, tx, thread) = ready(&dir);
        let path = r"C:\Windows\System32\cmd.exe";
        let id = lock(&shared.apps).intern(path);
        let msg = || WriterMsg::NewApp {
            id,
            path: path.into(),
        };
        tx.send(msg()).unwrap();
        let begun = Instant::now();
        while lock(&shared.apps).meta(id).unwrap().publisher != "Microsoft Corporation" {
            assert!(begun.elapsed() < Duration::from_secs(20));
            sleep(Duration::from_millis(10));
        }
        // The app starts again with the file unchanged: looked at, nothing stored again.
        lock(&shared.apps).set_info(id, "kept", "kept");
        tx.send(msg()).unwrap();
        sleep(Duration::from_millis(300));
        sync(&shared, &tx);
        assert_eq!(lock(&shared.apps).meta(id).unwrap().name, "kept");
        tx.send(WriterMsg::Stop).unwrap();
        thread.join().unwrap();
        let sql =
            "SELECT count(*) FROM app WHERE publisher='Microsoft Corporation' AND file_size>0";
        assert_eq!(int(&dir, sql), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stop_order_completes_within_three_seconds() {
        in_child("recorder::tests::child_stop_order");
    }

    /// The whole recorder, without admin rights and without a guard: threads on a folder of our own.
    #[test]
    #[ignore = "run in a child process by stop_order_completes_within_three_seconds"]
    fn child_stop_order() {
        let dir = test_dir("stop");
        let shared = Shared::new(Some(dir.clone()));
        let threads = start(shared.clone());
        let begun = Instant::now();
        while lock(&shared.live).ring.is_empty() {
            assert!(begun.elapsed() < Duration::from_secs(20), "no row");
            sleep(Duration::from_millis(50));
        }
        // Even with a driver that does not come back.
        shared.hooks.probe_hang.store(true, Relaxed);
        sleep(Duration::from_millis(1200));
        let begun = Instant::now();
        threads.stop();
        let took = begun.elapsed();
        shared.hooks.probe_hang.store(false, Relaxed);
        assert!(took < Duration::from_secs(3), "{took:?}");
        assert!(int(&dir, "SELECT count(*) FROM s1") >= 1);
        assert_eq!(int(&dir, "SELECT value FROM meta WHERE key='clean'"), 1);
        assert!(int(&dir, "SELECT count(*) FROM app") > 1);
        assert_eq!(notices(&shared, &Notice::DbOff), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn session_listed() -> bool {
        let out = std::process::Command::new("logman")
            .args(["query", "TaskControl-Test-Kernel", "-ets"])
            .output()
            .expect("logman runs");
        out.status.success()
    }

    fn print_cpu(shared: &Shared) {
        for (thread, cpu, rounds) in lock(&shared.hooks.cpu).iter() {
            let each = cpu.as_secs_f64() * 1e6 / (*rounds).max(1) as f64;
            println!("thread {thread}: {cpu:?} CPU over {rounds} rounds, {each:.0} us each");
        }
    }

    /// Runs on CI's elevated runner. Passes with no network traffic at all.
    #[test]
    #[ignore = "needs admin"]
    fn admin_headless_run_across_a_minute() {
        let dir = test_dir("admin-run");
        let shared = Shared::new(Some(dir.clone()));
        let threads = start(shared.clone());
        // Past the next whole minute by enough for the commit that rolls it up.
        let secs = (60 - unix_now() % 60 + 20).max(70);
        sleep(Duration::from_secs(secs as u64));
        assert!(session_listed(), "the kernel trace is not running");
        threads.stop();
        print!("{}", crate::app::info(&dir.join("history.db")).unwrap());
        print_cpu(&shared);
        println!("notices: {:?}", lock(&shared.notices));

        let conn = read(&dir);
        let mut stmt = conn.prepare("SELECT t FROM s1 ORDER BY t").unwrap();
        let ts: Vec<i64> = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let n = ts.len() as i64;
        assert!((secs - 6..=secs + 1).contains(&n), "{n} rows in {secs} s");
        assert!(ts.windows(2).all(|w| w[1] == w[0] + 1), "gaps in {ts:?}");
        assert!(int(&dir, "SELECT count(*) FROM m1") >= 1);
        assert_eq!(
            int(
                &dir,
                "SELECT count(*) FROM s1 WHERE cpu IS NULL OR procs IS NULL"
            ),
            0
        );
        let check: String = conn
            .query_row("PRAGMA quick_check(1)", [], |r| r.get(0))
            .unwrap();
        assert_eq!(check, "ok");
        assert_eq!(int(&dir, "SELECT value FROM meta WHERE key='clean'"), 1);
        assert!(!session_listed(), "the trace session was left behind");
        assert!(lock(&shared.notices).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Prints what recording costs. Run it alone, in a release build:
    /// `cargo test --release --lib measure_ -- --ignored --nocapture`
    #[test]
    #[ignore = "measurement, two minutes"]
    fn measure_headless_two_minutes() {
        use windows::Win32::System::ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
        };
        use windows::Win32::System::Threading::{
            GetCurrentProcess, GetProcessHandleCount, GetProcessIoCounters, IO_COUNTERS,
        };
        let me = unsafe { GetCurrentProcess() };
        let handles = || {
            let mut n = 0;
            unsafe { GetProcessHandleCount(me, &mut n) }.unwrap();
            n
        };
        let written = || {
            let mut io = IO_COUNTERS::default();
            unsafe { GetProcessIoCounters(me, &mut io) }.unwrap();
            io.WriteTransferCount
        };
        // `TC_DIR`: a folder with a copy of a history, which stays.
        let given = std::env::var_os("TC_DIR").map(PathBuf::from);
        let dir = given.clone().unwrap_or_else(|| test_dir("measure"));
        let shared = Shared::new(Some(dir.clone()));
        let threads = start(shared.clone());
        sleep(Duration::from_secs(30));
        let (h30, w30) = (handles(), written());
        let procs = lock(&shared.live).procs.len();
        println!("at 30 s: {h30} handles, {procs} processes");
        sleep(Duration::from_secs(90));
        let (h120, w120) = (handles(), written());
        let mut mem = PROCESS_MEMORY_COUNTERS_EX::default();
        let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        unsafe { GetProcessMemoryInfo(me, (&raw mut mem).cast(), size) }.unwrap();
        let (procs, apps) = {
            let live = lock(&shared.live);
            (live.procs.len(), live.now.len())
        };
        println!("at 120 s: {h120} handles, {procs} processes, {apps} apps");
        println!(
            "private memory at 120 s: {:.1} MiB (test harness included)",
            mem.PrivateUsage as f64 / MIB as f64
        );
        println!(
            "written to disk: {:.2} MiB per hour (process I/O counters, 30 s to 120 s)",
            (w120 - w30) as f64 * 40.0 / MIB as f64
        );
        threads.stop();
        print_cpu(&shared);
        let rows = int(&dir, "SELECT count(*) FROM s1");
        let bytes = int(&dir, "SELECT sum(length(apps)+length(dev)) FROM s1");
        let file = std::fs::metadata(dir.join("history.db")).unwrap().len();
        println!(
            "{rows} rows, {} bytes of packed lists per row, file {file} bytes after a clean stop",
            bytes / rows.max(1)
        );
        println!(
            "database growth: about {:.2} MiB per hour at level S1 (file size over rows)",
            file as f64 / rows.max(1) as f64 * 3600.0 / MIB as f64
        );
        println!("notices: {:?}", lock(&shared.notices));
        if given.is_none() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}
