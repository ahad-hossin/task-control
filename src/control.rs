//! Acting on processes: identity, protection, kill, suspend, priority, and the worker thread. A4.
//!
//! This process runs elevated and every program of the user is treated as hostile. It could try to
//! have another process ended in its place, or to look like one that is protected. So there is one
//! way to a process, `target::Target::open`, which checks the very handle that is used afterwards,
//! and nothing outside of `target` can act on a process.
//!
//! One worker thread does everything in turn, so two actions cannot cross.
//!
//! Known limits: hostile code inside a real `svchost.exe` looks protected, and so does a program
//! that an administrator has marked as critical. While our own file lies where other programs can
//! write, one put in its place counts as Task Control in `guard_of`, but not in `Target::open`.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::{Acquire, Release, SeqCst};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use windows::core::{GUID, PCWSTR};
use windows::Win32::Storage::FileSystem::GetLongPathNameW;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{
    GetActiveProcessorGroupCount, GetCurrentProcess, GetProcessAffinityMask, PROCESS_ACCESS_RIGHTS,
    PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION,
    PROCESS_SUSPEND_RESUME, PROCESS_TERMINATE, PROCESS_VM_READ,
};
use windows::Win32::UI::Shell::{
    FOLDERID_ProgramData, FOLDERID_ProgramFiles, SHGetKnownFolderPath, KF_FLAG_DEFAULT,
};

pub mod auto;
use auto::Want;

use crate::apps::{fold, is_file_path, under, wide, windows_dir, AppMeta};
use crate::block::{self, Firewall};
use crate::db::{self, Db};
use crate::dump;
use crate::facts::{self, Sign};
use crate::frames::known;
use crate::lang;
use crate::launch::{self, Rights};
use crate::model::{self, Entry, ProcKey, ProcNow, A_NET_RX, A_NET_TX};
use crate::place;
use crate::recorder::{lock, Notice, Reply, Shared};
use crate::sample::nt::{ProcRaw, Snapshot};
use crate::update;
pub use target::glance;
use target::{Frozen, No, Target};

/// How long the processes of one round get to end.
const END_WAIT: Duration = Duration::from_secs(2);
/// Some programs start themselves again, so an app is looked for again after this pause.
const AGAIN: Duration = Duration::from_millis(200);
const ROUNDS: usize = 3;
/// How long the worker waits for the database to store a rule.
const SAVE_WAIT: Duration = Duration::from_secs(3);
/// The worker's wake-up while an app is paused, and otherwise.
const NAP_PAUSED: Duration = Duration::from_secs(1);
const NAP: Duration = Duration::from_secs(60);
/// How often the last network use of the apps is stored.
const KEEP_NET: Duration = Duration::from_secs(15 * 60);
/// An app uses the network until it has been quiet for this many seconds.
const NET_QUIET: i64 = 5;
/// How long Windows gets to start the shell again by itself, and then a shell we started.
const SHELL_BACK: Duration = Duration::from_secs(2);
const SHELL_UP: Duration = Duration::from_secs(10);
const BELOW_GUARDED: &str = n!("It was started by a program that is left alone");
const NO_SHELL: &str = n!("Explorer did not start. Open Run and type explorer");

/// Windows does not run without these, in the Windows folder or in System32.
const CORE: [&str; 17] = [
    "smss",
    "csrss",
    "wininit",
    "winlogon",
    "services",
    "lsass",
    "lsaiso",
    "svchost",
    "dwm",
    "fontdrvhost",
    "logonui",
    "sihost",
    "userinit",
    "explorer",
    "consent",
    "wudfhost",
    "securityhealthservice",
];
/// These may be ended, but a lasting rule for one breaks Windows or the way to repair it.
const NO_RULE: [&str; 14] = [
    "conhost",
    "dllhost",
    "rundll32",
    "taskhostw",
    "runtimebroker",
    "ctfmon",
    "spoolsv",
    "taskmgr",
    "systray",
    "cmd",
    "powershell",
    "reg",
    "regedit",
    "mmc",
];

/// Base priority 4, 6, 8, 10 and 13.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Prio {
    Low,
    BelowNormal,
    Normal,
    AboveNormal,
    High,
}

impl Prio {
    const ALL: [Prio; 5] = [
        Prio::Low,
        Prio::BelowNormal,
        Prio::Normal,
        Prio::AboveNormal,
        Prio::High,
    ];

    /// From `Rule::value` or `Rule::undo`.
    pub fn from_stored(n: i64) -> Option<Prio> {
        Prio::ALL.get(usize::try_from(n).ok()?).copied()
    }

    /// As in `ProcRaw::base_priority`.
    fn base(self) -> i32 {
        [4, 6, 8, 10, 13][self as usize]
    }
}

/// Index in `Shared::activity` and `kind` in the table `activity`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Activity {
    Net,
    Mic,
    Camera,
    Location,
}

/// `kind` in the table `rule`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum RuleKind {
    Disable = 1,
    Network = 2,
    Priority = 3,
    /// Efficiency mode. What each process had before is in the table `held`, not in `Rule::undo`.
    Efficiency = 4,
    /// An automatic rule. `Rule::value`: `auto::Auto::pack`.
    Auto = 5,
    /// `Rule::value`: the mask of the cores, as `i64` bits.
    Cores = 6,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Rule {
    pub id: i64,
    pub kind: RuleKind,
    pub path: String,
    /// A priority rule: the `Prio`. Others: 0, or `block::PINNED`.
    pub value: i64,
    /// A priority rule: the class before.
    pub undo: Option<i64>,
    /// The rule it was extended from, for an app that moved.
    pub origin: Option<i64>,
    /// Windows really has it. Not stored.
    pub holds: bool,
}

impl RuleKind {
    fn from_stored(n: i64) -> Option<RuleKind> {
        let all = [
            RuleKind::Disable,
            RuleKind::Network,
            RuleKind::Priority,
            RuleKind::Cores,
            RuleKind::Efficiency,
            RuleKind::Auto,
        ];
        all.into_iter().find(|k| *k as i64 == n)
    }
}

/// What is in force for one app.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct State {
    /// `Some(false)`: wanted, but Windows does not have it. The same for `blocked`.
    pub disabled: Option<bool>,
    pub blocked: Option<bool>,
    pub prio: Option<Prio>,
    /// The cores of the kept rule, one bit for each logical processor.
    pub cores: Option<u64>,
    /// Efficiency mode is on.
    pub efficiency: bool,
    pub auto: Option<auto::Auto>,
    /// The app is over the limit of its automatic rule, and what that does is in force.
    pub acting: Option<auto::Acting>,
    pub paused: bool,
    /// Not all of its processes were paused when that was last changed.
    pub partly: bool,
    /// The processes that are paused, one by one or with their whole app.
    pub frozen: Vec<ProcKey>,
    /// What only a look at its processes can tell. `guard_of` tells the rest.
    pub guard: Option<Guard>,
}

impl State {
    fn add(&mut self, rule: &Rule) {
        match rule.kind {
            RuleKind::Disable => self.disabled = Some(rule.holds),
            RuleKind::Network => self.blocked = Some(rule.holds),
            RuleKind::Priority => self.prio = Prio::from_stored(rule.value),
            RuleKind::Cores => self.cores = Some(rule.value as u64),
            RuleKind::Efficiency => self.efficiency = true,
            RuleKind::Auto => self.auto = auto::Auto::unpack(rule.value),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Rules {
    pub list: Vec<Rule>,
    /// Only apps with something to say.
    pub apps: HashMap<u32, State>,
}

/// Why an app may not be acted on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Guard {
    Own,
    Core,
    Critical,
    Security,
    NoPath,
    /// It could not be checked.
    Refused,
}

impl fmt::Display for Guard {
    /// The reason, as shown to the user.
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Guard::Own => t!("This is Task Control itself"),
            Guard::Core => t!("This is a core part of Windows"),
            Guard::Critical => t!("Windows stops working without this"),
            Guard::Security => t!("This protects your PC"),
            Guard::NoPath => t!("This is part of Windows and has no file"),
            Guard::Refused => t!("Windows does not allow this"),
        })
    }
}

/// Our own file, as Windows names it.
fn own_path() -> &'static str {
    static PATH: OnceLock<String> = OnceLock::new();
    PATH.get_or_init(|| target::own_path().unwrap_or_default())
}

/// The folders of Defender. Only Windows and administrators can write to them.
pub(crate) fn defender() -> &'static [String] {
    static DIRS: OnceLock<Vec<String>> = OnceLock::new();
    DIRS.get_or_init(|| {
        let places = [
            // lang: no
            (&FOLDERID_ProgramFiles, "Windows Defender"),
            (
                &FOLDERID_ProgramFiles,
                "Windows Defender Advanced Threat Protection",
            ),
            (&FOLDERID_ProgramData, r"Microsoft\Windows Defender"),
        ];
        let dir = |(id, name): (&GUID, &str)| {
            // Not from the environment, which can come from any program. Both are per PC.
            // SAFETY: Windows allocates the text, which is freed once it is copied.
            unsafe {
                let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
                let text = p.to_string().ok();
                CoTaskMemFree(Some(p.0.cast()));
                Some(format!(r"{}\{name}", text?))
            }
        };
        places.into_iter().filter_map(dir).collect()
    })
}

/// Whether two paths are the same to Windows.
fn same(a: &str, b: &str) -> bool {
    fold(a) == fold(b)
}

/// From the path and facts only, no system call. `lasting` is for disable and block, which
/// refuse more.
///
/// A name alone never protects: a program can have any name, but only Windows can put a file into
/// the folders named here.
pub fn guard_of(meta: &AppMeta, lasting: bool) -> Option<Guard> {
    let path = &meta.path;
    if same(path, own_path()) {
        return Some(Guard::Own);
    }
    let Some((dir, file)) = path.rsplit_once('\\') else {
        // The parts of Windows without a file have no extension. A program whose file could not
        // be named is not one of them, and must not look protected. No rule can be made for it.
        return (lasting || !file_like(path)).then_some(Guard::NoPath);
    };
    let win = windows_dir();
    if win.is_empty() {
        return Some(Guard::Refused);
    }
    let at = |below: &str| same(dir, &format!("{win}{below}"));
    let stem = file
        .len()
        .checked_sub(4)
        .and_then(|n| file.split_at_checked(n));
    let stem = stem.filter(|s| s.1.eq_ignore_ascii_case(".exe"));
    let is = |names: &[&str]| stem.is_some_and(|s| names.iter().any(|n| same(n, s.0)));
    if is(&CORE) && (at("") || at(r"\System32")) {
        return Some(Guard::Core);
    }
    if meta.sign == Sign::Valid
        && meta.signer.starts_with("Microsoft ") // lang: no
        && defender().iter().any(|d| under(path, d))
    {
        return Some(Guard::Core);
    }
    if !lasting {
        return None;
    }
    let shell = r"WindowsPowerShell\v1.0";
    let windows = [
        String::new(),
        r"\System32".into(),
        r"\SysWOW64".into(),
        format!(r"\System32\{shell}"),
        format!(r"\SysWOW64\{shell}"),
    ];
    if (is(&CORE) || is(&NO_RULE)) && windows.iter().any(|d| at(d)) {
        return Some(Guard::Core);
    }
    // Another way to write a path could be one of the above. Windows never reports such a path.
    let odd = path.split(['\\', '/']).any(|p| p == "." || p == "..")
        || path.starts_with(r"\\?\")
        || path.starts_with(r"\\.\")
        || !is_file_path(path);
    odd.then_some(Guard::Refused)
}

/// Whether a name without a folder is that of a file.
fn file_like(name: &str) -> bool {
    name.contains('.')
}

/// Work for the control thread.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Job {
    /// Every process of the app, or only one.
    Kill {
        app: u32,
        only: Option<ProcKey>,
    },
    /// `root`, a process of the app, and everything it started. A protected process below it is
    /// left alone, with everything it started.
    KillTree {
        app: u32,
        root: ProcKey,
    },
    /// These processes, which can be of several apps: a row in the table, named after `app`.
    /// Protected ones are left alone, as with `KillTree`.
    KillRow {
        app: u32,
        procs: Vec<ProcKey>,
    },
    SuspendOne(u32, ProcKey),
    ResumeOne(u32, ProcKey),
    /// `Report::note` is the command line. Protected processes are answered too: it only reads.
    CommandLine(u32, ProcKey),
    /// What the app starts later, or the user starts of it, runs. Everything runs again when Task
    /// Control ends.
    Suspend(u32),
    Resume(u32),
    Disable(u32, bool),
    Network(u32, bool),
    /// `None` takes the rule away.
    Priority(u32, Option<Prio>),
    /// One bit for each logical processor. `None`: all cores again. A rule stays only with a
    /// mask and `keep`, so that the app gets it each time it starts.
    Cores {
        app: u32,
        mask: Option<u64>,
        keep: bool,
    },
    Look(u32),
    /// Efficiency mode on or off.
    Efficiency(u32, bool),
    /// The automatic rule of an app. `None` takes it away and undoes it.
    Auto(u32, Option<auto::Auto>),
    /// From `Watch`: an automatic rule starts or stops acting. `value`: what was measured.
    AutoAct {
        app: u32,
        on: bool,
        value: u64,
    },
    /// Saves the memory of a process of the app; `Report::note` is the file, and maybe a second line about it. `dump::now` tells
    /// how far it is, and `dump::cancel` stops it.
    Dump {
        app: u32,
        key: ProcKey,
    },
    /// What a dump would take, for the question before it: `Report::note` is
    /// `bytes needed|bytes free`. Refused as the dump would be.
    Estimate(u32, ProcKey),
    /// Shows the file in Explorer.
    Reveal(u32),
    /// Deletes a memory dump that this run has saved, and nothing else.
    DeleteDump(PathBuf),
    /// Ends the Explorer that is the taskbar and desktop, and sees that it is back.
    RestartShell,
    /// Starts the app from its file, with the rights of the user and without arguments. Only if the
    /// file is still the one that was seen running.
    Open(u32),
    /// The same after every process of it was ended. Nothing is ended if it could not be started.
    Restart(u32),
    /// From `Watch`: processes first seen, with their apps.
    Started(Vec<(ProcKey, u32)>),
    /// From `Watch`: processes that do not have the priority their rule gives them.
    Drifted(Vec<(ProcKey, u32)>),
    /// From the writer: the facts of this app have been read.
    Known(u32),
    /// Whether this app is a game: see `frames::known::ask`.
    Game(u32, bool),
    /// Made by `ask`: a job and the request ID its answer goes to, with `Shared::reply`.
    Asked(u64, Box<Job>),
    /// From the writer, once the history file is open: the stored rules, and when apps last used
    /// the network. `None`: there is no history, so rules hold for this run only.
    #[doc(hidden)]
    Loaded(Option<Stored>),
    Stop,
}

/// The rules, when apps last used the network, and the table `held` with the path of each app.
type Stored = (
    Vec<Rule>,
    Vec<(u32, i64)>,
    Vec<(ProcKey, String, auto::Held)>,
);

/// Sends `job` to the control thread and returns its request ID. The answer is `Reply::Action`,
/// or `Reply::App` for a `Look`. `None` when there is no such thread.
///
/// Ending programs has a thread of its own: this one may be waiting for the firewall, for the
/// history file or for a file on a network drive.
pub fn ask(shared: &Shared, owner: u8, job: Job) -> Option<u64> {
    let id = Shared::new_id(owner);
    let urgent = matches!(
        job,
        Job::Kill { .. } | Job::KillTree { .. } | Job::KillRow { .. }
    );
    let ender = shared.ender.get().filter(|_| urgent);
    let control = ender.or(shared.control.get())?;
    control.send(Job::Asked(id, Box::new(job))).ok()?;
    Some(id)
}

/// What an action really did.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Report {
    pub app: u32,
    /// Processes it worked for.
    pub done: u32,
    /// Process ID and reason. ID 0: the action as a whole, not one process.
    pub failed: Vec<(u32, String)>,
    /// Something to know although it worked.
    pub note: Option<String>,
}

impl Report {
    fn failed(app: u32, why: impl ToString) -> Report {
        Report {
            app,
            failed: vec![(0, why.to_string())],
            ..Report::default()
        }
    }
}

/// What the details panel shows and nothing stores.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Look {
    pub guard: Option<Guard>,
    pub more: facts::More,
    /// Running processes.
    pub procs: Vec<ProcLook>,
    /// The cores its processes have (0: they differ) and those of the PC. `None` on a PC with
    /// more than 64 logical processors, where they cannot be set.
    pub cores: Option<(u64, u64)>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ProcLook {
    pub key: ProcKey,
    /// Name of the user, empty when it is not known.
    pub user: String,
    /// Whether it has administrator rights. `None`: not known.
    pub elevated: Option<bool>,
}

/// What `glance` finds out about a process.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Glance {
    /// Windows runs it slowly to save power, if its priority is low too.
    pub slow: Option<bool>,
    /// The rest was asked for.
    pub all: bool,
    pub user: String,
    pub admin: Option<bool>,
    /// The command line.
    pub line: String,
}

/// Starts the control thread. It ends on `Job::Stop`. When it ends, and when the whole program
/// ends in any way, everything that is suspended runs again.
pub fn spawn(shared: Arc<Shared>, jobs: Receiver<Job>, block: block::Api) -> JoinHandle<()> {
    let run = move || {
        // For `block`. SAFETY: plain call; the thread ends with the program.
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Worker::new(shared, block).run(&jobs)
    };
    std::thread::Builder::new()
        .name("control".into())
        .spawn(run)
        .expect("the control thread could not be started")
}

/// Starts the thread that ends programs, before the ordinary ones. It ends on `Job::Stop`.
pub fn spawn_ender(shared: Arc<Shared>, jobs: Receiver<Job>) -> std::io::Result<JoinHandle<()>> {
    let run = move || {
        crate::sample::go_first();
        // The first use reads from the disk.
        own_path();
        defender();
        windows_dir();
        let worker = Worker::new(shared, block::Api::default());
        while let Ok(Job::Asked(id, job)) = jobs.recv() {
            let report = match *job {
                Job::Kill { app, only } => worker.kill(app, only),
                Job::KillTree { app, root } => worker.kill_tree(app, root),
                Job::KillRow { app, procs } => worker.kill_row(app, procs),
                _ => continue,
            };
            worker.answer(id, Reply::Action(report));
        }
    };
    std::thread::Builder::new().name("ender".into()).spawn(run)
}

fn unix_now() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |d| d.as_secs() as i64)
}

/// The path without short names like `PROGRA~1`. May block on a network drive.
fn long_path(path: &str) -> Option<String> {
    let w = wide(path)?;
    let mut buf = vec![0u16; 32768];
    // SAFETY: `w` is NUL-terminated, and the length of the buffer is passed with it.
    let n = unsafe { GetLongPathNameW(PCWSTR(w.as_ptr()), Some(&mut buf)) } as usize;
    (n > 0).then(|| buf.get(..n).map(String::from_utf16_lossy))?
}

/// Opens these processes of the app. One that has ended is left out, one that cannot be opened or
/// may not be acted on goes into the report. `seen` as in `Target::open`.
fn open_all(
    meta: &AppMeta,
    keys: &[ProcKey],
    seen: bool,
    right: PROCESS_ACCESS_RIGHTS,
    r: &mut Report,
) -> Vec<Target> {
    let mut out = Vec::new();
    for &key in keys {
        match Target::open(key, meta, seen, right) {
            Ok(t) => out.push(t),
            Err(No::Gone) => {}
            Err(e) => r.failed.push((key.pid, e.to_string())),
        }
    }
    out
}

/// Processes of the app that are not in `tried`, from Windows and not from the last tick.
fn others(meta: &AppMeta, tried: &HashSet<ProcKey>) -> Vec<ProcKey> {
    let mut snap = Snapshot::default();
    let Ok(procs) = snap.take() else {
        return Vec::new();
    };
    let file = fold(meta.path.rsplit('\\').next().unwrap_or(&meta.path));
    let mut keys: Vec<_> = procs
        .iter()
        .filter(|p| !tried.contains(&p.key) && fold(&p.image) == file)
        .map(|p| p.key)
        .collect();
    let right = PROCESS_QUERY_LIMITED_INFORMATION;
    keys.retain(|&k| Target::open(k, meta, false, right).is_ok());
    keys
}

/// Does `work` with these processes of the app, and then with those that have started meanwhile.
fn rounds(
    meta: &AppMeta,
    mut keys: Vec<ProcKey>,
    mut tried: HashSet<ProcKey>,
    right: PROCESS_ACCESS_RIGHTS,
    r: &mut Report,
    mut work: impl FnMut(Vec<Target>, &mut Report),
) {
    for round in 0..ROUNDS {
        keys.retain(|k| tried.insert(*k));
        let targets = open_all(meta, &keys, round == 0, right, r);
        work(targets, r);
        #[cfg(test)]
        tests::between_rounds();
        std::thread::sleep(AGAIN);
        keys = others(meta, &tried);
        if keys.is_empty() {
            return;
        }
    }
    let left = keys
        .iter()
        .map(|k| (k.pid, t!("It started again").to_string()));
    r.failed.extend(left);
}

/// Ends these processes and waits until they are gone.
fn end(targets: Vec<Target>, r: &mut Report) {
    end_held(&targets, r);
}

/// The same for processes that the caller keeps, so that their IDs are not given to others.
fn end_held(targets: &[Target], r: &mut Report) {
    let mut ending = Vec::new();
    // All at once: programs that watch each other start again what has ended.
    for t in targets {
        match t.end() {
            Ok(()) => ending.push(t),
            Err(No::Gone) => {}
            Err(e) => r.failed.push((t.pid(), e.to_string())),
        }
    }
    let until = Instant::now() + END_WAIT;
    for t in ending {
        if t.ended(until.saturating_duration_since(Instant::now())) {
            r.done += 1;
        } else {
            let why = t!("It has not ended yet").to_string();
            r.failed.push((t.pid(), why));
        }
    }
}

/// What the processes themselves say about being protected.
fn live_guard(meta: &AppMeta, keys: &[ProcKey]) -> Option<Guard> {
    keys.iter().find_map(|&key| {
        match Target::open(key, meta, true, PROCESS_QUERY_LIMITED_INFORMATION) {
            Err(No::Guarded(g)) => Some(g),
            Err(No::Windows(_)) => Some(Guard::Refused),
            Ok(_) | Err(No::Gone | No::Other | No::Said(_)) => None,
        }
    })
}

const MANY_CORES: &str = n!("Not available on PCs with more than 64 logical processors");

/// The mask to set. `all` is that of the PC and `groups` its processor groups.
fn core_mask(want: Option<u64>, all: u64, groups: u16) -> Result<u64, &'static str> {
    if groups != 1 || all == 0 {
        return Err(lang::get(MANY_CORES));
    }
    match want.unwrap_or(all) & all {
        0 => Err(t!("Choose at least one core")),
        mask => Ok(mask),
    }
}

/// The cores of the PC and its number of processor groups.
fn pc_cores() -> (u64, u16) {
    let (mut own, mut all) = (0, 0);
    // SAFETY: the pseudo handle of this process, and pointers to locals.
    unsafe {
        let _ = GetProcessAffinityMask(GetCurrentProcess(), &mut own, &mut all);
        (all as u64, GetActiveProcessorGroupCount())
    }
}

const NO_FOLDER: &str = n!("There is no safe folder to save it in");

/// The answer to `Job::Dump`, or to `Job::Estimate`. May take minutes.
fn dump_of(
    meta: Option<AppMeta>,
    key: ProcKey,
    dir: Option<&Path>,
    estimate: bool,
) -> Result<String, String> {
    let meta = meta.ok_or_else(|| No::Gone.to_string())?;
    let dir = dir.ok_or(lang::get(NO_FOLDER))?;
    let right = PROCESS_QUERY_INFORMATION | PROCESS_VM_READ;
    let t = Target::open(key, &meta, true, right).map_err(|e| e.to_string())?;
    if estimate {
        let needed = t.dump_size()?;
        let free = db::free_bytes(dir).ok_or(t!("Windows does not say how much space is free"))?;
        Ok(format!("{needed}|{free}"))
    } else {
        let saved = t.dump(dir, &meta.name)?;
        let mut note = saved.file.display().to_string();
        if saved.without_dotnet {
            note.push('\n');
            note += t!("It has no details about its .NET code.");
        }
        Ok(note)
    }
}

/// Whether `path` is the data folder `data`, or one that an installed copy uses, or lies inside.
fn in_data_folder(path: &str, data: Option<&Path>) -> bool {
    // Links and short names resolved where Windows can, and no difference of case.
    let real = |p: &Path| {
        let p = std::fs::canonicalize(p).unwrap_or_else(|_| p.into());
        let p = p.to_string_lossy().to_lowercase();
        PathBuf::from(p.strip_prefix(r"\\?\").unwrap_or(&p))
    };
    let path = real(Path::new(path));
    let folders = crate::place::all().into_iter();
    let mut folders = folders.chain(data.map(Path::to_path_buf));
    folders.any(|d| path.starts_with(real(&d)))
}

/// Opens Explorer at this file. Never in the data folder `data`: Explorer has no right to it,
/// asks for it, and a yes gives the user lasting rights, after which the folder is refused.
pub(crate) fn reveal(path: &str, data: Option<&Path>) -> Result<(), String> {
    // A quotation mark would end the argument early. No file name has one.
    if !is_file_path(path) || path.contains('"') {
        return Err(t!("This has no file").into());
    }
    if in_data_folder(path, data) {
        return Err(t!(
            "It is in the folder of Task Control's data, which only administrators may open"
        )
        .into());
    }
    if !Path::new(path).exists() {
        return Err(t!("The file is not there any more").into());
    }
    // No test opens a window.
    if cfg!(test) {
        return Ok(());
    }
    Command::new(format!(r"{}\explorer.exe", windows_dir()))
        .raw_arg(format!("/select,\"{path}\""))
        .spawn()
        .map(drop)
        .map_err(|e| e.to_string())
}

fn end_shell(pid: u32) -> Result<(), String> {
    let end = |t: Target| {
        t.end()?;
        if !t.ended(END_WAIT) {
            return Err(No::Said(t!("It has not ended yet")));
        }
        Ok(())
    };
    match Target::open_shell(pid).and_then(end) {
        Ok(()) | Err(No::Gone) => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// The steps of a shell restart, apart from Windows so that a test can check them. `shell` is the
/// process of the shell that runs now.
fn restart_with(
    shell: impl Fn() -> Option<u32>,
    end: impl FnOnce(u32) -> Result<(), String>,
    start: impl FnOnce() -> Result<Rights, String>,
    [back_wait, up_wait]: [Duration; 2],
) -> Report {
    let old = shell();
    let back = |wait: Duration| {
        let until = Instant::now() + wait;
        loop {
            if shell().is_some_and(|p| Some(p) != old) {
                return true;
            }
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let done = |note: Option<String>| Report {
        done: 1,
        note,
        ..Report::default()
    };
    // Without a shell there is nothing to end.
    if let Some(pid) = old {
        if let Err(e) = end(pid) {
            return Report::failed(0, e);
        }
        if back(back_wait) {
            return done(None);
        }
    }
    match start() {
        Err(e) => Report::failed(0, format!("{} ({e})", lang::get(NO_SHELL))),
        Ok(_) if !back(up_wait) => Report::failed(0, lang::get(NO_SHELL)),
        Ok(Rights::Reduced(account)) => done(Some(reduced(&account))),
        Ok(_) => done(None),
    }
}

fn reduced(account: &str) -> String {
    tf!(
        "Started with reduced rights of {account}",
        account = account
    )
}

/// The steps of `Job::Open` and `Job::Restart`. `known` is the SHA-256 of the file that ran.
fn open_again(
    app: u32,
    meta: &AppMeta,
    known: Option<[u8; 32]>,
    kill: Option<impl FnOnce() -> Report>,
    start: impl FnOnce(&launch::Found) -> Result<Rights, String>,
) -> Report {
    if let Some(guard) = guard_of(meta, false) {
        return Report::failed(app, guard);
    }
    if !meta.package.is_empty() {
        return Report::failed(app, t!("Open this app from the Start menu"));
    }
    // Held until it has started: while we have it, nobody can write to it or put another in its place.
    const READ_ONLY: u32 = 1; // FILE_SHARE_READ
    let Ok((mut file, _)) = crate::open::local(&meta.path, READ_ONLY) else {
        return Report::failed(
            app,
            t!("Its file cannot be read. It may be gone or on another PC"),
        );
    };
    match (known, facts::sha256(&mut file)) {
        (Some(was), Some(is)) if was == is => {}
        (None, _) => return Report::failed(app, t!("Its file has not been checked yet")),
        _ => {
            let why = t!("Its file has changed since it ran. Open it yourself if you trust it");
            return Report::failed(app, why);
        }
    }
    let found = match launch::find(&format!("\"{}\"", meta.path)) {
        Ok(found) => found,
        Err(e) => return Report::failed(app, e),
    };
    let mut report = kill.map_or_else(
        || Report {
            app,
            ..Report::default()
        },
        |kill| kill(),
    );
    if !report.failed.is_empty() {
        return report;
    }
    report.note = None;
    match start(&found) {
        Ok(rights) => {
            report.done = report.done.max(1);
            if let Rights::Reduced(account) = rights {
                report.note = Some(reduced(&account));
            }
        }
        Err(e) => report
            .failed
            .push((0, tf!("It could not be started: {why}", why = e))),
    }
    drop(file);
    report
}

/// `Job::Loaded` is sent when this is dropped, also if the database never ran the job.
struct Load(Sender<Job>, Option<Stored>);

impl Load {
    fn give(&mut self, stored: Stored) {
        self.1 = Some(stored);
    }
}

impl Drop for Load {
    fn drop(&mut self) {
        let _ = self.0.send(Job::Loaded(self.1.take()));
    }
}

/// The stored rules that Windows does not have, so that nothing tells whether we made them.
pub(crate) fn rules_of_ours_alone(conn: &Connection) -> rusqlite::Result<Vec<Rule>> {
    // Not in version 1.
    let sql = "SELECT count(*) FROM sqlite_master WHERE name='rule'";
    if conn.query_row(sql, [], |r| r.get::<_, i64>(0))? == 0 {
        return Ok(Vec::new());
    }
    let mut rules = stored(conn)?.0;
    rules.retain(|r| ours_alone(r.kind));
    Ok(rules)
}

/// Windows has nothing to compare them with.
fn ours_alone(kind: RuleKind) -> bool {
    matches!(
        kind,
        RuleKind::Priority | RuleKind::Cores | RuleKind::Efficiency | RuleKind::Auto
    )
}

fn stored(conn: &Connection) -> rusqlite::Result<Stored> {
    let mut stmt = conn.prepare("SELECT id,kind,path,value,undo,origin FROM rule ORDER BY id")?;
    let rows = stmt.query_map([], |r| {
        let kind = RuleKind::from_stored(r.get(1)?);
        let rule = kind.map(|kind| -> rusqlite::Result<Rule> {
            Ok(Rule {
                id: r.get(0)?,
                kind,
                path: r.get(2)?,
                value: r.get(3)?,
                undo: r.get(4)?,
                origin: r.get(5)?,
                holds: true,
            })
        });
        rule.transpose()
    })?;
    let rules: rusqlite::Result<Vec<_>> = rows.collect();
    let mut stmt = conn.prepare("SELECT app,last FROM activity WHERE kind=?1")?;
    let net = stmt.query_map([Activity::Net as i64], |r| Ok((r.get(0)?, r.get(1)?)))?;
    // Kinds that only a newer version knows are left alone.
    Ok((
        rules?.into_iter().flatten().collect(),
        net.collect::<rusqlite::Result<_>>()?,
        Vec::new(),
    ))
}

struct Worker {
    shared: Arc<Shared>,
    block: block::Api,
    /// Every rule with its app.
    rules: Vec<(u32, Rule)>,
    guards: HashMap<u32, Guard>,
    /// What is suspended, by app. Dropping a `Frozen` lets its process run.
    frozen: HashMap<u32, Vec<(Target, Frozen)>>,
    /// Jobs that need the rules, until those have been read.
    waiting: Option<Vec<Job>>,
    /// Since when Windows has not said which rules it has.
    unsure: Option<Instant>,
    /// When the network use was stored last: on the clock, and for the timer.
    kept: (i64, Instant),
    /// What processes had before efficiency mode or an automatic rule has changed them.
    held: HashMap<ProcKey, auto::Held>,
    /// The apps whose automatic rule acts, and the text of its event.
    acting: HashMap<u32, (auto::Acting, String)>,
    /// The user knows that the rules cannot act.
    said: bool,
    /// When `held` was last gone through.
    tidied: Instant,
}

impl Worker {
    fn new(shared: Arc<Shared>, block: block::Api) -> Worker {
        Worker {
            shared,
            block,
            rules: Vec::new(),
            guards: HashMap::new(),
            frozen: HashMap::new(),
            waiting: Some(Vec::new()),
            unsure: None,
            kept: (0, Instant::now()),
            held: HashMap::new(),
            acting: HashMap::new(),
            said: false,
            tidied: Instant::now(),
        }
    }

    fn run(mut self, jobs: &Receiver<Job>) {
        self.load();
        loop {
            let nap = if self.frozen.is_empty() && self.acting.is_empty() {
                NAP
            } else {
                NAP_PAUSED
            };
            match jobs.recv_timeout(nap) {
                Ok(Job::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(job) => self.take(job),
                Err(RecvTimeoutError::Timeout) => {}
            }
            self.idle();
        }
        // First, because `Threads::stop` does not wait long.
        self.rest_all("Task Control was closed"); // lang: no
        self.keep_net();
        let waiting = self.waiting.take().unwrap_or_default();
        for job in waiting.into_iter().chain(jobs.try_iter()) {
            if let Job::Asked(id, _) = job {
                self.shared.reply(id, Reply::Failed);
            }
        }
    }

    /// Asks for the stored rules. `Job::Loaded` is the answer, also when there are none.
    fn load(&mut self) {
        let Some(tx) = self.shared.control.get() else {
            return self.take(Job::Loaded(None));
        };
        let mut load = Load(tx.clone(), None);
        self.shared.write_db(Box::new(move |db| {
            let mut all = stored(db.conn())?;
            all.2 = auto::held(db.conn()).unwrap_or_default();
            load.give(all);
            Ok(Reply::Done)
        }));
    }

    fn take(&mut self, job: Job) {
        let what = match &job {
            Job::Asked(_, inner) => inner,
            job => job,
        };
        let ruled = matches!(
            what,
            Job::Disable(..)
                | Job::Network(..)
                | Job::Priority(..)
                | Job::Efficiency(..)
                | Job::Auto(..)
                | Job::AutoAct { .. }
                | Job::Cores { .. }
                | Job::Started(_)
                | Job::Drifted(_)
                | Job::Known(_)
        );
        if let (true, Some(waiting)) = (ruled, &mut self.waiting) {
            return waiting.push(job);
        }
        let (id, job) = match job {
            Job::Asked(id, job) => (id, *job),
            job => (0, job),
        };
        let report = match job {
            Job::Kill { app, only } => self.kill(app, only),
            Job::KillTree { app, root } => self.kill_tree(app, root),
            Job::KillRow { app, procs } => self.kill_row(app, procs),
            // The program begins again after it, and they would run.
            Job::Suspend(app) | Job::SuspendOne(app, _) if place::shown().is_some() => {
                Report::failed(app, lang::get(dump::MOVING))
            }
            // The same with what an update closes.
            Job::Suspend(app) | Job::SuspendOne(app, _) if update::installing(&self.shared) => {
                Report::failed(app, lang::get(update::INSTALLING))
            }
            Job::SuspendOne(app, key) => self.suspend_one(app, key),
            Job::ResumeOne(app, key) => self.resume_one(app, key),
            Job::CommandLine(app, key) => self.command_line(app, key),
            Job::Suspend(app) => self.suspend(app),
            Job::Resume(app) => self.resume(app),
            Job::Disable(app, on) => self.lasting(app, RuleKind::Disable, on),
            Job::Network(app, on) => self.lasting(app, RuleKind::Network, on),
            Job::Priority(app, prio) => self.priority(app, prio),
            Job::Cores { app, mask, keep } => self.cores(app, mask, keep),
            Job::Efficiency(app, on) => self.efficiency(app, on),
            Job::Auto(app, rule) => self.auto(app, rule),
            Job::Look(app) => return self.look(id, app),
            Job::Game(app, fresh) => return known::look(&self.shared, app, fresh),
            Job::Dump { app, key } => return self.dump(id, app, key, false),
            Job::Estimate(app, key) => return self.dump(id, app, key, true),
            Job::Reveal(app) => return self.reveal(id, app),
            Job::DeleteDump(file) => return self.delete_dump(id, file),
            Job::RestartShell => return self.restart_shell(id),
            Job::Open(app) => return self.open(id, app, false),
            Job::Restart(app) => return self.open(id, app, true),
            job => {
                match job {
                    Job::Started(procs) => self.started(&procs),
                    Job::Drifted(procs) => self.hold_all(&procs),
                    Job::AutoAct { app, on, value } => self.auto_act(app, on, value),
                    Job::Known(app) => self.known(app),
                    Job::Loaded(stored) => self.loaded(stored),
                    _ => {}
                }
                self.publish();
                return self.answer(id, Reply::Done);
            }
        };
        // The new state is there when the answer comes.
        self.publish();
        self.answer(id, Reply::Action(report));
    }

    fn answer(&self, id: u64, reply: Reply) {
        if id != 0 {
            self.shared.reply(id, reply);
        }
    }

    /// Shows the others what is in force now.
    fn publish(&self) {
        let mut new = Rules::default();
        for (app, rule) in &self.rules {
            new.apps.entry(*app).or_default().add(rule);
            new.list.push(rule.clone());
        }
        for (app, act) in &self.acting {
            new.apps.entry(*app).or_default().acting = Some(act.0);
        }
        for (app, list) in &self.frozen {
            let state = new.apps.entry(*app).or_default();
            state.paused = true;
            state.partly = self.running(*app).len() > list.len();
            state.frozen = list.iter().map(|(t, _)| t.key()).collect();
            state.frozen.sort_by_key(|k| (k.pid, k.start));
        }
        for (app, guard) in &self.guards {
            new.apps.entry(*app).or_default().guard = Some(*guard);
        }
        let mut rules = lock(&self.shared.rules);
        if *rules != new {
            *rules = new;
            drop(rules);
            self.shared.rules_gen.fetch_add(1, Release);
        }
    }

    /// What comes round without a job.
    fn idle(&mut self) {
        if !self.frozen.is_empty() {
            self.frozen.retain(|_, list| {
                list.retain(|(t, _)| !t.ended(Duration::ZERO));
                !list.is_empty()
            });
            self.publish();
        }
        if !self.acting.is_empty() && self.shared.paused.load(SeqCst) {
            self.rest_all("Recording was paused"); // lang: no
            self.publish();
        }
        if !self.held.is_empty() && self.tidied.elapsed() >= NAP {
            self.tidy();
        }
        if self.unsure.is_some_and(|t| t.elapsed() >= NAP) {
            self.compare();
            self.publish();
        }
        if self.kept.1.elapsed() >= KEEP_NET {
            self.keep_net();
        }
    }

    /// Stores when apps last used the network, if that is newer than what is stored.
    fn keep_net(&mut self) {
        let now = unix_now();
        let since = std::mem::replace(&mut self.kept, (now, Instant::now())).0;
        let rows: Vec<(u32, i64)> = lock(&self.shared.activity)
            .iter()
            .map(|(&app, last)| (app, last[Activity::Net as usize].min(now)))
            .filter(|&(_, last)| last > 0 && last >= since)
            .collect();
        if rows.is_empty() {
            return;
        }
        self.shared.write_db(Box::new(move |db| {
            let tx = db.conn().transaction()?;
            {
                let mut stmt = tx.prepare_cached(
                    "INSERT INTO activity(app,kind,last) VALUES(?1,?2,?3)
                     ON CONFLICT DO UPDATE SET last=max(last,excluded.last)",
                )?;
                for (app, last) in rows {
                    stmt.execute((app, Activity::Net as i64, last))?;
                }
            }
            tx.commit()?;
            Ok(Reply::Done)
        }));
    }

    /// Runs `job` on the history file. `None` if it could not be done, or not in time.
    fn db<T: Send + 'static>(
        &self,
        job: impl FnOnce(&mut Db) -> rusqlite::Result<T> + Send + 'static,
    ) -> Option<T> {
        let (tx, rx) = channel();
        self.shared.write_db(Box::new(move |db| {
            let _ = tx.send(job(db)?);
            Ok(Reply::Done)
        }));
        rx.recv_timeout(SAVE_WAIT).ok()
    }

    fn meta(&self, app: u32) -> Option<AppMeta> {
        lock(&self.shared.apps).meta(app).cloned()
    }

    fn app_of(&self, path: &str) -> u32 {
        lock(&self.shared.apps).intern(path)
    }

    fn running(&self, app: u32) -> Vec<ProcKey> {
        let live = lock(&self.shared.live);
        let mine = live.procs.iter().filter(|p| *p.1 == app);
        mine.map(|p| *p.0).collect()
    }

    fn rule(&self, app: u32, kind: RuleKind) -> Option<&Rule> {
        let mut all = self.rules.iter();
        all.find(|(a, r)| *a == app && r.kind == kind)
            .map(|(_, r)| r)
    }

    /// Whether the sampler has seen this process as one of the app.
    fn mine(&self, app: u32, key: ProcKey) -> bool {
        lock(&self.shared.live).procs.get(&key) == Some(&app)
    }

    /// A process of the app that was named one by one, opened.
    fn one(&self, app: u32, key: ProcKey, right: PROCESS_ACCESS_RIGHTS) -> Result<Target, No> {
        let meta = self.meta(app).filter(|_| self.mine(app, key));
        Target::open(key, &meta.ok_or(No::Gone)?, true, right)
    }

    fn kill_tree(&self, app: u32, root: ProcKey) -> Report {
        let mut r = Report {
            app,
            ..Report::default()
        };
        // A protected root: nothing of the tree is touched.
        let first = match self.one(app, root, PROCESS_TERMINATE) {
            Ok(t) => t,
            Err(e) => {
                r.failed.push((root.pid, e.to_string()));
                return r;
            }
        };
        let procs = lock(&self.shared.live).proc_now.clone();
        let below = model::below(&procs, root);
        let tried = below.iter().copied().chain([root]).collect();
        let below = below.into_iter().skip(1);
        self.kill_all(r, vec![first], below, &procs, tried)
    }

    fn kill_row(&self, app: u32, keys: Vec<ProcKey>) -> Report {
        let r = Report {
            app,
            ..Report::default()
        };
        let procs = lock(&self.shared.live).proc_now.clone();
        // What runs already and is not in the row stays, also when one of the row has started it.
        let tried = procs.iter().map(|p| p.key).collect();
        self.kill_all(r, Vec::new(), keys, &procs, tried)
    }

    /// Ends `held` and `keys`, which are among `procs`, and what they start meanwhile. None of
    /// `tried` counts as that.
    fn kill_all(
        &self,
        mut r: Report,
        mut held: Vec<Target>,
        keys: impl IntoIterator<Item = ProcKey>,
        procs: &[ProcNow],
        mut tried: HashSet<ProcKey>,
    ) -> Report {
        let mut spared = HashSet::new();
        for key in keys {
            let Some(p) = procs.iter().find(|p| p.key == key) else {
                continue;
            };
            if spared.contains(&p.parent) {
                spared.insert(key.pid);
                r.failed.push((key.pid, lang::get(BELOW_GUARDED).into()));
                continue;
            }
            // With the facts of its own app.
            let opened = match self.meta(p.app) {
                Some(meta) => Target::open(key, &meta, true, PROCESS_TERMINATE),
                None => Err(No::Guarded(Guard::Refused)),
            };
            match opened {
                Ok(t) => held.push(t),
                Err(No::Gone) => {}
                Err(e) => {
                    spared.insert(key.pid);
                    r.failed.push((key.pid, e.to_string()));
                }
            }
        }
        end_held(&held, &mut r);
        // What was started while we were at it.
        for round in 0..=ROUNDS {
            std::thread::sleep(AGAIN);
            let mut snap = Snapshot::default();
            let Ok(now) = snap.take() else {
                break;
            };
            let parents: HashMap<u32, i64> =
                held.iter().map(|t| (t.pid(), t.key().start)).collect();
            let new: Vec<ProcKey> = now
                .iter()
                .filter(|p| parents.get(&p.parent).is_some_and(|&s| s <= p.key.start))
                .map(|p| p.key)
                .filter(|k| tried.insert(*k))
                .collect();
            if new.is_empty() {
                break;
            }
            if round == ROUNDS {
                let left = new
                    .iter()
                    .map(|k| (k.pid, t!("It started again").to_string()));
                r.failed.extend(left);
                break;
            }
            let mut more = Vec::new();
            for key in new {
                let meta = target::path_of(key).and_then(|p| self.meta(self.app_of(&p)));
                let Some(meta) = meta else {
                    continue;
                };
                match Target::open(key, &meta, false, PROCESS_TERMINATE) {
                    Ok(t) => more.push(t),
                    Err(No::Gone) => {}
                    Err(e) => r.failed.push((key.pid, e.to_string())),
                }
            }
            end_held(&more, &mut r);
            held.extend(more);
        }
        r
    }

    fn suspend_one(&mut self, app: u32, key: ProcKey) -> Report {
        let mut r = Report {
            app,
            ..Report::default()
        };
        let held = self.frozen.get(&app);
        if held.is_some_and(|l| l.iter().any(|(t, _)| t.key() == key)) {
            r.note = Some(t!("It is suspended already").into());
            return r;
        }
        let right = PROCESS_SUSPEND_RESUME | PROCESS_SET_INFORMATION;
        let frozen = self
            .one(app, key, right)
            .and_then(|t| t.freeze().map(|f| (t, f)));
        match frozen {
            Ok(one) => {
                r.done = 1;
                self.frozen.entry(app).or_default().push(one);
            }
            Err(e) => r.failed.push((key.pid, e.to_string())),
        }
        r
    }

    fn resume_one(&mut self, app: u32, key: ProcKey) -> Report {
        let mut r = Report {
            app,
            ..Report::default()
        };
        if let Some(list) = self.frozen.get_mut(&app) {
            list.retain(|(t, _)| {
                let this = t.key() == key;
                r.done += u32::from(this && !t.ended(Duration::ZERO));
                !this
            });
            if list.is_empty() {
                self.frozen.remove(&app);
            }
        }
        if r.done == 0 {
            r.note = Some(t!("It was not suspended").into());
        }
        r
    }

    fn command_line(&self, app: u32, key: ProcKey) -> Report {
        let line = if self.mine(app, key) {
            target::command_line(key)
        } else {
            Err(No::Gone)
        };
        let mut r = Report {
            app,
            ..Report::default()
        };
        match line {
            Ok(text) => (r.done, r.note) = (1, Some(text)),
            Err(e) => r.failed.push((key.pid, e.to_string())),
        }
        r
    }

    fn kill(&self, app: u32, only: Option<ProcKey>) -> Report {
        let Some(meta) = self.meta(app) else {
            return Report::failed(app, No::Gone);
        };
        let mut r = Report {
            app,
            ..Report::default()
        };
        if let Some(key) = only {
            match self.one(app, key, PROCESS_TERMINATE) {
                Ok(t) => end(vec![t], &mut r),
                Err(e) => r.failed.push((key.pid, e.to_string())),
            }
        } else {
            let keys = self.running(app);
            rounds(&meta, keys, HashSet::new(), PROCESS_TERMINATE, &mut r, end);
        }
        if r.done == 0 && r.failed.is_empty() {
            r.note = Some(t!("It was not running any more").into());
        }
        r
    }

    fn suspend(&mut self, app: u32) -> Report {
        let Some(meta) = self.meta(app) else {
            return Report::failed(app, No::Gone);
        };
        let mut r = Report {
            app,
            ..Report::default()
        };
        let held = self.frozen.remove(&app).unwrap_or_default();
        let tried: HashSet<_> = held.iter().map(|(t, _)| t.key()).collect();
        let mut list = held;
        let right = PROCESS_SUSPEND_RESUME | PROCESS_SET_INFORMATION;
        let keys = self.running(app);
        rounds(&meta, keys, tried, right, &mut r, |targets, r| {
            for t in targets {
                match t.freeze() {
                    Ok(f) => {
                        r.done += 1;
                        list.push((t, f));
                    }
                    Err(No::Gone) => {}
                    Err(e) => r.failed.push((t.pid(), e.to_string())),
                }
            }
        });
        if r.done == 0 && r.failed.is_empty() {
            let why = if list.is_empty() {
                t!("It is not running")
            } else {
                t!("It is suspended already")
            };
            r.note = Some(why.into());
        }
        if !list.is_empty() {
            self.frozen.insert(app, list);
        }
        r
    }

    fn resume(&mut self, app: u32) -> Report {
        let list = self.frozen.remove(&app).unwrap_or_default();
        let done = list
            .iter()
            .filter(|(t, _)| !t.ended(Duration::ZERO))
            .count() as u32;
        Report {
            app,
            done,
            failed: Vec::new(),
            note: (done == 0).then(|| t!("It was not suspended").into()),
        }
    }

    /// Makes a rule in Windows. The text says when it has no effect now.
    fn make(&self, kind: RuleKind, meta: &AppMeta) -> Result<Option<String>, String> {
        if kind == RuleKind::Disable {
            return (self.block.disable)(&meta.path).map(|()| None);
        }
        let note = match (self.block.cut)(&meta.path, &meta.name)? {
            Firewall::On => return Ok(None),
            Firewall::Off => {
                t!("Windows Firewall is off. The network is blocked once you turn it on.")
            }
            Firewall::Managed => {
                t!("Windows Firewall is managed by your organization, so this may have no effect.")
            }
        };
        Ok(Some(note.into()))
    }

    fn unmake(&self, kind: RuleKind, path: &str) -> Result<(), String> {
        match kind {
            RuleKind::Disable => (self.block.enable)(path),
            RuleKind::Network => (self.block.uncut)(path),
            RuleKind::Priority | RuleKind::Cores | RuleKind::Efficiency | RuleKind::Auto => Ok(()),
        }
    }

    /// Takes a new rule into the list and the database. False if it could not be stored.
    fn add(&mut self, app: u32, mut rule: Rule) -> bool {
        rule.id = self.rules.iter().map(|(_, r)| r.id).max().unwrap_or(0) + 1;
        self.rules.push((app, rule.clone()));
        let save = move |db: &mut Db| {
            let now = unix_now();
            // An app that is known only from its rule in Windows.
            db.insert_app(app, &rule.path, now)?;
            db.insert_rule(&rule, now)
        };
        self.db(save).is_some()
    }

    /// Disable and block, on and off.
    fn lasting(&mut self, app: u32, kind: RuleKind, on: bool) -> Report {
        if !on {
            return self.lift(app, kind);
        }
        let Some(meta) = self.meta(app) else {
            return Report::failed(app, No::Gone);
        };
        let guard = guard_of(&meta, true).or_else(|| live_guard(&meta, &self.running(app)));
        if let Some(guard) = guard {
            return Report::failed(app, guard);
        }
        // Windows first. Also when there is a rule: another program may have removed it.
        let mut note = match self.make(kind, &meta) {
            Ok(note) => note,
            Err(e) => return Report::failed(app, e),
        };
        let old = self
            .rules
            .iter_mut()
            .find(|(a, r)| *a == app && r.kind == kind);
        let saved = match old {
            Some((_, rule)) => {
                rule.holds = true;
                true
            }
            None => self.add(app, new_rule(kind, &meta.path)),
        };
        if !saved {
            unsaved(&mut note);
        }
        let mut r = Report {
            app,
            ..Report::default()
        };
        if kind == RuleKind::Disable {
            r = self.kill(app, None);
        }
        r.note = note;
        r
    }

    /// Takes the rule of this path away. Those that would bring it back at the next start of the app
    /// stay in force, but only for their own paths from now on.
    fn lift(&mut self, app: u32, kind: RuleKind) -> Report {
        let mut r = Report {
            app,
            ..Report::default()
        };
        let Some(rule) = self.rule(app, kind).cloned() else {
            r.note = Some(t!("There was nothing to turn off").into());
            return r;
        };
        if let Err(e) = self.unmake(kind, &rule.path) {
            r.failed.push((0, format!("{}: {e}", rule.path)));
            return r;
        }
        self.rules.retain(|(_, r)| r.id != rule.id);
        let back = self.would_bring_back(app, &rule);
        let pin: Vec<i64> = back.into_iter().map(|(_, id)| id).collect();
        for (_, r) in self.rules.iter_mut().filter(|(_, r)| pin.contains(&r.id)) {
            r.value = block::PINNED;
        }
        let save = move |db: &mut Db| {
            let sql = "UPDATE rule SET value=?2 WHERE id=?1";
            for id in pin {
                db.conn().execute(sql, (id, block::PINNED))?;
            }
            db.conn().execute("DELETE FROM rule WHERE id=?1", [rule.id])
        };
        if self.db(save).is_none() {
            unsaved(&mut r.note);
        }
        r
    }

    /// The other rules of this kind, each with its app, that `block::moved` would extend to this app
    /// again.
    fn would_bring_back(&self, app: u32, rule: &Rule) -> Vec<(u32, i64)> {
        // The package of an app may not be known yet, so the origin counts too.
        let root = |r: &Rule| r.origin.unwrap_or(r.id);
        let meta = self.meta(app);
        let back = |a: u32, r: &Rule| {
            let old = self.meta(a);
            r.kind == rule.kind
                && r.id != rule.id
                && (root(r) == root(rule)
                    || old
                        .zip(meta.as_ref())
                        .is_some_and(|(old, new)| block::reaches(&old, new)))
        };
        let all = self.rules.iter().filter(|(a, r)| back(*a, r));
        all.map(|(a, r)| (*a, r.id)).collect()
    }

    /// Deletes rules from the database.
    fn forget(&self, ids: Vec<i64>) -> bool {
        let delete = move |db: &mut Db| {
            for id in ids {
                db.conn().execute("DELETE FROM rule WHERE id=?1", [id])?;
            }
            Ok(())
        };
        self.db(delete).is_some()
    }

    fn priority(&mut self, app: u32, want: Option<Prio>) -> Report {
        let Some(meta) = self.meta(app) else {
            return Report::failed(app, No::Gone);
        };
        let mut r = Report {
            app,
            ..Report::default()
        };
        let old = self.rule(app, RuleKind::Priority).cloned();
        let class = match (want, &old) {
            (Some(p), _) => {
                // A rule is for a path, and a bare name is none.
                let bare = (!is_file_path(&meta.path)).then_some(Guard::NoPath);
                if let Some(guard) = guard_of(&meta, false).or(bare) {
                    return Report::failed(app, guard);
                }
                p
            }
            (None, Some(rule)) => rule
                .undo
                .and_then(Prio::from_stored)
                .unwrap_or(Prio::Normal),
            (None, None) => {
                r.note = Some(t!("There was nothing to turn off").into());
                return r;
            }
        };
        let keys = self.running(app);
        let targets = open_all(&meta, &keys, true, PROCESS_SET_INFORMATION, &mut r);
        let had = |t: &Target| self.held.get(&t.key()).map(|h| h.prio);
        let before = targets.first().and_then(|t| had(t).or_else(|| t.class()));
        // While efficiency mode or an automatic rule is on, this waits for its end.
        let waits = self.state(app).want().changes();
        if waits && want.is_some() {
            let what = match self.state(app).efficiency {
                true => t!("This waits for as long as efficiency mode is on."),
                false => t!("This waits for as long as its automatic rule is acting."),
            };
            r.note = Some(what.into());
        } else if let (true, Some(rule)) = (waits, &old) {
            self.own_again(app, rule.value, class);
        }
        for t in targets.iter().filter(|_| !waits) {
            match t.set_class(class) {
                Ok(()) => r.done += 1,
                Err(No::Gone) => {}
                Err(e) => r.failed.push((t.pid(), e.to_string())),
            }
        }
        let saved = match (want, old) {
            // Windows took it for none of them: then it is not the state either.
            (Some(_), _) if r.done == 0 && !r.failed.is_empty() => return r,
            (Some(p), Some(rule)) => {
                let id = rule.id;
                for (_, r) in self.rules.iter_mut().filter(|(_, r)| r.id == id) {
                    r.value = p as i64;
                }
                let set = move |db: &mut Db| {
                    let sql = "UPDATE rule SET value=?2 WHERE id=?1";
                    db.conn().execute(sql, (id, p as i64))
                };
                self.db(set).is_some()
            }
            (Some(p), None) => {
                let mut rule = new_rule(RuleKind::Priority, &meta.path);
                rule.value = p as i64;
                rule.undo = before.map(|b| b as i64);
                self.add(app, rule)
            }
            (None, Some(rule)) => {
                self.rules.retain(|(_, r)| r.id != rule.id);
                self.forget(vec![rule.id])
            }
            (None, None) => true,
        };
        if !saved {
            unsaved(&mut r.note);
        }
        r
    }

    fn cores(&mut self, app: u32, want: Option<u64>, keep: bool) -> Report {
        let Some(meta) = self.meta(app) else {
            return Report::failed(app, No::Gone);
        };
        let (all, groups) = pc_cores();
        let mask = match core_mask(want, all, groups) {
            Ok(mask) => mask,
            Err(why) => return Report::failed(app, why),
        };
        let keep = keep && want.is_some();
        // Taking a rule away is always allowed, as for priority.
        if want.is_some() {
            // A rule is for a path, and a bare name is none.
            let bare = (keep && !is_file_path(&meta.path)).then_some(Guard::NoPath);
            if let Some(guard) = guard_of(&meta, false).or(bare) {
                return Report::failed(app, guard);
            }
        }
        let mut r = Report {
            app,
            ..Report::default()
        };
        let keys = self.running(app);
        let targets = open_all(&meta, &keys, true, PROCESS_SET_INFORMATION, &mut r);
        for t in &targets {
            match t.set_cores(mask) {
                Ok(()) => r.done += 1,
                Err(No::Gone) => {}
                Err(e) => r.failed.push((t.pid(), e.to_string())),
            }
        }
        // Windows took it for none of them: then it is not the state either.
        if r.done == 0 && !r.failed.is_empty() {
            return r;
        }
        let saved = match (keep, self.rule(app, RuleKind::Cores).cloned()) {
            (true, Some(rule)) => {
                let id = rule.id;
                for (_, r) in self.rules.iter_mut().filter(|(_, r)| r.id == id) {
                    r.value = mask as i64;
                }
                let set = move |db: &mut Db| {
                    let sql = "UPDATE rule SET value=?2 WHERE id=?1";
                    db.conn().execute(sql, (id, mask as i64))
                };
                self.db(set).is_some()
            }
            (true, None) => {
                let mut rule = new_rule(RuleKind::Cores, &meta.path);
                rule.value = mask as i64;
                self.add(app, rule)
            }
            (false, Some(rule)) => {
                self.rules.retain(|(_, r)| r.id != rule.id);
                self.forget(vec![rule.id])
            }
            (false, None) => true,
        };
        if !saved {
            unsaved(&mut r.note);
        }
        if r.done == 0 && !keep {
            r.note = Some(t!("It was not running any more").into());
        }
        r
    }

    /// Gives these processes what their apps have rules for.
    fn hold_all(&mut self, procs: &[(ProcKey, u32)]) {
        let mut all: HashMap<u32, Vec<ProcKey>> = HashMap::new();
        for &(key, app) in procs {
            self.hold(key, app);
            if self.state(app).want().changes() {
                all.entry(app).or_default().push(key);
            }
        }
        for (app, keys) in all {
            self.settle(app, &keys, &mut Report::default());
        }
    }

    /// Gives one process the priority and the cores its app has rules for.
    fn hold(&self, key: ProcKey, app: u32) {
        let prio = match self.state(app).want() {
            Want::Own(prio) => prio,
            _ => None,
        };
        // A rule of another PC may name cores that this one does not have.
        let (all, groups) = pc_cores();
        let rule = self.rule(app, RuleKind::Cores);
        let cores = rule.and_then(|r| core_mask(Some(r.value as u64), all, groups).ok());
        if prio.is_none() && cores.is_none() {
            return;
        }
        let Some(meta) = self.meta(app) else {
            return;
        };
        // A priority that does not work shows up as the next drift, and `Watch` counts those.
        if let Ok(t) = Target::open(key, &meta, true, PROCESS_SET_INFORMATION) {
            if let Some(prio) = prio {
                let _ = t.set_class(prio);
            }
            if let Some(mask) = cores {
                let _ = t.set_cores(mask);
            }
        }
    }

    fn started(&mut self, procs: &[(ProcKey, u32)]) {
        let mut stop: HashMap<u32, Vec<ProcKey>> = HashMap::new();
        for &(key, app) in procs {
            let Some(meta) = self.meta(app) else {
                continue;
            };
            if guard_of(&meta, false).is_none() {
                let mut guard = live_guard(&meta, &[key]);
                if guard.is_none() && self.guards.contains_key(&app) {
                    guard = live_guard(&meta, &self.running(app));
                }
                match guard {
                    Some(g) => self.guards.insert(app, g),
                    None => self.guards.remove(&app),
                };
            }
            if self.is_disabled(app, &meta) {
                stop.entry(app).or_default().push(key);
            }
        }
        self.hold_all(procs);
        // The second net: Windows does not stop every way to start a program.
        for (app, mut keys) in stop {
            if let Some(meta) = self.meta(app) {
                keys.extend(self.running(app));
                let mut r = Report::default();
                rounds(&meta, keys, HashSet::new(), PROCESS_TERMINATE, &mut r, end);
            }
        }
    }

    /// Whether the app has a disable rule that holds. A program started by its short name is
    /// another app here, but the same file.
    fn is_disabled(&self, app: u32, meta: &AppMeta) -> bool {
        let mut rules = self.rules.iter();
        let mut any = |path: &str, app: Option<u32>| {
            rules.any(|(a, r)| {
                r.kind == RuleKind::Disable && r.holds && (Some(*a) == app || same(&r.path, path))
            })
        };
        if !meta.path.contains('~') {
            return any(&meta.path, Some(app));
        }
        let long = long_path(&meta.path);
        any(long.as_deref().unwrap_or(&meta.path), Some(app))
    }

    /// An app whose rule was for another folder: some change it with each update.
    fn known(&mut self, app: u32) {
        let lasting = |r: &Rule| !matches!(r.kind, RuleKind::Priority | RuleKind::Cores);
        let rules: Vec<Rule> = self.rules.iter().map(|(_, r)| r.clone()).collect();
        let Some(meta) = self.meta(app).filter(|_| rules.iter().any(lasting)) else {
            return;
        };
        let old = |path: &str| self.meta(self.app_of(path));
        for rule in block::moved(&rules, old, &meta) {
            self.extend(app, &meta, rule);
        }
    }

    fn extend(&mut self, app: u32, meta: &AppMeta, rule: Rule) {
        let kind = rule.kind;
        if self.rule(app, kind).is_some() || guard_of(meta, true).is_some() {
            return;
        }
        if matches!(kind, RuleKind::Efficiency | RuleKind::Auto) {
            // Nobody has to know: nothing about the app changes.
            self.add(
                app,
                Rule {
                    holds: true,
                    ..rule
                },
            );
            let keys = self.running(app);
            self.settle(app, &keys, &mut Report::default());
            return;
        }
        let made = self.make(kind, meta);
        let (warning, app_name) = (made.is_err(), &meta.name);
        let text = match (made, kind) {
            // lang: max 255
            (Err(e), _) => tf!(
                "{app} was updated and runs again: {why}",
                app = app_name,
                why = e
            ),
            (Ok(_), RuleKind::Disable) => {
                tf!("{app} was updated. It stays disabled.", app = app_name)
            }
            (Ok(_), _) => tf!(
                "{app} was updated. Its network stays blocked.",
                app = app_name
            ),
        };

        if !warning {
            let mut new = new_rule(kind, &meta.path);
            new.origin = rule.origin;
            self.add(app, new);
            if kind == RuleKind::Disable {
                self.kill(app, None);
            }
        }
        self.shared.notify(Notice::Say {
            title: t!("App moved").into(), // lang: max 63
            text,
            warning,
        });
    }

    fn loaded(&mut self, stored: Option<Stored>) {
        if let Some((mut rules, net, held)) = stored {
            if (self.block.restored)() {
                // The user took everything back with `--restore`.
                self.forget(rules.drain(..).map(|r| r.id).collect());
            }
            let rules = rules.into_iter().map(|r| (self.app_of(&r.path), r));
            self.rules = rules.collect();
            for (key, path, had) in held {
                let app = self.app_of(&path);
                self.held.insert(key, auto::Held { app, ..had });
            }
            let mut activity = lock(&self.shared.activity);
            for (app, last) in net {
                let slot = &mut activity.entry(app).or_default()[Activity::Net as usize];
                *slot = last.max(*slot);
            }
        }
        self.compare();
        // What a crash has left behind.
        self.tidy();
        for job in self.waiting.take().into_iter().flatten() {
            self.take(job);
        }
    }

    /// Compares our rules with those that Windows has.
    fn compare(&mut self) {
        let Ok(found) = (self.block.found)() else {
            // Not known is not "gone": the rules stay as they are, and it is asked again.
            self.unsure = Some(Instant::now());
            return;
        };
        self.unsure = None;
        for (kind, path) in &found.halves {
            let _ = self.unmake(*kind, path);
        }
        let has = |kind, path: &str| found.whole.iter().any(|(k, p)| *k == kind && same(p, path));
        for (_, rule) in &mut self.rules {
            rule.holds = ours_alone(rule.kind) || has(rule.kind, &rule.path);
        }
        for (kind, path) in &found.whole {
            // We were ended before it was stored, or the history was lost. The user has to see it.
            let app = self.app_of(path);
            if self.rule(app, *kind).is_none() {
                self.add(app, new_rule(*kind, path));
            }
        }
    }

    fn look(&self, id: u64, app: u32) {
        let Some(meta) = self.meta(app) else {
            return self.answer(id, Reply::Failed);
        };
        let keys = self.running(app);
        let kept = self.rule(app, RuleKind::Cores).map(|r| r.value as u64);
        // Reading the file and the names of users can take long.
        self.shared.work(id, move || {
            let guard = guard_of(&meta, false).or_else(|| live_guard(&meta, &keys));
            let proc = |&key: &ProcKey| {
                let open = Target::open(key, &meta, true, PROCESS_QUERY_LIMITED_INFORMATION);
                let (user, elevated) = match open {
                    Ok(t) => (t.user().unwrap_or_default(), t.elevated()),
                    Err(No::Gone) => return None,
                    Err(_) => (String::new(), None),
                };
                Some(ProcLook {
                    key,
                    user,
                    elevated,
                })
            };
            let procs: Vec<ProcLook> = keys.iter().filter_map(proc).collect();
            let (all, groups) = pc_cores();
            let has = |p: &ProcLook| {
                let right = PROCESS_QUERY_LIMITED_INFORMATION;
                Target::open(p.key, &meta, true, right).ok()?.cores()
            };
            let mut masks = procs.iter().filter_map(has);
            // Not running: what it gets when it starts.
            let first = masks
                .next()
                .unwrap_or_else(|| kept.map_or(all, |k| k & all));
            let one = if masks.all(|m| m == first) { first } else { 0 };
            let cores = (groups == 1 && all != 0).then_some((one, all));
            Reply::App(Box::new(Look {
                guard,
                procs,
                cores,
                more: facts::more(&meta.path),
            }))
        });
    }

    /// On a thread of its own: this one stays free to end things, the dumped one too.
    fn dump(&self, id: u64, app: u32, key: ProcKey, estimate: bool) {
        let meta = self.meta(app).filter(|_| self.mine(app, key));
        let shared = self.shared.clone();
        self.shared.work(id, move || {
            let mut r = Report {
                app,
                ..Report::default()
            };
            let saved = match update::installing(&shared) {
                true => Err(lang::get(update::INSTALLING).into()),
                false => dump_of(meta, key, shared.data_dir.as_deref(), estimate),
            };
            match saved {
                Ok(text) => (r.done, r.note) = (1, Some(text)),
                Err(e) => r.failed.push((key.pid, e)),
            }
            Reply::Action(r)
        });
    }

    fn delete_dump(&self, id: u64, file: PathBuf) {
        let shared = self.shared.clone();
        self.shared.work(id, move || {
            let dir = shared
                .data_dir
                .as_deref()
                .ok_or(lang::get(NO_FOLDER).to_string());
            Reply::Action(
                match dir.and_then(|d| crate::dump::delete_saved(d, &file)) {
                    Ok(()) => Report {
                        done: 1,
                        ..Report::default()
                    },
                    Err(e) => Report::failed(0, e),
                },
            )
        });
    }

    fn restart_shell(&self, id: u64) {
        static BUSY: AtomicBool = AtomicBool::new(false);
        if BUSY.swap(true, SeqCst) {
            let why = t!("Explorer is being restarted already");
            return self.answer(id, Reply::Action(Report::failed(0, why)));
        }
        let donors = self.donors();
        let explorer = format!("\"{}\\explorer.exe\"", windows_dir());
        self.shared.work(id, move || {
            let start = || {
                let explorer = launch::find(&explorer)?;
                launch::run(&explorer, false, &donors).map(|(_, rights)| rights)
            };
            let waits = [SHELL_BACK, SHELL_UP];
            let report = restart_with(launch::shell_pid, end_shell, start, waits);
            BUSY.store(false, SeqCst);
            Reply::Action(report)
        });
    }

    /// Processes with the rights of the desktop user. `sihost` has them also when no shell runs.
    fn donors(&self) -> Vec<u32> {
        let path = format!(r"{}\System32\sihost.exe", windows_dir());
        let sihost = self.running(self.app_of(&path)).into_iter();
        // By the full path of each as it is now, not only by what the sampler listed.
        let real = sihost.filter(|&k| target::path_of(k).is_some_and(|p| same(&p, &path)));
        real.map(|k| k.pid).collect()
    }

    fn open(&self, id: u64, app: u32, end: bool) {
        let Some(meta) = self.meta(app) else {
            return self.answer(id, Reply::Action(Report::failed(app, No::Gone)));
        };
        let donors = self.donors();
        let shared = self.shared.clone();
        self.shared.work(id, move || {
            let worker = Worker::new(shared, block::Api::default());
            let stored = move |db: &mut Db| {
                let sql = "SELECT sha256 FROM app WHERE id=?1";
                db.conn().query_row(sql, [app], |r| r.get(0))
            };
            let known = worker.db(stored).flatten();
            let kill = || worker.kill(app, None);
            let start = |found: &launch::Found| launch::run(found, false, &donors).map(|r| r.1);
            Reply::Action(open_again(app, &meta, known, end.then_some(kill), start))
        });
    }

    fn reveal(&self, id: u64, app: u32) {
        let path = self.meta(app).map(|m| m.path).unwrap_or_default();
        let shared = self.shared.clone();
        self.shared.work(id, move || {
            Reply::Action(match reveal(&path, shared.data_dir.as_deref()) {
                Ok(()) => Report {
                    app,
                    ..Report::default()
                },
                Err(e) => Report::failed(app, e),
            })
        });
    }
}

fn new_rule(kind: RuleKind, path: &str) -> Rule {
    Rule {
        id: 0,
        kind,
        path: path.into(),
        value: 0,
        undo: None,
        origin: None,
        holds: true,
    }
}

fn unsaved(note: &mut Option<String>) {
    let text = note.get_or_insert_default();
    if !text.is_empty() {
        text.push(' ');
    }
    text.push_str(t!(
        "This could not be saved, so it may be different after a restart."
    ));
}

/// The sampler's part: finds what the control thread has to look at. At most 20 us a tick.
#[derive(Default)]
pub struct Watch {
    /// `rules_gen` at the last tick.
    gen: Option<u32>,
    /// By app, for those that do not have just their own priority.
    want: HashMap<u32, Want>,
    /// The same by process, for the processes of those apps.
    procs: HashMap<ProcKey, Want>,
    /// For how many ticks in a row a process has not had its priority.
    drift: HashMap<ProcKey, u32>,
    drifted: Vec<(ProcKey, u32)>,
    /// Apps that use the network now, and when they last did.
    net: HashMap<u32, i64>,
    meters: auto::Meters,
}

impl Watch {
    /// Called once a second when there is a process list. `apps` is the app of each process,
    /// `cur` every running app with its values of this second and empty when they are not known,
    /// `started` the processes first seen in this tick.
    pub fn tick(
        &mut self,
        shared: &Arc<Shared>,
        procs: &[ProcRaw],
        apps: &HashMap<ProcKey, u32>,
        cur: &[Entry],
        started: &[(ProcKey, u32)],
    ) {
        let send = |job| {
            if let Some(control) = shared.control.get() {
                let _ = control.send(job);
            }
        };
        if !started.is_empty() {
            send(Job::Started(started.to_vec()));
        }
        let gen = shared.rules_gen.load(Acquire);
        let new = self.gen != Some(gen);
        if new {
            self.gen = Some(gen);
            let rules = lock(&shared.rules);
            let want = rules.apps.iter();
            self.want = want
                .map(|(&app, s)| (app, s.want()))
                .filter(|(_, want)| *want != Want::Own(None))
                .collect();
            self.meters.take(&rules);
        }
        if !self.want.is_empty() {
            let mine = started.iter();
            let mine = mine.filter_map(|(k, app)| Some((*k, *self.want.get(app)?)));
            self.procs.extend(mine);
        }
        // Also when it holds more than there is, from processes that have ended.
        if new || self.procs.len() > apps.len() {
            self.procs.clear();
            self.drift.retain(|k, _| apps.contains_key(k));
            if !self.want.is_empty() {
                let mine = apps
                    .iter()
                    .filter_map(|(k, app)| Some((*k, *self.want.get(app)?)));
                self.procs.extend(mine);
            }
        }
        if !self.procs.is_empty() {
            self.compare(procs, apps);
            if !self.drifted.is_empty() {
                send(Job::Drifted(std::mem::take(&mut self.drifted)));
            }
        }
        self.meters.tick(shared, cur, send);
        self.net(shared, cur, unix_now());
    }

    fn compare(&mut self, procs: &[ProcRaw], apps: &HashMap<ProcKey, u32>) {
        for p in procs {
            let Some(&want) = self.procs.get(&p.key) else {
                continue;
            };
            if want.fits(p.base_priority) {
                if !self.drift.is_empty() {
                    self.drift.remove(&p.key);
                }
                continue;
            }
            let n = self.drift.entry(p.key).or_default();
            *n += 1;
            // A program that keeps changing it back is left alone after three times, and tried
            // again once a minute: the worker may have been busy.
            if *n <= 3 || n.is_multiple_of(60) {
                if let Some(&app) = apps.get(&p.key) {
                    self.drifted.push((p.key, app));
                }
            }
        }
    }

    fn net(&mut self, shared: &Shared, cur: &[Entry], now: i64) {
        const ANY: u32 = 1 << A_NET_RX | 1 << A_NET_TX;
        let set = |app: u32, to: i64| {
            lock(&shared.activity).entry(app).or_default()[Activity::Net as usize] = to;
        };
        for e in cur.iter().filter(|e| e.mask & ANY != 0) {
            if self.net.insert(e.id, now).is_none() {
                set(e.id, i64::MAX);
            }
        }
        self.net.retain(|&app, last| {
            // `abs`: the clock may have been set back.
            let on = (now - *last).abs() < NET_QUIET;
            if !on {
                set(app, *last);
            }
            on
        });
    }
}

pub(crate) use target::dos_path;

/// The only code that acts on a process.
mod target {
    use std::ffi::c_void;
    use std::fmt;
    use std::path::Path;
    use std::time::Duration;

    use windows::core::{Error, Owned, BOOL, HSTRING, PWSTR};
    use windows::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, FILETIME, HANDLE, NTSTATUS, WAIT_OBJECT_0,
    };
    use windows::Win32::Security::{
        GetTokenInformation, IsWellKnownSid, LookupAccountSidW, TokenElevation, TokenUser,
        WinLocalServiceSid, WinLocalSystemSid, WinNetworkServiceSid, SID_NAME_USE, TOKEN_ELEVATION,
        TOKEN_QUERY, TOKEN_USER,
    };
    use windows::Win32::Storage::FileSystem::QueryDosDeviceW;
    use windows::Win32::System::Threading::*;

    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;

    use super::{file_like, guard_of, same, windows_dir, AppMeta, Glance, Guard, Prio, ProcKey};

    windows::core::link!("ntdll.dll" "system" fn NtCreateProcessStateChange(change: *mut HANDLE,
        access: u32, attributes: *const c_void, process: HANDLE, reserved: u64) -> NTSTATUS);
    windows::core::link!("ntdll.dll" "system" fn NtChangeProcessState(change: HANDLE,
        process: HANDLE, what: u32, info: *const c_void, len: usize, reserved: u64) -> NTSTATUS);

    const PROCESS_STATE_CHANGE_STATE: u32 = 1;
    const PROCESS_STATE_CHANGE_SUSPEND: u32 = 0;
    const SPEED: u32 = PROCESS_POWER_THROTTLING_EXECUTION_SPEED;
    pub const NO_DUMP: &str = n!("Dumps of Windows' own processes are not saved");

    /// Whether the memory of a process is left alone: of SYSTEM and the service accounts, and of
    /// session 0, where the services run. A session that is not known counts as that.
    pub fn no_dump(service_account: bool, session: Option<u32>) -> bool {
        service_account || session.is_none_or(|s| s == 0)
    }

    fn session(pid: u32) -> Option<u32> {
        let mut id = 0;
        // SAFETY: `id` outlives the call.
        unsafe { ProcessIdToSessionId(pid, &mut id) }
            .ok()
            .map(|()| id)
    }

    /// Why nothing was done.
    #[derive(Debug)]
    pub enum No {
        /// It has ended, or its ID belongs to another process by now.
        Gone,
        /// It is not a process of this app.
        Other,
        Guarded(Guard),
        Windows(Error),
        Said(&'static str),
    }

    impl From<Error> for No {
        fn from(e: Error) -> No {
            No::Windows(e)
        }
    }

    impl fmt::Display for No {
        fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
            match self {
                No::Gone => f.write_str(t!("It is not running any more")),
                No::Other => f.write_str(t!("This belongs to another app")),
                No::Guarded(guard) => guard.fmt(f),
                No::Windows(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => {
                    Guard::Refused.fmt(f)
                }
                No::Windows(e) => f.write_str(e.message().trim_end()),
                No::Said(text) => f.write_str(text),
            }
        }
    }

    /// A process that was checked and may be acted on. While it lives, Windows cannot give its
    /// ID to another process.
    pub struct Target {
        key: ProcKey,
        h: Owned<HANDLE>,
    }

    /// Keeps a process suspended until it is dropped. The kernel drops it too, however we end.
    pub struct Frozen(#[allow(dead_code)] Owned<HANDLE>);

    /// Path of a process, as it is now (`PROCESS_NAME_WIN32`) or as it was when the process
    /// started (`PROCESS_NAME_NATIVE`). The first follows a file that is renamed while it runs.
    fn path(h: HANDLE, format: PROCESS_NAME_FORMAT) -> Option<String> {
        let mut buf = vec![0u16; 32768];
        let mut len = buf.len() as u32;
        // SAFETY: the length of the buffer is passed with it.
        unsafe { QueryFullProcessImageNameW(h, format, PWSTR(buf.as_mut_ptr()), &mut len) }.ok()?;
        let text = String::from_utf16_lossy(buf.get(..len as usize)?);
        (!text.is_empty()).then_some(text)
    }

    /// Our own file, wherever it is now.
    pub fn own_path() -> Option<String> {
        // SAFETY: plain call; the result needs no closing.
        path(unsafe { GetCurrentProcess() }, PROCESS_NAME_WIN32)
    }

    #[cfg(test)]
    pub fn test_path(h: HANDLE) -> Option<String> {
        path(h, PROCESS_NAME_WIN32)
    }

    /// The usual form of a path like `\Device\HarddiskVolume3\App\a.exe`. `None` for a volume
    /// without a letter.
    pub fn dos_path(native: &str) -> Option<String> {
        if let Some(share) = native.strip_prefix(r"\Device\Mup\") {
            // A mapped drive adds parts like `;LanmanRedirector`.
            let parts = share.split('\\').skip_while(|p| p.starts_with(';'));
            return Some(format!(r"\\{}", parts.collect::<Vec<_>>().join("\\")));
        }
        ('A'..='Z').find_map(|c| {
            let mut buf = [0u16; 512];
            // SAFETY: the length of the buffer is passed with it.
            unsafe { QueryDosDeviceW(&HSTRING::from(format!("{c}:")), Some(&mut buf)) };
            let len = buf.iter().position(|&u| u == 0).filter(|&n| n > 0)?;
            let rest = native.strip_prefix(&String::from_utf16_lossy(&buf[..len]))?;
            rest.starts_with('\\').then(|| format!("{c}:{rest}"))
        })
    }

    /// The file a process was started from. Nothing is checked: for finding its app.
    pub fn path_of(key: ProcKey) -> Option<String> {
        let t = Target::opened(key.pid, PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
        let native = path(*t.h, PROCESS_NAME_NATIVE).filter(|_| t.key == key)?;
        dos_path(&native)
    }

    /// The same. `None` when it has ended or cannot be opened. With `all` also what takes longer.
    pub fn glance(key: ProcKey, all: bool) -> Option<Glance> {
        let t = Target::opened(key.pid, PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
        if t.key != key {
            return None;
        }
        let slow = |s: PROCESS_POWER_THROTTLING_STATE| s.StateMask & SPEED != 0;
        let mut out = Glance {
            slow: t.power().map(slow),
            all,
            ..Glance::default()
        };
        if all {
            out.user = t.user().unwrap_or_default();
            out.admin = t.elevated();
            let line = crate::sample::nt::command_line(*t.h).unwrap_or_default();
            out.line = crate::apps::clean(&line, 1000);
        }
        Some(out)
    }

    /// Only reads, so protected processes are answered too, and no handle leaves here.
    pub fn command_line(key: ProcKey) -> Result<String, No> {
        let t = Target::opened(key.pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
        if t.key != key {
            return Err(No::Gone);
        }
        Ok(crate::sample::nt::command_line(*t.h)?)
    }

    impl Target {
        /// The only way to a process. Opens it with `right` and checks on that handle that it is
        /// the process of `key`, that it belongs to `app`, and that it may be acted on.
        ///
        /// `seen`: `key` and `app` come together from the sampler, which looked at the process
        /// when it was new. Without that only the file it was started from counts, because a
        /// program can put the file of another one that runs in the place of its own, and the
        /// path of the running process follows.
        pub fn open(
            key: ProcKey,
            app: &AppMeta,
            seen: bool,
            right: PROCESS_ACCESS_RIGHTS,
        ) -> Result<Target, No> {
            if key.pid == std::process::id() {
                return Err(No::Guarded(Guard::Own));
            }
            let right = right | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
            let t = Self::opened(key.pid, right)?;
            // A process that has ended stays while somebody has it open, as the sampler does.
            if t.key != key || t.ended(Duration::ZERO) {
                return Err(No::Gone);
            }
            let Some(native) = path(*t.h, PROCESS_NAME_NATIVE) else {
                return Err(No::Guarded(Guard::NoPath));
            };
            let from = dos_path(&native);
            let now = path(*t.h, PROCESS_NAME_WIN32);
            let is = |p: &Option<String>| p.as_deref().is_some_and(|p| same(p, &app.path));
            let file = native.rsplit('\\').next().unwrap_or_default();
            let same_opt = |a: &Option<String>, b: &Option<String>| matches!((a, b), (Some(a), Some(b)) if same(a, b));
            // Once the file was moved, its paths say nothing, and what the sampler saw decides:
            // or a program could not be ended after renaming its file twice.
            let moved = !same_opt(&from, &now);
            let bare = file_like(&app.path) && same(file, &app.path);
            let mine =
                is(&from) || (is(&now) && from.is_none()) || (seen && (is(&now) || moved || bare));
            if !mine {
                return Err(No::Other);
            }
            match t.guard(app, from, now) {
                Some(guard) => Err(No::Guarded(guard)),
                None => Ok(t),
            }
        }

        /// Opens the process that has this ID now, and reads when it started. Nothing is
        /// checked: only `open` and `open_shell` hand out what may be acted on.
        fn opened(pid: u32, right: PROCESS_ACCESS_RIGHTS) -> Result<Target, No> {
            // SAFETY: plain call; the handle is closed by `Owned`.
            let open = |right| unsafe { OpenProcess(right, false, pid) };
            // For `end`, which also works without.
            let more = match right.contains(PROCESS_TERMINATE) {
                true => right | PROCESS_SET_INFORMATION,
                false => right,
            };
            let h = match open(more).or_else(|_| open(right)) {
                Ok(h) => unsafe { Owned::new(h) },
                Err(e) if e.code() == ERROR_INVALID_PARAMETER.to_hresult() => {
                    return Err(No::Gone);
                }
                Err(e) => return Err(e.into()),
            };
            let mut times = [FILETIME::default(); 4];
            let [created, exited, kernel, user] = &mut times;
            // SAFETY: every pointer is to a local.
            unsafe { GetProcessTimes(*h, created, exited, kernel, user) }?;
            let start =
                (i64::from(times[0].dwHighDateTime) << 32) | i64::from(times[0].dwLowDateTime);
            let key = ProcKey { pid, start };
            Ok(Target { key, h })
        }

        /// The Explorer that is the taskbar and desktop of our session, to end it: `explorer` is
        /// protected from `open`. Nothing else passes.
        pub fn open_shell(pid: u32) -> Result<Target, No> {
            let other = No::Said(t!("The taskbar is not Windows' Explorer"));
            if pid == std::process::id() {
                return Err(No::Guarded(Guard::Own));
            }
            let right = PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION;
            let t = Self::opened(pid, right | PROCESS_SYNCHRONIZE)?;
            // Asked after opening: the handle keeps the ID from being given to another.
            if crate::launch::shell_pid() != Some(pid) {
                return Err(other);
            }
            let from = path(*t.h, PROCESS_NAME_NATIVE).and_then(|p| dos_path(&p));
            let ours = session(std::process::id());
            let windows = windows_dir();
            if !from.is_some_and(|p| is_shell_file(&p, windows))
                || ours.is_none()
                || session(pid) != ours
            {
                return Err(other);
            }
            let mut critical = BOOL::default();
            // SAFETY: the pointer is to a local.
            unsafe { IsProcessCritical(*t.h, &mut critical) }?;
            if critical.as_bool() {
                return Err(No::Guarded(Guard::Critical));
            }
            Ok(t)
        }

        /// A check that fails counts as guarded.
        fn guard(&self, app: &AppMeta, from: Option<String>, now: Option<String>) -> Option<Guard> {
            // Both paths of now: our file may have been renamed and another put in its place.
            if now
                .zip(own_path())
                .is_some_and(|(now, ours)| same(&now, &ours))
            {
                return Some(Guard::Own);
            }
            let mut critical = BOOL::default();
            // SAFETY: the pointer is to a local.
            match unsafe { IsProcessCritical(*self.h, &mut critical) } {
                Ok(()) if !critical.as_bool() => {}
                Ok(()) => return Some(Guard::Critical),
                Err(_) => return Some(Guard::Refused),
            }
            let mut level = PROCESS_PROTECTION_LEVEL_INFORMATION::default();
            // SAFETY: the pointer is to a local of the size that is passed.
            let read = unsafe {
                GetProcessInformation(
                    *self.h,
                    ProcessProtectionLevelInfo,
                    (&raw mut level).cast(),
                    size_of_val(&level) as u32,
                )
            };
            match (read, level.ProtectionLevel) {
                (Err(_), _) => return Some(Guard::Refused),
                (_, PROTECTION_LEVEL_NONE | PROTECTION_LEVEL_PPL_APP) => {}
                _ => return Some(Guard::Security),
            }
            let by_path = |app: &AppMeta| guard_of(app, false).filter(|g| *g != Guard::Own);
            by_path(app).or_else(|| {
                by_path(&AppMeta {
                    path: from?,
                    ..app.clone()
                })
            })
        }

        pub fn key(&self) -> ProcKey {
            self.key
        }

        pub fn pid(&self) -> u32 {
            self.key.pid
        }

        /// The handle to act with.
        fn act(&self) -> Result<HANDLE, No> {
            // No test, also not one that fails, acts on anything but the programs it has made.
            #[cfg(test)]
            {
                let from = path(*self.h, PROCESS_NAME_NATIVE).and_then(|p| dos_path(&p));
                if !super::tests::made(from.as_deref()) {
                    return Err(No::Said("not a test program"));
                }
            }
            Ok(*self.h)
        }

        /// Whether it has ended, after at most this time.
        pub fn ended(&self, at_most: Duration) -> bool {
            let ms = at_most.as_millis() as u32;
            // SAFETY: the handle is open and may be waited for.
            unsafe { WaitForSingleObject(*self.h, ms) == WAIT_OBJECT_0 }
        }

        /// Ends the process. It is gone a moment later: see `ended`.
        ///
        /// Each of its threads has to run once more for that, which it cannot do behind a program
        /// that uses up the processors. So it goes ahead for its last moment.
        pub fn end(&self) -> Result<(), No> {
            let before = self.class().filter(|c| *c != Prio::High);
            if before.is_some() {
                let _ = self.set_class(Prio::High);
            }
            // SAFETY: the handle is open.
            let res = unsafe { TerminateProcess(self.act()?, 1) };
            if let (Err(_), Some(before)) = (&res, before) {
                let _ = self.set_class(before); // it goes on
            }
            match res {
                Err(_) if self.ended(Duration::ZERO) => Err(No::Gone),
                res => Ok(res?),
            }
        }

        pub fn freeze(&self) -> Result<Frozen, No> {
            let process = self.act()?;
            let mut h = HANDLE::default();
            // SAFETY: the new handle is a local, closed by `Owned`, and no child inherits it.
            unsafe {
                let made = NtCreateProcessStateChange(
                    &mut h,
                    PROCESS_STATE_CHANGE_STATE,
                    std::ptr::null(),
                    process,
                    0,
                );
                made.ok()?;
                let frozen = Frozen(Owned::new(h));
                let what = PROCESS_STATE_CHANGE_SUSPEND;
                NtChangeProcessState(h, process, what, std::ptr::null(), 0, 0).ok()?;
                Ok(frozen)
            }
        }

        /// `None` for Realtime, which is not offered.
        pub fn class(&self) -> Option<Prio> {
            // SAFETY: the handle is open.
            let class = unsafe { GetPriorityClass(*self.h) };
            Prio::ALL.into_iter().find(|p| flag(*p).0 == class)
        }

        pub fn set_class(&self, prio: Prio) -> Result<(), No> {
            // SAFETY: the handle is open.
            match unsafe { SetPriorityClass(self.act()?, flag(prio)) } {
                Err(_) if self.ended(Duration::ZERO) => return Err(No::Gone),
                res => res?,
            }
            // A job the process is in can keep it lower, and Windows does not call that an error.
            match self.class() {
                Some(now) if now == prio => Ok(()),
                _ => Err(No::Said(t!("Windows did not take the new priority"))),
            }
        }

        fn power(&self) -> Option<PROCESS_POWER_THROTTLING_STATE> {
            let mut state = PROCESS_POWER_THROTTLING_STATE {
                Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                ..Default::default()
            };
            let len = size_of_val(&state) as u32;
            let at = (&raw mut state).cast();
            // SAFETY: the handle is open, and the pointer is to a local of the size that is passed.
            unsafe { GetProcessInformation(*self.h, ProcessPowerThrottling, at, len) }.ok()?;
            Some(state)
        }

        /// Whether it runs slowly to save power. `None`: Windows decides that, or does not say.
        pub fn throttle(&self) -> Option<bool> {
            let state = self.power()?;
            (state.ControlMask & SPEED != 0).then_some(state.StateMask & SPEED != 0)
        }

        /// `None` leaves it to Windows. What else is set there stays.
        pub fn set_throttle(&self, on: Option<bool>) -> Result<(), No> {
            let Some(mut state) = self.power() else {
                return Err(No::Said(t!("Windows does not say whether it saves power")));
            };
            let bit = |set: bool| if set { SPEED } else { 0 };
            state.ControlMask = state.ControlMask & !SPEED | bit(on.is_some());
            state.StateMask = state.StateMask & !SPEED | bit(on == Some(true));
            let (at, len) = ((&raw const state).cast(), size_of_val(&state) as u32);
            // SAFETY: the handle is open, and the pointer is to a local of the size that is passed.
            let res =
                unsafe { SetProcessInformation(self.act()?, ProcessPowerThrottling, at, len) };
            match res {
                Err(_) if self.ended(Duration::ZERO) => return Err(No::Gone),
                res => res?,
            }
            match self.throttle() {
                now if now == on => Ok(()),
                _ => Err(No::Said(t!("Windows did not take efficiency mode"))),
            }
        }

        fn token(&self) -> Option<Owned<HANDLE>> {
            let mut token = HANDLE::default();
            // SAFETY: the handle is closed by `Owned`.
            unsafe {
                OpenProcessToken(*self.h, TOKEN_QUERY, &mut token).ok()?;
                Some(Owned::new(token))
            }
        }

        /// Whether it runs as SYSTEM or a service account. `None` when Windows does not say.
        fn service_account(&self) -> Option<bool> {
            let token = self.token()?;
            let mut buf = [0u64; 32];
            let mut len = size_of_val(&buf) as u32;
            // SAFETY: the buffer is a local of the length passed with it, and aligned.
            unsafe {
                let at = buf.as_mut_ptr().cast::<c_void>();
                GetTokenInformation(*token, TokenUser, Some(at), len, &mut len).ok()?;
                let sid = (*at.cast::<TOKEN_USER>()).User.Sid;
                let kinds = [WinLocalSystemSid, WinLocalServiceSid, WinNetworkServiceSid];
                Some(kinds.into_iter().any(|k| IsWellKnownSid(sid, k).as_bool()))
            }
        }

        /// The handle to read its memory with, after the checks that only a dump has.
        fn memory(&self) -> Result<HANDLE, No> {
            let h = self.act()?;
            let service = self.service_account().unwrap_or(true);
            if no_dump(service, session(self.pid())) {
                return Err(No::Said(crate::lang::get(NO_DUMP)));
            }
            Ok(h)
        }

        /// The bytes that a dump of it would have, about.
        pub fn dump_size(&self) -> Result<u64, String> {
            crate::dump::expected(self.memory().map_err(|e| e.to_string())?)
        }

        /// `dir` is the data folder, which only administrators can write to. The process stands
        /// still until it is saved.
        pub fn dump(&self, dir: &Path, name: &str) -> Result<crate::dump::Saved, String> {
            let h = self.memory().map_err(|e| e.to_string())?;
            crate::dump::write(h, self.pid(), dir, name)
        }

        /// Whether it has administrator rights. `None` when Windows does not say.
        pub fn elevated(&self) -> Option<bool> {
            let token = self.token()?;
            let elevation =
                crate::single::token_value::<TOKEN_ELEVATION>(&token, TokenElevation).ok()?;
            Some(elevation.TokenIsElevated != 0)
        }

        /// The cores it may run on. `None` when Windows does not say.
        pub fn cores(&self) -> Option<u64> {
            let (mut own, mut all) = (0, 0);
            // SAFETY: the handle is open, and the pointers are to locals.
            unsafe { GetProcessAffinityMask(*self.h, &mut own, &mut all) }.ok()?;
            Some(own as u64)
        }

        pub fn set_cores(&self, mask: u64) -> Result<(), No> {
            // SAFETY: the handle is open.
            match unsafe { SetProcessAffinityMask(self.act()?, mask as usize) } {
                Err(_) if self.ended(Duration::ZERO) => return Err(No::Gone),
                res => res?,
            }
            // A job the process is in can keep it from some, as with the priority.
            match self.cores() {
                Some(now) if now == mask => Ok(()),
                _ => Err(No::Said(t!("Windows did not take the new cores"))),
            }
        }

        /// Name of the user it runs as. May ask another PC, which can take long.
        pub fn user(&self) -> Option<String> {
            let token = self.token()?;
            let mut buf = [0u64; 32];
            let mut len = size_of_val(&buf) as u32;
            let (mut name, mut domain) = ([0u16; 257], [0u16; 257]);
            let (mut name_len, mut domain_len) = (name.len() as u32, domain.len() as u32);
            let mut kind = SID_NAME_USE::default();
            // SAFETY: every buffer is a local of the length passed with it, and aligned.
            unsafe {
                let at = buf.as_mut_ptr().cast::<c_void>();
                GetTokenInformation(*token, TokenUser, Some(at), len, &mut len).ok()?;
                let user = &*at.cast::<TOKEN_USER>();
                LookupAccountSidW(
                    None,
                    user.User.Sid,
                    Some(PWSTR(name.as_mut_ptr())),
                    &mut name_len,
                    Some(PWSTR(domain.as_mut_ptr())),
                    &mut domain_len,
                    &mut kind,
                )
                .ok()?;
            }
            Some(String::from_utf16_lossy(name.get(..name_len as usize)?))
        }
    }

    pub fn is_shell_file(path: &str, windows: &str) -> bool {
        !windows.is_empty() && same(path, &format!(r"{windows}\explorer.exe"))
    }

    fn flag(prio: Prio) -> PROCESS_CREATION_FLAGS {
        match prio {
            Prio::Low => IDLE_PRIORITY_CLASS,
            Prio::BelowNormal => BELOW_NORMAL_PRIORITY_CLASS,
            Prio::Normal => NORMAL_PRIORITY_CLASS,
            Prio::AboveNormal => ABOVE_NORMAL_PRIORITY_CLASS,
            Prio::High => HIGH_PRIORITY_CLASS,
        }
    }
}

#[cfg(test)]
mod tests {
    mod rules;

    use super::*;
    use crate::block::Found;
    use crate::recorder::{spawn_writer, test_dir, WriterMsg};
    use std::os::windows::fs::FileExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::PathBuf;
    use std::process::{Child, Stdio};
    use std::sync::Mutex;
    use std::thread::sleep;
    use windows::Win32::Foundation::{ERROR_INVALID_PARAMETER, FILETIME, HANDLE};
    use windows::Win32::System::Threading::{
        GetProcessTimes, IsProcessCritical, OpenProcess, CREATE_NO_WINDOW, DETACHED_PROCESS,
        PROCESS_ALL_ACCESS,
    };

    const CHILD_VAR: &str = "TASKCONTROL_CONTROL_CHILD";
    /// Paths of the programs the tests have made. `Target::act` refuses every other process.
    static MADE: Mutex<Vec<String>> = Mutex::new(Vec::new());

    pub fn made(path: Option<&str>) -> bool {
        // One is started by its short name.
        let long = path.and_then(|p| long_path(p).or(Some(p.into())));
        long.is_some_and(|p| lock(&MADE).iter().any(|m| same(m, &p)))
    }

    thread_local! {
        /// What a program does while its processes are looked for again.
        static BETWEEN: std::cell::RefCell<Option<Box<dyn FnMut()>>> = const { std::cell::RefCell::new(None) };
    }

    pub fn between_rounds() {
        BETWEEN.with_borrow_mut(|f| f.iter_mut().for_each(|f| f()));
    }

    /// A copy of this test program under a name of its own, and everything started from it. It
    /// ends with this value, and at the latest after a minute.
    struct Program {
        dir: PathBuf,
        path: String,
        kids: Vec<Child>,
    }

    impl Program {
        fn new(name: &str) -> Program {
            let dir = test_dir(&format!("control-{name}"));
            // The temp folder can have a short name. Windows reports what it was started with.
            let dir = PathBuf::from(long_path(dir.to_str().unwrap()).unwrap());
            let mut p = Program {
                path: String::new(),
                kids: Vec::new(),
                dir,
            };
            p.path = p.copy(&format!("tc test {name}.exe"));
            p
        }

        /// Another copy below the same folder.
        fn copy(&self, name: &str) -> String {
            let to = self.dir.join(name);
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::copy(std::env::current_exe().unwrap(), &to).unwrap();
            let to = to.to_str().unwrap().to_string();
            lock(&MADE).push(to.clone());
            to
        }

        fn run(&mut self, exe: &str, mode: &str) -> ProcKey {
            // A console of its own would add a `conhost` below it.
            let flags = if mode.starts_with("tree ") {
                DETACHED_PROCESS
            } else {
                CREATE_NO_WINDOW
            };
            let child = Command::new(exe)
                .args(["--exact", "control::tests::child", "--ignored"])
                .env(CHILD_VAR, format!("{mode}|{}", self.dir.display()))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(flags.0)
                .spawn()
                .unwrap();
            let key = key_of(&child);
            self.kids.push(child);
            key
        }

        fn start(&mut self) -> ProcKey {
            self.run(&self.path.clone(), "count")
        }

        fn kid(&mut self, key: ProcKey) -> &mut Child {
            self.kids.iter_mut().find(|c| c.id() == key.pid).unwrap()
        }

        fn lives(&mut self, key: ProcKey) -> bool {
            self.kid(key).try_wait().unwrap().is_none()
        }

        fn count(&self, key: ProcKey) -> u64 {
            let read = std::fs::read(self.dir.join(key.pid.to_string()));
            let bytes = read.ok().and_then(|b| b.try_into().ok());
            bytes.map_or(0, u64::from_le_bytes)
        }

        /// It counts on, within a few seconds.
        fn runs(&self, key: ProcKey) -> bool {
            let (from, begun) = (self.count(key), Instant::now());
            while begun.elapsed() < Duration::from_secs(10) {
                if self.count(key) > from {
                    return true;
                }
                sleep(Duration::from_millis(5));
            }
            false
        }

        fn stands_still(&self, key: ProcKey) -> bool {
            sleep(Duration::from_millis(50));
            let from = self.count(key);
            sleep(Duration::from_millis(300));
            from > 0 && self.count(key) == from
        }
    }

    impl Drop for Program {
        fn drop(&mut self) {
            for kid in &mut self.kids {
                let _ = kid.kill();
                let _ = kid.wait();
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn key_of(child: &Child) -> ProcKey {
        let mut t = [FILETIME::default(); 4];
        let [c, e, k, u] = &mut t;
        unsafe { GetProcessTimes(HANDLE(child.as_raw_handle()), c, e, k, u) }.unwrap();
        ProcKey {
            pid: child.id(),
            start: (i64::from(t[0].dwHighDateTime) << 32) | i64::from(t[0].dwLowDateTime),
        }
    }

    /// Not a test of its own: what a `Program` does. Does nothing when run directly.
    #[test]
    #[ignore = "helper run by the other tests in a child process"]
    #[allow(clippy::zombie_processes)] // The tree stays until it is ended.
    fn child() {
        let Ok(job) = std::env::var(CHILD_VAR) else {
            return;
        };
        std::thread::spawn(|| {
            sleep(Duration::from_secs(60));
            std::process::exit(0);
        });
        let (mode, dir) = job.split_once('|').unwrap();
        let dir = Path::new(dir);
        if let Some(what) = mode.strip_prefix("freeze ") {
            // Suspends another test program and waits to be ended.
            let mut parts = what.splitn(3, ' ');
            let mut number = || parts.next().unwrap().parse::<i64>().unwrap();
            let key = ProcKey {
                pid: number() as u32,
                start: number(),
            };
            let path = parts.next().unwrap();
            lock(&MADE).push(path.into());
            let right = PROCESS_SUSPEND_RESUME | PROCESS_SET_INFORMATION;
            let _frozen = Target::open(key, &app(path), false, right)
                .unwrap()
                .freeze()
                .unwrap();
            std::fs::write(dir.join("frozen"), b"").unwrap();
            loop {
                sleep(Duration::from_secs(1));
            }
        }
        if let Some(below) = mode.strip_prefix("tree ") {
            // Starts a copy of itself, which starts the next one.
            let below: u32 = below.parse().unwrap();
            if below > 0 {
                let mut next = Command::new(std::env::current_exe().unwrap());
                next.args(["--exact", "control::tests::child", "--ignored"])
                    .env(CHILD_VAR, format!("tree {}|{}", below - 1, dir.display()))
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .creation_flags(DETACHED_PROCESS.0);
                next.spawn().unwrap();
            }
        }
        // Memory, so that a dump of it takes a while.
        let _held = (mode == "hold").then(|| std::hint::black_box(vec![7u8; 512 << 20]));
        let file = dir.join(std::process::id().to_string());
        let file = std::fs::File::create(file).unwrap();
        for n in 1u64.. {
            file.seek_write(&n.to_le_bytes(), 0).unwrap();
            sleep(Duration::from_millis(5));
        }
    }

    fn app(path: &str) -> AppMeta {
        AppMeta {
            path: path.into(),
            name: "Test".into(),
            ..AppMeta::default()
        }
    }

    /// `block` without Windows: notes the calls, and fails when told to.
    #[derive(Clone, Default)]
    struct Fake {
        calls: Arc<Mutex<Vec<String>>>,
        fail: Arc<Mutex<Option<String>>>,
        found: Arc<Mutex<Option<Found>>>,
        firewall: Arc<Mutex<Option<Firewall>>>,
        restored: Arc<Mutex<bool>>,
    }

    type Act = Box<dyn Fn(&str) -> Result<(), String> + Send>;

    impl Fake {
        fn act(&self, what: &'static str) -> Act {
            let me = self.clone();
            Box::new(move |path| {
                lock(&me.calls).push(format!("{what} {path}"));
                match &*lock(&me.fail) {
                    Some(part) if path.contains(part.as_str()) => Err("no".into()),
                    _ => Ok(()),
                }
            })
        }

        fn api(&self) -> block::Api {
            let (cut, me) = (self.act("cut"), self.clone());
            let (found, restored) = (self.found.clone(), self.restored.clone());
            block::Api {
                disable: self.act("disable"),
                enable: self.act("enable"),
                cut: Box::new(move |path, _| {
                    cut(path)?;
                    Ok(lock(&me.firewall).unwrap_or(Firewall::On))
                }),
                uncut: self.act("uncut"),
                found: Box::new(move || lock(&found).clone().ok_or_else(|| "unknown".into())),
                restored: Box::new(move || std::mem::take(&mut *lock(&restored))),
            }
        }

        fn calls(&self) -> Vec<String> {
            std::mem::take(&mut *lock(&self.calls))
        }
    }

    /// A worker without a history file, whose jobs the test runs itself.
    fn worker(fake: &Fake) -> Worker {
        let mut w = Worker::new(Shared::new(None), fake.api());
        w.load();
        assert!(w.waiting.is_none());
        w
    }

    /// Does what the sampler does when it first sees these processes.
    fn see(shared: &Shared, path: &str, keys: &[ProcKey]) -> u32 {
        let app = lock(&shared.apps).intern(path);
        let mut live = lock(&shared.live);
        live.procs.extend(keys.iter().map(|k| (*k, app)));
        app
    }

    fn do_job(w: &mut Worker, job: Job) -> Report {
        w.take(Job::Asked(7, Box::new(job)));
        match lock(&w.shared.replies).pop() {
            Some((7, Reply::Action(r))) => r,
            other => panic!("{other:?}"),
        }
    }

    fn state(shared: &Shared, app: u32) -> State {
        lock(&shared.rules)
            .apps
            .get(&app)
            .cloned()
            .unwrap_or_default()
    }

    fn base(key: ProcKey) -> i32 {
        let mut snap = Snapshot::default();
        let procs = snap.take().unwrap();
        procs.iter().find(|p| p.key == key).unwrap().base_priority
    }

    fn denied(r: Result<Target, No>) -> String {
        r.err().expect("it was opened").to_string()
    }

    const ACT: [PROCESS_ACCESS_RIGHTS; 4] = [
        PROCESS_TERMINATE,
        PROCESS_SUSPEND_RESUME,
        PROCESS_SET_INFORMATION,
        PROCESS_QUERY_LIMITED_INFORMATION,
    ];

    // ---- one way to a process

    #[test]
    fn only_one_place_can_act_on_a_process() {
        let source = include_str!("control.rs");
        let (code, _) = source.split_once("\nmod tests {").unwrap();
        let (outside, inside) = code.split_once("\nmod target {").unwrap();
        for call in [
            "OpenProcess(",
            "TerminateProcess(",
            "SetPriorityClass(",
            "SetProcessAffinityMask(",
            "SetProcessInformation(",
            "NtChangeProcessState(",
            "dump::write(",
        ] {
            assert!(!outside.contains(call), "{call}");
            assert_eq!(
                inside.matches(call).count(),
                if call.starts_with("Nt") { 2 } else { 1 }
            );
        }
        // Each act takes its handle from `act`, which knows the test programs.
        // End, freeze, priority, cores, throttling, and reading the memory for a dump.
        assert_eq!(inside.matches("self.act()?").count(), 6);
        assert_eq!(inside.matches("fn act(").count(), 1);
    }

    #[test]
    fn tests_cannot_act_on_anything_else() {
        let mut p = Program::new("gate");
        let key = p.start();
        // Not what it starts with: a child inherits a low class, as on the machines of GitHub.
        println!("base priority at the start: {}", base(key));
        let t = Target::open(key, &app(&p.path), true, PROCESS_SET_INFORMATION).unwrap();
        t.set_class(Prio::High).unwrap();
        lock(&MADE).retain(|m| !same(m, &p.path));
        let right = PROCESS_TERMINATE | PROCESS_SUSPEND_RESUME | PROCESS_SET_INFORMATION;
        let t = Target::open(key, &app(&p.path), true, right).unwrap();
        for res in [
            t.end().map_err(|e| e.to_string()),
            t.freeze().map(drop).map_err(|e| e.to_string()),
            t.set_class(Prio::Low).map_err(|e| e.to_string()),
            t.set_cores(1).map_err(|e| e.to_string()),
        ] {
            assert_eq!(res, Err("not a test program".into()));
        }
        let right = PROCESS_QUERY_INFORMATION | PROCESS_VM_READ;
        let t = Target::open(key, &app(&p.path), true, right).unwrap();
        assert_eq!(t.dump_size(), Err("not a test program".into()));
        assert_eq!(
            t.dump(&p.dir, "x").map(|saved| saved.file),
            Err("not a test program".into())
        );
        assert!(!p.dir.join("dumps").exists());
        assert_eq!(base(key), 13);
        assert!(p.lives(key));
        assert!(p.runs(key));
    }

    #[test]
    fn a_process_must_be_the_one_that_was_meant() {
        let mut p = Program::new("identity");
        let key = p.start();
        let meta = app(&p.path);
        for right in ACT {
            for seen in [true, false] {
                assert!(Target::open(key, &meta, seen, right).is_ok());
                // Its ID was given to another process.
                for off in [-1, 1, -key.start] {
                    let old = ProcKey {
                        start: key.start + off,
                        ..key
                    };
                    let why = denied(Target::open(old, &meta, seen, right));
                    assert_eq!(why, "It is not running any more");
                }
                let other = app(&p.path.replace("tc test", "other"));
                let why = denied(Target::open(key, &other, seen, right));
                assert_eq!(why, "This belongs to another app");
                // The same file name does not make it the same app.
                let twin = app(&format!(r"C:\{}", p.path.rsplit('\\').next().unwrap()));
                assert!(matches!(
                    Target::open(key, &twin, seen, right),
                    Err(No::Other)
                ));
            }
        }
        let upper = app(&p.path.to_uppercase());
        assert!(Target::open(key, &upper, false, PROCESS_TERMINATE).is_ok());
        assert!(p.runs(key));

        // Ended, but still open here, so its ID and its start time are still found.
        p.kid(key).kill().unwrap();
        p.kid(key).wait().unwrap();
        for right in ACT {
            assert!(matches!(
                Target::open(key, &meta, true, right),
                Err(No::Gone)
            ));
        }
    }

    #[test]
    fn our_own_process_and_file_are_refused() {
        let path = own_path();
        assert!(!path.is_empty());
        let mut snap = Snapshot::default();
        let pid = std::process::id();
        let procs = snap.take().unwrap();
        let key = procs.iter().find(|p| p.key.pid == pid).unwrap().key;
        for right in ACT.into_iter().chain([PROCESS_ALL_ACCESS]) {
            for (seen, key) in [
                (true, key),
                (false, key),
                (true, ProcKey { start: 1, ..key }),
            ] {
                let got = Target::open(key, &app(path), seen, right);
                assert!(matches!(got, Err(No::Guarded(Guard::Own))));
            }
        }
        // A second process of our file, as at a second start.
        let mut p = Program::new("own");
        let twin = p.run(path, "count");
        let got = Target::open(twin, &app(path), true, PROCESS_TERMINATE);
        assert!(matches!(got, Err(No::Guarded(Guard::Own))));
        for path in [path.to_string(), path.to_uppercase()] {
            assert_eq!(guard_of(&app(&path), false), Some(Guard::Own));
        }
    }

    /// A hostile program puts the file of another running one in the place of its own, so that
    /// ending the hostile one would end the other.
    #[test]
    fn a_moved_file_does_not_get_another_program_ended() {
        let mut p = Program::new("swap");
        let (victim, evil) = (p.copy(r"victim\app.exe"), p.copy(r"evil\app.exe"));
        let key = p.run(&victim, "count");
        assert!(p.runs(key));
        std::fs::remove_file(&evil).unwrap();
        std::fs::rename(&victim, &evil).unwrap();

        assert!(others(&app(&evil), &HashSet::new()).is_empty());
        let mut w = worker(&Fake::default());
        let bad = see(&w.shared, &evil, &[]);
        let good = see(&w.shared, &victim, &[key]);
        let r = do_job(
            &mut w,
            Job::Kill {
                app: bad,
                only: None,
            },
        );
        assert_eq!((r.done, r.failed.len()), (0, 0));
        // Also not when it is named: the sampler knows whose it is.
        let only = Some(key);
        let r = do_job(&mut w, Job::Kill { app: bad, only });
        assert_eq!((r.done, r.failed.len()), (0, 1));
        assert!(p.runs(key));

        // And a program does not get away by renaming its file while it runs, also not one that
        // did so before the sampler saw it and again after.
        let (second, third) = (p.dir.join("second.exe"), p.dir.join("third.exe"));
        let twice = p.copy("first.exe");
        let hiding = p.run(&twice, "count");
        std::fs::rename(&twice, &second).unwrap();
        let hidden = see(&w.shared, second.to_str().unwrap(), &[hiding]);
        std::fs::rename(&second, &third).unwrap();
        let r = do_job(
            &mut w,
            Job::Kill {
                app: hidden,
                only: None,
            },
        );
        assert_eq!((r.done, r.failed.len()), (1, 0), "{r:?}");
        let r = do_job(
            &mut w,
            Job::Kill {
                app: good,
                only: None,
            },
        );
        assert_eq!((r.done, r.failed.len()), (1, 0));
        assert!(!p.lives(key));
    }

    #[test]
    fn a_program_whose_file_has_no_readable_path_is_not_protected() {
        let mut p = Program::new("bare");
        let key = p.start();
        let bare = app("tc test bare.exe");
        assert_eq!(guard_of(&bare, false), None);
        // No rule can be made for it.
        assert_eq!(guard_of(&bare, true), Some(Guard::NoPath));
        assert!(Target::open(key, &bare, true, PROCESS_TERMINATE).is_ok());
        // A name alone finds nothing by itself.
        assert!(matches!(
            Target::open(key, &bare, false, PROCESS_TERMINATE),
            Err(No::Other)
        ));
        for kernel in ["System", "Registry", "Memory Compression", "Secure System"] {
            assert_eq!(
                guard_of(&app(kernel), false),
                Some(Guard::NoPath),
                "{kernel}"
            );
        }
    }

    #[test]
    fn protected_by_place_and_not_by_name() {
        let win = windows_dir();
        let of = |path: &str| {
            let path = path.replace("WIN", win);
            (guard_of(&app(&path), false), guard_of(&app(&path), true))
        };
        let core = Some(Guard::Core);
        for path in [
            r"WIN\System32\svchost.exe",
            r"WIN\SYSTEM32\SVCHOST.EXE",
            r"WIN\system32\Lsass.Exe",
            r"WIN\System32\SecurityHealthService.exe",
            r"WIN\explorer.exe",
        ] {
            assert_eq!(of(path), (core, core), "{path}");
        }
        for path in [
            r"WIN\System32\cmd.exe",
            r"WIN\SysWOW64\rundll32.exe",
            r"WIN\SysWOW64\explorer.exe",
            r"WIN\regedit.exe",
            r"WIN\System32\WindowsPowerShell\v1.0\powershell.exe",
            r"WIN\System32\Taskmgr.exe",
        ] {
            assert_eq!(of(path), (None, core), "{path}");
        }
        for path in [
            r"C:\Temp\svchost.exe",
            r"C:\Temp\Windows\System32\svchost.exe",
            r"D:\Windows\System32\svchost.exe",
            r"\\server\share\Windows\System32\svchost.exe",
            r"WIN\Temp\svchost.exe",
            r"WIN\System32\Tasks\svchost.exe",
            r"WIN\System32\svchost.exe.exe",
            r"WIN\System32\svchost.com",
            r"WIN\System32\svchost",
            r"WIN2\System32\svchost.exe",
            r"WIN\System32\notepad.exe",
            r"C:\x\svch\u{2028}ost.exe",
            r"C:\é.exe",
        ] {
            assert_eq!(of(path), (None, None), "{path}");
        }
        // Not protected, but no rule for a path that is written in another way than Windows does.
        for path in [
            r"WIN\System32\..\Temp\x.exe",
            r"WIN\System32\..\Temp\svchost.exe",
            r"WIN\System32\.\cmd.exe",
            r"\\?\WIN\System32\cmd.exe",
            r"\Device\HarddiskVolume3\Windows\System32\cmd.exe",
            r"a\b.exe",
        ] {
            assert_eq!(of(path), (None, Some(Guard::Refused)), "{path}");
        }
        assert_eq!(of("System").0, Some(Guard::NoPath));
        assert_eq!(of("").0, Some(Guard::NoPath));
    }

    #[test]
    fn defender_needs_its_folder_and_its_signature() {
        let dirs = defender();
        assert_eq!(dirs.len(), 3, "{dirs:?}");
        let of = |path: String, sign, signer: &str| {
            let meta = AppMeta {
                sign,
                signer: signer.into(),
                publisher: "Microsoft Corporation".into(),
                ..app(&path)
            };
            guard_of(&meta, false)
        };
        let ms = "Microsoft Windows Publisher";
        let exe = format!(r"{}\Platform\4.18\MsMpEng.exe", dirs[2]);
        assert_eq!(of(exe.clone(), Sign::Valid, ms), Some(Guard::Core));
        assert_eq!(of(exe.clone(), Sign::Unknown, ms), None);
        assert_eq!(of(exe.clone(), Sign::Bad, ms), None);
        assert_eq!(of(exe, Sign::Valid, "Microsofty GmbH"), None);
        assert_eq!(
            of(r"C:\Windows Defender\a.exe".into(), Sign::Valid, ms),
            None
        );
        let out = format!(r"{}\..\Evil\a.exe", dirs[0]);
        assert_eq!(of(out, Sign::Valid, ms), None);
        let beside = format!(r"{} 2\a.exe", dirs[0]);
        assert_eq!(of(beside, Sign::Valid, ms), None);
    }

    // ---- kill

    /// Has a copy of the program started before each of the next looks, up to `times`.
    fn restart(path: &str, times: usize) -> Arc<Mutex<Program>> {
        let heads = Arc::new(Mutex::new(Program {
            dir: test_dir(&format!("control-again-{times}")),
            path: path.into(),
            kids: Vec::new(),
        }));
        let mine = heads.clone();
        BETWEEN.set(Some(Box::new(move || {
            let mut heads = lock(&mine);
            if heads.kids.len() < times {
                heads.start();
            }
        })));
        heads
    }

    #[test]
    fn kill_ends_all_copies_and_one_that_restarts_itself() {
        let mut p = Program::new("kill");
        let keys: Vec<_> = (0..3).map(|_| p.start()).collect();
        let bystander = p.copy("bystander.exe");
        let bystander = p.run(&bystander, "count");
        let mut w = worker(&Fake::default());
        let a = see(&w.shared, &p.path, &keys);
        let again = restart(&p.path, 1);
        let r = do_job(&mut w, Job::Kill { app: a, only: None });
        assert_eq!((r.app, r.done), (a, 4), "{r:?}");
        assert_eq!((r.failed, r.note), (vec![], None));
        assert!(keys.iter().all(|&k| !p.lives(k)));
        assert!(lock(&again).kids[0].try_wait().unwrap().is_some());
        assert!(p.runs(bystander));

        // Nothing left: said, and not counted.
        let r = do_job(&mut w, Job::Kill { app: a, only: None });
        assert_eq!((r.done, r.failed.len()), (0, 0));
        assert_eq!(r.note.unwrap(), "It was not running any more");
    }

    #[test]
    fn what_keeps_starting_again_is_reported() {
        let mut p = Program::new("hydra");
        let key = p.start();
        let mut w = worker(&Fake::default());
        let a = see(&w.shared, &p.path, &[key]);
        let heads = restart(&p.path, ROUNDS);
        let r = do_job(&mut w, Job::Kill { app: a, only: None });
        assert_eq!(r.done, ROUNDS as u32, "{r:?}");
        let last = lock(&heads).kids.last().unwrap().id();
        assert_eq!(r.failed, [(last, "It started again".into())]);
        // The one that is left, found although the list of processes does not have it.
        let r = do_job(&mut w, Job::Kill { app: a, only: None });
        assert_eq!((r.done, r.failed.len()), (1, 0), "{r:?}");
    }

    #[test]
    fn kill_one_ends_only_that_one() {
        let mut p = Program::new("one");
        let (one, two) = (p.start(), p.start());
        let mut w = worker(&Fake::default());
        let a = see(&w.shared, &p.path, &[one, two]);
        let wrong = ProcKey {
            start: one.start + 1,
            ..one
        };
        let only = |k| Job::Kill {
            app: a,
            only: Some(k),
        };
        let r = do_job(&mut w, only(wrong));
        assert_eq!(r.failed, [(one.pid, "It is not running any more".into())]);
        assert!(p.runs(one));
        let r = do_job(&mut w, only(one));
        assert_eq!((r.done, r.failed.len()), (1, 0));
        assert!(!p.lives(one) && p.runs(two));
        let r = do_job(&mut w, only(one));
        assert_eq!((r.done, r.failed.len()), (0, 1));
    }

    /// The control thread hangs on something, as the firewall may, and "End" works all the same.
    #[test]
    fn end_does_not_wait_for_the_control_thread() {
        let mut p = Program::new("ender");
        let key = p.start();
        let shared = Shared::new(None);
        let a = see(&shared, &p.path, &[key]);
        let (tx, held) = channel();
        shared.control.set(tx).unwrap();
        let (tx, jobs) = channel();
        let thread = spawn_ender(shared.clone(), jobs).unwrap();
        shared.ender.set(tx).unwrap();

        let kill = Job::Kill { app: a, only: None };
        let id = ask(&shared, 8, kill).unwrap();
        let begun = Instant::now();
        while p.lives(key) || lock(&shared.replies).is_empty() {
            assert!(begun.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(5));
        }
        let (of, reply) = lock(&shared.replies).remove(0);
        assert!(matches!(reply, Reply::Action(r) if of == id && r.done == 1));
        // The rest still goes the old way.
        ask(&shared, 8, Job::Suspend(a)).unwrap();
        assert!(matches!(
            held.try_iter().collect::<Vec<_>>()[..],
            [Job::Asked(..)]
        ));
        shared.ender.get().unwrap().send(Job::Stop).unwrap();
        thread.join().unwrap();
    }

    /// From "End" to the end of the process, with two processors under a load of high priority.
    #[test]
    #[ignore = "loads two processors for up to 40 s"]
    fn pressure_end_times() {
        use crate::steady::tests::{two_processors, Load};
        use windows::Win32::System::Threading::{SetPriorityClass, HIGH_PRIORITY_CLASS};
        two_processors();
        let mut p = Program::new("pressure");
        let keys = [(); 6].map(|()| p.start());
        let shared = Shared::new(None);
        let a = see(&shared, &p.path, &keys);
        let (tx, jobs) = channel();
        shared.control.set(tx).unwrap();
        spawn(shared.clone(), jobs, Fake::default().api());
        let _load = Load::start(true);
        let mut end = |key| {
            let begun = Instant::now();
            let only = Some(key);
            ask(&shared, 8, Job::Kill { app: a, only }).unwrap();
            while p.lives(key) {
                std::thread::sleep(Duration::from_millis(2));
            }
            begun.elapsed()
        };
        println!("before: {:?}", end(keys[0]));
        println!("before: {:?}", end(keys[1]));
        let (tx, jobs) = channel();
        spawn_ender(shared.clone(), jobs).unwrap();
        shared.ender.set(tx).unwrap();
        let me = unsafe { GetCurrentProcess() };
        unsafe { SetPriorityClass(me, HIGH_PRIORITY_CLASS) }.unwrap();
        std::thread::sleep(Duration::from_millis(300));
        for key in &keys[2..] {
            println!("now: {:?}", end(*key));
        }
    }

    // ---- suspend (R1)

    #[test]
    fn suspend_and_resume_with_every_copy() {
        let mut p = Program::new("pause");
        let (one, two) = (p.start(), p.start());
        assert!(p.runs(one) && p.runs(two));
        let mut w = worker(&Fake::default());
        let a = see(&w.shared, &p.path, &[one, two]);
        let gen = w.shared.rules_gen.load(Acquire);
        let r = do_job(&mut w, Job::Suspend(a));
        assert_eq!((r.done, r.failed.len(), r.note), (2, 0, None));
        assert!(state(&w.shared, a).paused);
        assert_eq!(w.shared.rules_gen.load(Acquire), gen + 1);
        assert!(p.stands_still(one) && p.stands_still(two));
        let r = do_job(&mut w, Job::Suspend(a));
        assert_eq!(
            (r.done, r.note.as_deref()),
            (0, Some("It is suspended already"))
        );

        // One resume is enough, also after two suspends.
        let r = do_job(&mut w, Job::Resume(a));
        assert_eq!((r.done, r.note), (2, None));
        assert!(p.runs(one) && p.runs(two));
        assert!(!state(&w.shared, a).paused);
        assert!(do_job(&mut w, Job::Resume(a)).note.is_some());

        // A suspended app can be ended, and is not shown as paused then.
        do_job(&mut w, Job::Suspend(a));
        let r = do_job(&mut w, Job::Kill { app: a, only: None });
        assert_eq!((r.done, r.failed.len()), (2, 0));
        w.idle();
        assert!(!state(&w.shared, a).paused);
        let r = do_job(&mut w, Job::Suspend(a));
        assert_eq!((r.done, r.note.as_deref()), (0, Some("It is not running")));
        // Not while the data moves: the program begins again then.
        place::pretend(Some(place::Progress {
            done: 0,
            total: 1,
            last: false,
        }));
        for job in [Job::Suspend(a), Job::SuspendOne(a, one)] {
            assert_eq!(do_job(&mut w, job), Report::failed(a, dump::MOVING));
        }
        place::pretend(None);
        // Nor while an update is installed, which closes the program. Nor is a dump saved then.
        update::load::tests::pretend_installing(&w.shared);
        for job in [Job::Suspend(a), Job::SuspendOne(a, one)] {
            assert_eq!(do_job(&mut w, job), Report::failed(a, update::INSTALLING));
        }
        w.dump(77, a, one, false);
        let begun = Instant::now();
        let answer = || lock(&w.shared.replies).iter().position(|r| r.0 == 77);
        while answer().is_none() {
            assert!(begun.elapsed() < Duration::from_secs(10));
            sleep(Duration::from_millis(5));
        }
        let at = answer().unwrap();
        let (_, reply) = lock(&w.shared.replies).remove(at);
        assert!(
            matches!(&reply, Reply::Action(r) if r.done == 0 && r.failed[0].1 == update::INSTALLING),
            "{reply:?}"
        );
    }

    #[test]
    fn everything_runs_again_when_the_worker_ends() {
        let mut p = Program::new("drop");
        let key = p.start();
        assert!(p.runs(key));
        let shared = Shared::new(None);
        let (tx, rx) = channel();
        shared.control.set(tx).unwrap();
        let thread = spawn(shared.clone(), rx, Fake::default().api());
        let a = see(&shared, &p.path, &[key]);
        let id = ask(&shared, 1, Job::Suspend(a)).unwrap();
        let begun = Instant::now();
        while lock(&shared.replies).is_empty() {
            assert!(begun.elapsed() < Duration::from_secs(10));
            sleep(Duration::from_millis(5));
        }
        match lock(&shared.replies).pop() {
            Some((got, Reply::Action(r))) => assert_eq!((got, r.done), (id, 1)),
            other => panic!("{other:?}"),
        }
        assert!(p.stands_still(key));
        shared.control.get().unwrap().send(Job::Stop).unwrap();
        thread.join().unwrap();
        assert!(p.runs(key));
    }

    /// As when Task Control crashes or is ended by another program.
    #[test]
    fn everything_runs_again_when_the_holder_is_terminated() {
        let mut p = Program::new("terminated");
        let key = p.start();
        assert!(p.runs(key));
        let mode = format!("freeze {} {} {}", key.pid, key.start, p.path);
        let holder = p.copy("holder.exe");
        let holder = p.run(&holder, &mode);
        let begun = Instant::now();
        while !p.dir.join("frozen").exists() {
            assert!(p.lives(holder) && begun.elapsed() < Duration::from_secs(20));
            sleep(Duration::from_millis(5));
        }
        assert!(p.stands_still(key));
        // `Child::kill` is `TerminateProcess`: none of its code runs any more.
        p.kid(holder).kill().unwrap();
        p.kid(holder).wait().unwrap();
        assert!(p.runs(key));
    }

    // ---- priority (R8)

    #[test]
    fn base_priority_tells_the_class() {
        let mut p = Program::new("classes");
        let key = p.start();
        let t = Target::open(key, &app(&p.path), true, PROCESS_SET_INFORMATION).unwrap();
        for (prio, want) in Prio::ALL.into_iter().zip([4, 6, 8, 10, 13]) {
            t.set_class(prio).unwrap();
            assert_eq!((base(key), prio.base()), (want, want));
            assert_eq!(t.class(), Some(prio));
        }
    }

    #[test]
    fn priority_is_set_kept_and_taken_back() {
        let mut p = Program::new("priority");
        let key = p.start();
        let mut w = worker(&Fake::default());
        let a = see(&w.shared, &p.path, &[key]);
        let own = Target::open(key, &app(&p.path), true, PROCESS_SET_INFORMATION).unwrap();
        own.set_class(Prio::BelowNormal).unwrap();

        let r = do_job(&mut w, Job::Priority(a, Some(Prio::High)));
        assert_eq!((r.done, r.failed.len()), (1, 0));
        // There is no history file here, and that is said.
        assert!(r.note.unwrap().contains("could not be saved"));
        assert_eq!(base(key), 13);
        assert_eq!(state(&w.shared, a).prio, Some(Prio::High));
        do_job(&mut w, Job::Priority(a, Some(Prio::AboveNormal)));
        assert_eq!(base(key), 10);

        // It changes itself: put right.
        own.set_class(Prio::Low).unwrap();
        w.take(Job::Drifted(vec![(key, a)]));
        assert_eq!(base(key), 10);
        // A new process gets it at its start, before the list of processes has it.
        let new = p.start();
        w.take(Job::Started(vec![(new, a)]));
        assert_eq!(base(new), 10);
        see(&w.shared, &p.path, &[new]);

        // Back to what it was before the first change.
        let r = do_job(&mut w, Job::Priority(a, None));
        assert_eq!((r.done, r.failed.len()), (2, 0));
        assert_eq!((base(key), base(new)), (6, 6));
        assert_eq!(state(&w.shared, a), State::default());
        assert!(do_job(&mut w, Job::Priority(a, None)).note.is_some());
    }

    #[test]
    fn protected_apps_are_refused_for_everything() {
        let fake = Fake::default();
        let mut w = worker(&fake);
        let core = format!(r"{}\System32\svchost.exe", windows_dir());
        // A key that no process has: there is nothing to be hit even if the refusal fails.
        let nobody = ProcKey { pid: 3, start: 1 };
        let a = see(&w.shared, &core, &[nobody]);
        for job in [
            Job::Disable(a, true),
            Job::Network(a, true),
            Job::Priority(a, Some(Prio::Low)),
            Job::Cores {
                app: a,
                mask: Some(1),
                keep: true,
            },
        ] {
            let r = do_job(&mut w, job);
            assert_eq!(r.failed, [(0, Guard::Core.to_string())]);
        }
        let system = see(&w.shared, "System", &[]);
        let r = do_job(&mut w, Job::Priority(system, Some(Prio::Low)));
        assert_eq!(r.failed, [(0, Guard::NoPath.to_string())]);
        assert!(fake.calls().is_empty());
        assert!(lock(&w.shared.rules).list.is_empty());
        for job in [
            Job::Kill {
                app: 99,
                only: None,
            },
            Job::Suspend(99),
            Job::Disable(99, true),
        ] {
            assert_eq!(do_job(&mut w, job).failed.len(), 1);
        }
    }

    // ---- trees and single processes

    /// A root that started a child that started a child, root first. All of them count.
    fn tree_of(p: &mut Program) -> Vec<ProcKey> {
        let root = p.run(&p.path.clone(), "tree 2");
        let mut keys = vec![root];
        let begun = Instant::now();
        while keys.len() < 3 {
            assert!(begun.elapsed() < Duration::from_secs(20), "no tree");
            sleep(Duration::from_millis(20));
            let mut snap = Snapshot::default();
            let last = keys[keys.len() - 1];
            let next = snap.take().unwrap().iter().find(|q| {
                // An older one may have had a parent with the same ID.
                q.parent == last.pid && q.key.start >= last.start
            });
            keys.extend(next.map(|q| q.key));
        }
        assert!(keys.iter().all(|&k| p.runs(k)));
        keys
    }

    /// What the sampler publishes about these processes, each with its app.
    fn see_tree(shared: &Shared, procs: &[(ProcKey, u32)]) {
        let mut snap = Snapshot::default();
        let now = snap.take().unwrap();
        let mut live = lock(&shared.live);
        for &(key, app) in procs {
            let parent = now.iter().find(|q| q.key == key).unwrap().parent;
            live.procs.insert(key, app);
            live.proc_now.push(crate::model::ProcNow {
                key,
                parent,
                app,
                cpu: 0,
                mem_kb: 0,
                more: None,
            });
        }
    }

    /// Whether the process of a test program, also one it has not started itself, has ended.
    fn gone(key: ProcKey) -> bool {
        let mut snap = Snapshot::default();
        let procs = snap.take().unwrap();
        procs.iter().all(|q| q.key != key)
    }

    #[test]
    fn a_tree_is_ended_and_nothing_else() {
        let mut p = Program::new("tree-end");
        let other = p.start();
        let tree = tree_of(&mut p);
        let mut w = worker(&Fake::default());
        let a = see(&w.shared, &p.path, &[]);
        let all: Vec<_> = tree.iter().chain([&other]).map(|&k| (k, a)).collect();
        see_tree(&w.shared, &all);
        let root = tree[0];
        let r = do_job(&mut w, Job::KillTree { app: a, root });
        assert_eq!((r.done, r.failed), (3, vec![]));
        assert!(tree.iter().all(|&k| gone(k)));
        assert!(p.lives(other) && p.runs(other));
    }

    #[test]
    fn a_row_is_ended_and_nothing_else() {
        let mut p = Program::new("row-end");
        let other = p.start();
        let tree = tree_of(&mut p);
        let mut w = worker(&Fake::default());
        let a = see(&w.shared, &p.path, &[]);
        let all: Vec<_> = tree.iter().chain([&other]).map(|&k| (k, a)).collect();
        see_tree(&w.shared, &all);
        // The last one has a row of its own, though one of this row has started it. The other
        // one is named with the start of a process that had its ID before.
        let old = ProcKey { start: 1, ..other };
        let procs = vec![tree[0], tree[1], old];
        let r = do_job(&mut w, Job::KillRow { app: a, procs });
        assert_eq!((r.done, r.failed), (2, vec![]));
        assert!(gone(tree[0]) && gone(tree[1]));
        assert!(p.runs(tree[2]) && p.runs(other));
        let procs = vec![tree[2]];
        assert_eq!(do_job(&mut w, Job::KillRow { app: a, procs }).done, 1);
        assert!(gone(tree[2]));
    }

    #[test]
    fn what_is_left_alone_takes_what_it_started_with_it() {
        let mut p = Program::new("tree-spare");
        let tree = tree_of(&mut p);
        let mut w = worker(&Fake::default());
        let a = see(&w.shared, &p.path, &[]);
        // The middle one is listed with an app that it does not belong to.
        let other = see(&w.shared, &p.path.replace("tc test", "other"), &[]);
        see_tree(&w.shared, &[(tree[0], a), (tree[1], other), (tree[2], a)]);
        let r = do_job(
            &mut w,
            Job::KillTree {
                app: a,
                root: tree[0],
            },
        );
        let why = [
            (tree[1].pid, No::Other.to_string()),
            (tree[2].pid, BELOW_GUARDED.to_string()),
        ];
        assert_eq!((r.done, r.failed), (1, why.to_vec()));
        assert!(p.runs(tree[1]) && p.runs(tree[2]));
        for root in [tree[1], tree[2]] {
            let app = if root == tree[1] { other } else { a };
            do_job(&mut w, Job::KillTree { app, root });
        }
        let left = tree[2];
        do_job(
            &mut w,
            Job::Kill {
                app: a,
                only: Some(left),
            },
        );
        assert!(gone(left));
    }

    #[test]
    fn a_protected_root_refuses_the_whole_tree() {
        let mut p = Program::new("tree-root");
        let kid = p.start();
        let mut snap = Snapshot::default();
        let pid = std::process::id();
        let procs = snap.take().unwrap();
        let me = procs.iter().find(|q| q.key.pid == pid).unwrap().key;
        let mut w = worker(&Fake::default());
        let ours = see(&w.shared, own_path(), &[]);
        let a = see(&w.shared, &p.path, &[]);
        see_tree(&w.shared, &[(me, ours), (kid, a)]);
        let r = do_job(
            &mut w,
            Job::KillTree {
                app: ours,
                root: me,
            },
        );
        assert_eq!((r.done, r.failed), (0, vec![(pid, Guard::Own.to_string())]));
        assert!(p.runs(kid));
    }

    #[test]
    fn one_process_is_paused_and_the_others_run() {
        let mut p = Program::new("one-paused");
        let (one, two) = (p.start(), p.start());
        assert!(p.runs(one) && p.runs(two));
        let mut w = worker(&Fake::default());
        let a = see(&w.shared, &p.path, &[one, two]);
        assert_eq!(do_job(&mut w, Job::SuspendOne(a, one)).done, 1);
        assert!(do_job(&mut w, Job::SuspendOne(a, one)).note.is_some());
        assert!(p.stands_still(one) && p.runs(two));
        let s = state(&w.shared, a);
        assert_eq!((s.paused, s.partly, s.frozen), (true, true, vec![one]));
        assert_eq!(do_job(&mut w, Job::ResumeOne(a, one)).done, 1);
        assert!(p.runs(one));
        assert_eq!(state(&w.shared, a), State::default());
        assert!(do_job(&mut w, Job::ResumeOne(a, one)).note.is_some());
        do_job(&mut w, Job::SuspendOne(a, two));
        drop(w);
        assert!(p.runs(two));
    }

    #[test]
    fn command_line_and_rights_are_told() {
        let mut p = Program::new("command-line");
        let key = p.start();
        let mut w = worker(&Fake::default());
        let a = see(&w.shared, &p.path, &[key]);
        let r = do_job(&mut w, Job::CommandLine(a, key));
        let line = r.note.unwrap();
        let quoted = format!("\"{}\"", p.path);
        assert!(line.starts_with(&quoted), "{line}");
        assert!(line.ends_with("control::tests::child --ignored"), "{line}");
        let old = ProcKey { start: 1, ..key };
        assert_eq!(do_job(&mut w, Job::CommandLine(a, old)).failed.len(), 1);
        // The table of processes asks for the same, and never gets it of another process.
        let seen = glance(key, true).unwrap();
        assert!(seen.line.starts_with(&quoted) && !seen.user.is_empty());
        assert_eq!(seen.admin, Some(crate::single::is_elevated()));
        assert_eq!(glance(key, false).unwrap().line, "");
        assert_eq!(glance(old, true), None);
        let t = Target::open(key, &app(&p.path), true, PROCESS_QUERY_LIMITED_INFORMATION);
        assert_eq!(t.unwrap().elevated(), Some(crate::single::is_elevated()));
    }

    /// A child without the administrator part of our rights.
    #[test]
    #[ignore = "needs admin"]
    fn admin_a_restricted_child_is_not_elevated() {
        use windows::core::HSTRING;
        use windows::Win32::System::Threading::{TerminateProcess, CREATE_SUSPENDED};
        assert!(crate::single::is_elevated());
        let p = Program::new("restricted");
        let exe = HSTRING::from(&p.path);
        let mut line: Vec<u16> = format!("\"{}\"", p.path)
            .encode_utf16()
            .chain([0])
            .collect();
        let flags = CREATE_SUSPENDED | CREATE_NO_WINDOW;
        let made = crate::launch::start_restricted(
            PCWSTR(exe.as_ptr()),
            &mut line,
            flags,
            PCWSTR::null(),
            None,
        )
        .unwrap();
        // SAFETY: the handles are new and ours.
        let (process, _thread) = unsafe {
            (
                windows::core::Owned::new(made.hProcess),
                windows::core::Owned::new(made.hThread),
            )
        };
        let mut snap = Snapshot::default();
        let procs = snap.take().unwrap();
        let found = procs.iter().find(|q| q.key.pid == made.dwProcessId);
        let key = found.unwrap().key;
        let t = Target::open(key, &app(&p.path), true, PROCESS_QUERY_LIMITED_INFORMATION);
        let elevated = t.unwrap().elevated();
        // SAFETY: our own child.
        unsafe { TerminateProcess(*process, 0) }.unwrap();
        assert_eq!(elevated, Some(false));
    }

    // ---- cores

    #[test]
    fn a_core_mask_is_never_empty() {
        assert_eq!(core_mask(Some(0b101), 0b1111, 1), Ok(0b101));
        assert_eq!(core_mask(None, 0b1111, 1), Ok(0b1111));
        assert_eq!(core_mask(Some(u64::MAX), 0b11, 1), Ok(0b11));
        for none in [0, 0b1_0000] {
            assert!(core_mask(Some(none), 0b1111, 1).is_err());
        }
        assert_eq!(core_mask(Some(1), 0b1111, 2), Err(MANY_CORES));
        assert_eq!(core_mask(None, 0, 1), Err(MANY_CORES));
    }

    #[test]
    fn cores_are_set_kept_and_taken_back() {
        let (all, groups) = pc_cores();
        if groups != 1 || all.count_ones() < 2 {
            return;
        }
        let one = 1 << all.trailing_zeros();
        let mut p = Program::new("cores");
        let first = p.start();
        let mut w = worker(&Fake::default());
        let a = see(&w.shared, &p.path, &[first]);
        let meta = app(&p.path);
        let has = |key| {
            let right = PROCESS_QUERY_LIMITED_INFORMATION;
            Target::open(key, &meta, true, right).unwrap().cores()
        };
        let cores = |mask, keep| Job::Cores { app: a, mask, keep };
        let r = do_job(&mut w, cores(Some(one), true));
        assert_eq!((r.done, r.failed, has(first)), (1, vec![], Some(one)));
        assert_eq!(state(&w.shared, a).cores, Some(one));
        // An empty mask changes nothing.
        assert_eq!(do_job(&mut w, cores(Some(0), true)).failed.len(), 1);
        assert_eq!(state(&w.shared, a).cores, Some(one));
        let later = p.start();
        see(&w.shared, &p.path, &[later]);
        w.take(Job::Started(vec![(later, a)]));
        assert_eq!(has(later), Some(one));
        w.take(Job::Asked(3, Box::new(Job::Look(a))));
        let Reply::App(look) = wait_reply(&w.shared, 3) else {
            panic!("no look");
        };
        assert_eq!(look.cores, Some((one, all)));
        let r = do_job(&mut w, cores(None, true));
        assert_eq!((r.done, has(first), has(later)), (2, Some(all), Some(all)));
        assert_eq!(state(&w.shared, a), State::default());
        // Without `keep` it is for what runs now only.
        do_job(&mut w, cores(Some(one), false));
        assert_eq!((has(first), state(&w.shared, a).cores), (Some(one), None));
    }

    // ---- dumps

    #[test]
    fn dumps_of_windows_own_processes_are_refused() {
        assert!(!target::no_dump(false, Some(1)));
        assert!(target::no_dump(true, Some(1)));
        assert!(target::no_dump(false, Some(0)));
        assert!(target::no_dump(false, None));
    }

    const DUMP_VAR: &str = "TASKCONTROL_CONTROL_DUMP";

    /// In a process of its own: there is one dump at a time for the whole program, and the tests
    /// of `dump` save theirs in this one.
    #[test]
    fn a_dump_does_not_hold_up_end() {
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "control::tests::dump_child", "--ignored"])
            .env(DUMP_VAR, "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .creation_flags(CREATE_NO_WINDOW.0)
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    #[ignore = "run by a_dump_does_not_hold_up_end"]
    fn dump_child() {
        if std::env::var_os(DUMP_VAR).is_none() {
            return;
        }
        let mut p = Program::new("dumped");
        let (big, other) = (p.run(&p.path.clone(), "hold"), p.start());
        assert!(p.runs(big) && p.runs(other));
        let mut w = Worker::new(Shared::new(Some(p.dir.clone())), Fake::default().api());
        w.load();
        let a = see(&w.shared, &p.path, &[big, other]);
        let answer = |w: &mut Worker, id, job| {
            w.take(Job::Asked(id, Box::new(job)));
            match wait_reply(&w.shared, id) {
                Reply::Action(r) => r,
                other => panic!("{other:?}"),
            }
        };
        let files = || std::fs::read_dir(p.dir.join("dumps")).map_or(0, |d| d.count());

        let asked = answer(&mut w, 1, Job::Estimate(a, big));
        // Where the tests run in session 0 there is nothing to save.
        let mut own = 0;
        // SAFETY: `own` outlives the call.
        unsafe {
            windows::Win32::System::RemoteDesktop::ProcessIdToSessionId(
                std::process::id(),
                &mut own,
            )
        }
        .unwrap();
        if own == 0 {
            assert_eq!(asked.failed, [(big.pid, target::NO_DUMP.to_string())]);
            return;
        }
        let note = asked.note.unwrap();
        let (needed, free) = note.split_once('|').unwrap();
        assert!(needed.parse::<u64>().unwrap() > 512 << 20, "{note}");
        assert!(free.parse::<u64>().unwrap() > 0, "{note}");

        let saved = answer(&mut w, 2, Job::Dump { app: a, key: other });
        let file = PathBuf::from(saved.note.unwrap());
        assert!(file.starts_with(p.dir.join("dumps")));
        assert_eq!(&std::fs::read(&file).unwrap()[..4], b"MDMP");
        std::fs::remove_file(file).unwrap();

        // While one is saved, ending works: also ending the program that is saved.
        w.take(Job::Asked(3, Box::new(Job::Dump { app: a, key: big })));
        let begun = Instant::now();
        while !crate::dump::now().is_some_and(|s| s.written > 1 << 20) {
            assert!(begun.elapsed() < Duration::from_secs(30), "nothing written");
            sleep(Duration::from_millis(1));
        }
        for (id, key) in [(4, other), (5, big)] {
            let end = Job::Kill {
                app: a,
                only: Some(key),
            };
            assert_eq!(answer(&mut w, id, end).done, 1);
            if key == other {
                assert!(crate::dump::now().is_some(), "End waited for the dump");
            }
        }
        let Reply::Action(cut) = wait_reply(&w.shared, 3) else {
            panic!("no answer");
        };
        assert_eq!((cut.done, files()), (0, 0), "{cut:?}");
    }

    // ---- the shell

    #[test]
    fn only_windows_explorer_is_the_shell() {
        let shell = |p| target::is_shell_file(p, r"C:\Windows");
        assert!(shell(r"c:\windows\Explorer.EXE"));
        for other in [
            r"C:\Windows\System32\explorer.exe",
            r"C:\Users\a\explorer.exe",
        ] {
            assert!(!shell(other), "{other}");
        }
        assert!(!target::is_shell_file(r"\explorer.exe", ""));
        // A process that is not the shell is not ended, however it is asked for.
        let mut p = Program::new("shell");
        let key = p.start();
        assert!(end_shell(key.pid).is_err());
        assert!(end_shell(std::process::id()).is_err());
        assert!(p.lives(key));
    }

    #[test]
    fn a_shell_restart_waits_before_it_starts_one() {
        use std::cell::Cell;
        let waits = [Duration::ZERO; 2];
        let now = Cell::new(Some(1));
        let started = Cell::new(false);
        let start = |pid: Option<u32>| {
            let (now, started) = (&now, &started);
            move || {
                started.set(true);
                now.set(pid);
                Ok(Rights::User)
            }
        };
        let ends = |next: Option<u32>| {
            let now = &now;
            move |pid| {
                assert_eq!(pid, 1);
                now.set(next);
                Ok(())
            }
        };
        // Windows brings it back: none is started.
        let r = restart_with(|| now.get(), ends(Some(2)), start(Some(3)), waits);
        assert_eq!((r.done, r.failed.len(), started.get()), (1, 0, false));
        // It does not: we start one.
        now.set(Some(1));
        let r = restart_with(|| now.get(), ends(None), start(Some(3)), waits);
        assert_eq!((r.done, started.replace(false)), (1, true));
        // It stays away.
        now.set(Some(1));
        let r = restart_with(|| now.get(), ends(None), start(None), waits);
        assert_eq!(r.failed, [(0, NO_SHELL.to_string())]);
        // None at the start: nothing is ended.
        now.set(None);
        let never = |_| panic!("ended");
        assert_eq!(
            restart_with(|| now.get(), never, start(Some(4)), waits).done,
            1
        );
        // It cannot be ended: none is started beside it.
        now.set(Some(1));
        started.set(false);
        let r = restart_with(|| now.get(), |_| Err("no".into()), start(Some(5)), waits);
        assert_eq!((r.failed, started.get()), (vec![(0, "no".into())], false));
    }

    // ---- rules

    #[test]
    fn disable_ends_the_app_and_every_later_start() {
        let mut p = Program::new("disable");
        let key = p.start();
        let fake = Fake::default();
        let mut w = worker(&fake);
        let a = see(&w.shared, &p.path, &[key]);

        // Windows refuses: nothing has changed, and it is not ended.
        *lock(&fake.fail) = Some("disable".into());
        let r = do_job(&mut w, Job::Disable(a, true));
        assert_eq!((r.done, r.failed), (0, vec![(0, "no".into())]));
        assert_eq!(state(&w.shared, a), State::default());
        assert!(p.runs(key));

        *lock(&fake.fail) = None;
        let r = do_job(&mut w, Job::Disable(a, true));
        assert_eq!((r.done, r.failed.len()), (1, 0));
        assert_eq!(state(&w.shared, a).disabled, Some(true));
        assert!(!p.lives(key));

        // Started in a way that the rule in Windows does not cover.
        let new = p.start();
        w.take(Job::Started(vec![(new, a)]));
        assert!(!p.lives(new));

        // By its short name, if the volume has those: another app, but the same file.
        if let Some(short) = short_path(&p.path) {
            let new = p.run(&short, "count");
            let b = see(&w.shared, &short, &[]);
            assert_ne!(a, b);
            w.take(Job::Started(vec![(new, b)]));
            assert!(!p.lives(new), "{short}");
        } else {
            println!("no short names on this volume: not checked");
        }
        // Through a junction: Windows reports the real folder.
        let link = p.dir.with_extension("link");
        let made = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, &p.dir])
            .creation_flags(CREATE_NO_WINDOW.0)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let file = p.path.rsplit('\\').next().unwrap().to_string();
        let new = p.run(link.join(file).to_str().unwrap(), "count");
        std::fs::remove_dir(&link).unwrap();
        w.take(Job::Started(vec![(new, a)]));
        assert!(!p.lives(new));

        // A copy in another folder is another app.
        let copy = p.copy(r"other\tc test disable.exe");
        let new = p.run(&copy, "count");
        let c = see(&w.shared, &copy, &[]);
        w.take(Job::Started(vec![(new, c)]));
        assert!(p.runs(new));

        fake.calls();
        let r = do_job(&mut w, Job::Disable(a, false));
        assert_eq!((r.done, r.failed.len()), (0, 0));
        assert_eq!(fake.calls(), [format!("enable {}", p.path)]);
        assert_eq!(state(&w.shared, a), State::default());
        let new = p.start();
        w.take(Job::Started(vec![(new, a)]));
        assert!(p.runs(new));
    }

    #[test]
    fn an_app_is_opened_again_only_from_the_same_file() {
        let dir = crate::recorder::test_dir("open-again");
        let path = dir.join("tc open.exe").to_str().unwrap().to_owned();
        std::fs::copy(format!(r"{}\System32\where.exe", windows_dir()), &path).unwrap();
        let known = || facts::sha256(&mut std::fs::File::open(&path).unwrap());
        let ended = |failed: &[&str]| Report {
            app: 7,
            done: 2,
            failed: failed.iter().map(|f| (1, f.to_string())).collect(),
            ..Report::default()
        };
        let started = std::cell::Cell::new(0);
        let start = |found: &launch::Found| {
            started.set(started.get() + 1);
            // It runs although we hold it, and until then nobody can change it.
            assert!(
                std::fs::write(&path, "other").is_err() && std::fs::remove_file(&path).is_err()
            );
            let made = Command::new(&found.path)
                .creation_flags(CREATE_NO_WINDOW.0)
                .output();
            made.map(|_| Rights::User).map_err(|e| e.to_string())
        };
        type Kill = fn() -> Report;
        let never: Kill = || panic!("it was ended");

        let r = open_again(7, &app(&path), known(), None::<Kill>, start);
        assert_eq!((r.app, r.done, r.failed, started.get()), (7, 1, vec![], 1));
        let r = open_again(7, &app(&path), known(), Some(|| ended(&[])), start);
        assert_eq!((r.done, r.failed.len(), started.get()), (2, 0, 2));
        // It did not end, so there is no second one.
        let r = open_again(7, &app(&path), known(), Some(|| ended(&["no"])), start);
        assert_eq!((r.failed.len(), started.get()), (1, 2));

        // Nothing is ended for something that will not start.
        let refused = |meta: AppMeta, known| {
            let r = open_again(7, &meta, known, Some(never), start);
            assert_eq!((r.done, r.failed.len(), started.get()), (0, 1, 2));
            r.failed[0].1.clone()
        };
        assert!(refused(app(&path), None).contains("not been checked"));
        assert!(refused(app(&path), Some([1; 32])).contains("has changed"));
        assert!(refused(app(r"C:\nowhere\a.exe"), Some([1; 32])).contains("cannot be read"));
        assert!(refused(app("a.exe"), Some([1; 32])).contains("cannot be read"));
        assert!(refused(app(own_path()), known()).contains("Task Control"));
        let store = AppMeta {
            package: "Maker.App_1".into(),
            ..app(&path)
        };
        assert!(refused(store, known()).contains("Start menu"));
        let before = known();
        std::fs::write(&path, "another program").unwrap();
        assert!(refused(app(&path), before).contains("has changed"));
        let _ = std::fs::remove_dir_all(dir);
    }

    fn short_path(path: &str) -> Option<String> {
        use windows::Win32::Storage::FileSystem::GetShortPathNameW;
        let (w, mut buf) = (wide(path)?, [0u16; 600]);
        let n = unsafe { GetShortPathNameW(PCWSTR(w.as_ptr()), Some(&mut buf)) } as usize;
        let short = String::from_utf16_lossy(buf.get(..n)?);
        (short.rsplit('\\').next()?.contains('~')).then_some(short)
    }

    #[test]
    fn network_rule_says_when_it_has_no_effect() {
        let fake = Fake::default();
        let mut w = worker(&fake);
        let a = see(&w.shared, r"C:\App\a.exe", &[]);
        for (firewall, word) in [
            (Firewall::Off, "Windows Firewall is off"),
            (Firewall::Managed, "organization"),
        ] {
            *lock(&fake.firewall) = Some(firewall);
            let r = do_job(&mut w, Job::Network(a, true));
            assert!(r.failed.is_empty());
            assert!(r.note.unwrap().contains(word));
            assert_eq!(state(&w.shared, a).blocked, Some(true));
        }
        *lock(&fake.fail) = Some("App".into());
        let r = do_job(&mut w, Job::Network(a, false));
        assert_eq!(r.failed, [(0, r"C:\App\a.exe: no".into())]);
        assert_eq!(state(&w.shared, a).blocked, Some(true));
        assert_eq!(state(&w.shared, a).disabled, None);
    }

    #[test]
    fn a_freed_path_stays_free_and_what_fails_stays() {
        let fake = Fake::default();
        let mut w = worker(&fake);
        let old = see(&w.shared, r"C:\App\1.0\a.exe", &[]);
        let new = see(&w.shared, r"C:\App\1.1\a.exe", &[]);
        let other = see(&w.shared, r"C:\Other\a.exe", &[]);
        for a in [old, other] {
            do_job(&mut w, Job::Disable(a, true));
        }
        let first = w.rule(old, RuleKind::Disable).unwrap().id;
        let meta = w.meta(new).unwrap();
        let mut rule = new_rule(RuleKind::Disable, &meta.path);
        rule.origin = Some(first);
        w.extend(new, &meta, rule.clone());
        w.extend(new, &meta, rule); // the second start of it
        assert_eq!(w.rules.len(), 3);
        assert_eq!(lock(&w.shared.notices).len(), 1);
        fake.calls();

        *lock(&fake.fail) = Some("1.1".into());
        let r = do_job(&mut w, Job::Disable(new, false));
        assert_eq!(r.failed.len(), 1);
        assert_eq!(state(&w.shared, new).disabled, Some(true));
        *lock(&fake.fail) = None;
        fake.calls();
        let facts = facts::Facts {
            sign: Sign::Valid,
            signer: "Maker".into(),
            ..Default::default()
        };
        for app in [old, new, other] {
            lock(&w.shared.apps).set_facts(app, &facts);
        }
        // Both when it was extended to the path and when the user made it for the path.
        for _ in 0..2 {
            do_job(&mut w, Job::Disable(new, false));
            assert_eq!(fake.calls(), [r"enable C:\App\1.1\a.exe"]);
            w.take(Job::Known(new));
            assert_eq!(state(&w.shared, new).disabled, None);
            assert_eq!(state(&w.shared, old).disabled, Some(true));
            let id = w.rule(old, RuleKind::Disable).unwrap().id;
            for (_, r) in w.rules.iter_mut().filter(|(_, r)| r.id == id) {
                r.value = 0;
            }
            do_job(&mut w, Job::Disable(new, true));
            fake.calls();
        }
        assert_eq!(w.rule(other, RuleKind::Disable).unwrap().value, 0);
        do_job(&mut w, Job::Disable(old, false));
        assert_eq!(state(&w.shared, old).disabled, None);
        assert_eq!(state(&w.shared, new).disabled, Some(true));
        assert_eq!(state(&w.shared, other).disabled, Some(true));
    }

    #[test]
    fn a_failed_extension_is_told() {
        let fake = Fake::default();
        let mut w = worker(&fake);
        let a = see(&w.shared, r"C:\App\1.1\a.exe", &[]);
        *lock(&fake.fail) = Some("App".into());
        let meta = w.meta(a).unwrap();
        w.extend(a, &meta, new_rule(RuleKind::Disable, &meta.path));
        assert!(w.rules.is_empty());
        let notices = lock(&w.shared.notices).clone();
        assert!(matches!(notices[..], [Notice::Say { warning: true, .. }]));
    }

    /// A worker with a real history file, and what stops its writer.
    fn with_history(dir: &Path, api: block::Api) -> (Worker, Receiver<Job>, impl FnOnce()) {
        let shared = Shared::new(Some(dir.to_path_buf()));
        let (tx, jobs) = channel();
        shared.control.set(tx).unwrap();
        let (tx, thread) = spawn_writer(shared.clone());
        let mut w = Worker::new(shared, api);
        w.load();
        (w, jobs, move || {
            tx.send(WriterMsg::Stop).unwrap();
            thread.join().unwrap();
        })
    }

    fn until_loaded(w: &mut Worker, jobs: &Receiver<Job>) {
        while w.waiting.is_some() {
            w.take(jobs.recv_timeout(Duration::from_secs(20)).unwrap());
        }
    }

    #[test]
    fn rules_are_stored_and_compared_with_windows() {
        let dir = test_dir("control-rules");
        let fake = Fake::default();
        *lock(&fake.found) = Some(Found::default());
        let [a, b, c, d] = ["a", "b", "c", "d"].map(|n| format!(r"C:\App\{n}.exe"));
        {
            let (mut w, jobs, stop) = with_history(&dir, fake.api());
            let ids = [&a, &b, &c].map(|p| see(&w.shared, p, &[]));
            // Before the rules are read: it waits, and is answered then.
            w.take(Job::Asked(9, Box::new(Job::Disable(ids[0], true))));
            assert!(fake.calls().is_empty() && lock(&w.shared.replies).is_empty());
            until_loaded(&mut w, &jobs);
            match lock(&w.shared.replies).pop() {
                Some((9, Reply::Action(r))) => assert_eq!((r.failed, r.note), (vec![], None)),
                other => panic!("{other:?}"),
            }
            do_job(&mut w, Job::Network(ids[1], true));
            let r = do_job(&mut w, Job::Priority(ids[2], Some(Prio::Low)));
            assert_eq!(
                r,
                Report {
                    app: ids[2],
                    ..Report::default()
                }
            );
            do_job(&mut w, Job::Priority(ids[2], Some(Prio::High)));
            do_job(&mut w, Job::Disable(ids[2], true));
            do_job(&mut w, Job::Disable(ids[2], false));
            // Used now, a minute ago, and never.
            let now = unix_now();
            let mut act = lock(&w.shared.activity);
            act.insert(ids[0], [i64::MAX, 0, 0, 0]);
            act.insert(ids[1], [now - 60, 5, 0, 0]);
            act.insert(ids[2], [0, 5, 0, 0]);
            drop(act);
            w.keep_net();
            stop();
        }
        // Another program removed the rule for a; b is there; d was made but not stored; c is
        // only half made.
        *lock(&fake.found) = Some(Found {
            whole: vec![
                (RuleKind::Network, b.to_uppercase()),
                (RuleKind::Disable, d.clone()),
            ],
            halves: vec![(RuleKind::Disable, c.clone())],
        });
        fake.calls();
        for round in 0..2 {
            let (mut w, jobs, stop) = with_history(&dir, fake.api());
            until_loaded(&mut w, &jobs);
            assert_eq!(fake.calls(), [format!("enable {c}")]);
            let ids = [&a, &b, &c, &d].map(|p| w.app_of(p));
            let states = ids.map(|i| state(&w.shared, i));
            assert_eq!(states[0].disabled, Some(false), "{round}");
            assert_eq!(states[1].blocked, Some(true));
            assert_eq!(
                (states[2].prio, states[2].disabled),
                (Some(Prio::High), None)
            );
            assert_eq!(states[3].disabled, Some(true));
            let list = lock(&w.shared.rules).list.clone();
            assert_eq!(list.len(), 4);
            let mut nums: Vec<_> = list.iter().map(|r| r.id).collect();
            nums.dedup();
            assert_eq!(nums.len(), 4);
            let now = unix_now();
            let act = lock(&w.shared.activity).clone();
            assert!((now - 60..=now).contains(&act[&ids[0]][0]));
            assert!((now - 120..=now - 60).contains(&act[&ids[1]][0]));
            assert!(!act.contains_key(&ids[2]));
            stop();
        }
        // Not known is not "gone".
        *lock(&fake.found) = None;
        let (mut w, jobs, stop) = with_history(&dir, fake.api());
        until_loaded(&mut w, &jobs);
        let a = w.app_of(&a);
        assert_eq!(state(&w.shared, a).disabled, Some(true));
        assert!(w.unsure.is_some());
        // Turned on again.
        *lock(&fake.found) = Some(Found::default());
        w.compare();
        w.publish();
        assert_eq!(state(&w.shared, a).disabled, Some(false));
        let r = do_job(&mut w, Job::Disable(a, true));
        assert!(r.failed.is_empty());
        assert_eq!(state(&w.shared, a).disabled, Some(true));
        assert_eq!(w.rules.len(), 4);
        stop();

        // After `--restore` nothing comes back, also not the priority, which Windows does not keep.
        *lock(&fake.restored) = true;
        for _ in 0..2 {
            let (mut w, jobs, stop) = with_history(&dir, fake.api());
            until_loaded(&mut w, &jobs);
            assert!(w.rules.is_empty() && lock(&w.shared.rules).apps.is_empty());
            stop();
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// With the real rules in Windows, for a program of this test only.
    #[test]
    #[ignore = "needs admin"]
    fn admin_real_rules_hold_until_restored() {
        use crate::reg::{self, Root};
        if !crate::single::is_elevated() {
            return println!("skipped: no administrator rights, so this proves nothing here");
        }
        struct Back;
        impl Drop for Back {
            fn drop(&mut self) {
                println!("left at the end: {:?}", block::remove_all());
                let _ = reg::delete_key(Root::Machine, crate::setup::STATE_KEY);
            }
        }
        let _back = Back;
        // The program lists its tests, if it is this one that starts.
        let starts = |path: &str| {
            let out = Command::new(path).arg("--list").output().unwrap();
            !out.stdout.is_empty()
        };
        let mut p = Program::new("rules");
        p.path = p.copy(r"1.0\tc test rules.exe");
        let (one, moved) = (p.start(), p.copy(r"2.0\tc test rules.exe"));
        let dir = test_dir("control-real");
        let start = || {
            let (mut w, jobs, stop) = with_history(&dir, block::Api::default());
            until_loaded(&mut w, &jobs);
            (w, stop)
        };
        {
            let (mut w, stop) = start();
            let a = see(&w.shared, &p.path, &[one]);
            assert!(starts(&p.path));
            for done in [1, 0] {
                let r = do_job(&mut w, Job::Disable(a, true));
                assert_eq!((r.done, &r.failed, &r.note), (done, &vec![], &None));
                assert!(!starts(&p.path) && starts(&moved));
                lock(&w.shared.live).procs.clear();
            }
            let r = do_job(&mut w, Job::Network(a, true));
            println!("network: {r:?}");
            assert!(r.failed.is_empty());
            do_job(&mut w, Job::Priority(a, Some(Prio::Low)));
            stop();
        }
        {
            let (mut w, stop) = start();
            let a = w.app_of(&p.path);
            let now = state(&w.shared, a);
            assert_eq!((now.disabled, now.blocked), (Some(true), Some(true)));

            // Its next version, in another folder.
            let b = see(&w.shared, &moved, &[]);
            let facts = facts::Facts {
                sign: Sign::Valid,
                signer: "Maker".into(),
                ..Default::default()
            };
            for app in [a, b] {
                lock(&w.shared.apps).set_facts(app, &facts);
            }
            w.take(Job::Known(b));
            let now = state(&w.shared, b);
            assert_eq!((now.disabled, now.blocked), (Some(true), Some(true)));
            assert!(!starts(&moved));
            let r = do_job(&mut w, Job::Disable(b, false));
            assert!(r.failed.is_empty());
            w.take(Job::Known(b));
            assert!(starts(&moved) && !starts(&p.path));
            stop();
        }
        assert_eq!(crate::setup::restore(true), 0);
        assert!(starts(&p.path));
        assert_eq!(block::found(), Ok(Found::default()));
        for _ in 0..2 {
            let (w, stop) = start();
            assert!(w.rules.is_empty());
            stop();
        }
        assert!(!crate::setup::take_restored());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn jobs_left_at_the_end_are_answered() {
        let shared = Shared::new(None);
        let (tx, rx) = channel();
        let mut w = Worker::new(shared.clone(), Fake::default().api());
        // As if the rules were never read: the control thread has no sender to be told with.
        shared.control.set(tx.clone()).unwrap();
        w.waiting = Some(vec![Job::Asked(5, Box::new(Job::Disable(1, true)))]);
        tx.send(Job::Stop).unwrap();
        tx.send(Job::Asked(6, Box::new(Job::Kill { app: 1, only: None })))
            .unwrap();
        w.run(&rx);
        let replies = lock(&shared.replies).clone();
        assert_eq!(replies, [(5, Reply::Failed), (6, Reply::Failed)]);
    }

    // ---- look and reveal

    fn wait_reply(shared: &Shared, id: u64) -> Reply {
        let begun = Instant::now();
        loop {
            let mut replies = lock(&shared.replies);
            if let Some(at) = replies.iter().position(|r| r.0 == id) {
                return replies.swap_remove(at).1;
            }
            drop(replies);
            assert!(begun.elapsed() < Duration::from_secs(20));
            sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn look_names_the_user_of_each_process() {
        let mut p = Program::new("look");
        let (one, two) = (p.start(), p.start());
        let mut w = worker(&Fake::default());
        let a = see(&w.shared, &p.path, &[one, two]);
        w.take(Job::Asked(3, Box::new(Job::Look(a))));
        let Reply::App(look) = wait_reply(&w.shared, 3) else {
            panic!("no look");
        };
        assert_eq!((look.guard, look.procs.len()), (None, 2));
        let user = std::env::var("USERNAME").unwrap();
        for proc in &look.procs {
            assert!(proc.user.eq_ignore_ascii_case(&user), "{}", proc.user);
            assert_eq!(proc.elevated, Some(crate::single::is_elevated()));
        }
        w.take(Job::Asked(4, Box::new(Job::Look(99))));
        assert_eq!(wait_reply(&w.shared, 4), Reply::Failed);
    }

    #[test]
    fn reveal_opens_only_files_that_are_there() {
        assert!(reveal(own_path(), None).is_ok());
        assert!(reveal("System", None).is_err());
        assert!(reveal(r"C:\no such folder\a.exe", None).is_err());
        assert!(reveal("C:\\a\" /root,\"C:\\b.exe", None).is_err());
        assert!(reveal("", None).is_err());
        // Nothing leads Explorer into the data folder, however the path is written.
        let dir = crate::recorder::test_dir("reveal data");
        std::fs::create_dir(dir.join("dumps")).unwrap();
        let file = dir.join("dumps").join("a.dmp");
        std::fs::write(&file, "1").unwrap();
        let file = file.to_str().unwrap();
        for path in [file.to_string(), file.to_uppercase()] {
            let why = reveal(&path, Some(&dir)).unwrap_err();
            assert!(why.contains("only administrators"), "{why}");
        }
        assert!(reveal(dir.to_str().unwrap(), Some(&dir)).is_err());
        assert!(reveal(file, Some(&dir.join("dum"))).is_ok());
        let installed = format!(r"{}\dumps\a.dmp", crate::single::DATA_DIR);
        let why = reveal(&installed, None).unwrap_err();
        assert!(why.contains("only administrators"), "{why}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // ---- the sampler's part

    fn proc(pid: u32, base: i32) -> ProcRaw {
        ProcRaw {
            key: ProcKey { pid, start: 1 },
            parent: 0,
            image: "a.exe".into(),
            cpu_100ns: 0,
            mem_kb: 0,
            read: None,
            write: None,
            threads: 1,
            handles: 1,
            base_priority: base,
        }
    }

    fn rule_for(shared: &Shared, app: u32, prio: Option<Prio>) {
        let state = State {
            prio,
            ..State::default()
        };
        lock(&shared.rules).apps.insert(app, state);
        shared.rules_gen.fetch_add(1, Release);
    }

    #[test]
    fn watch_finds_starts_and_drifts() {
        let shared = Shared::new(None);
        let (tx, rx) = channel();
        shared.control.set(tx).unwrap();
        let mut watch = Watch::default();
        let mut procs = vec![proc(1, 8), proc(2, 8), proc(3, 8)];
        let mut apps: HashMap<_, _> = procs
            .iter()
            .zip([10, 10, 20])
            .map(|(p, a)| (p.key, a))
            .collect();
        let first: Vec<_> = apps.iter().map(|(k, a)| (*k, *a)).collect();
        watch.tick(&shared, &procs, &apps, &[], &first);
        assert_eq!(rx.try_recv(), Ok(Job::Started(first)));
        watch.tick(&shared, &procs, &apps, &[], &[]);
        assert!(rx.try_recv().is_err(), "nothing to do, nothing sent");

        rule_for(&shared, 10, Some(Prio::High));
        procs[0].base_priority = 13;
        let wrong = Job::Drifted(vec![(procs[1].key, 10)]);
        for _ in 0..3 {
            watch.tick(&shared, &procs, &apps, &[], &[]);
            assert_eq!(rx.try_recv(), Ok(wrong.clone()));
        }
        // Left alone after three times in a row, and tried once a minute.
        let later = (0..60).filter(|_| {
            watch.tick(&shared, &procs, &apps, &[], &[]);
            rx.try_recv().is_ok()
        });
        assert_eq!(later.count(), 1);
        // It held once, so it counts from the start again.
        procs[1].base_priority = 13;
        watch.tick(&shared, &procs, &apps, &[], &[]);
        assert!(rx.try_recv().is_err());
        procs[1].base_priority = 4;
        watch.tick(&shared, &procs, &apps, &[], &[]);
        assert_eq!(rx.try_recv(), Ok(wrong));

        // A new process of the app.
        procs.push(proc(4, 8));
        apps.insert(procs[3].key, 10);
        procs[1].base_priority = 13;
        watch.tick(&shared, &procs, &apps, &[], &[(procs[3].key, 10)]);
        assert_eq!(rx.try_recv(), Ok(Job::Started(vec![(procs[3].key, 10)])));
        assert_eq!(rx.try_recv(), Ok(Job::Drifted(vec![(procs[3].key, 10)])));
        rule_for(&shared, 10, None);
        watch.tick(&shared, &procs, &apps, &[], &[]);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn network_use_is_now_or_a_time() {
        let shared = Shared::new(None);
        let mut watch = Watch::default();
        let mut e = Entry {
            id: 5,
            mask: 1 << A_NET_TX,
            ..Entry::default()
        };
        let quiet = Entry {
            id: 6,
            ..Entry::default()
        };
        let net = |app| lock(&shared.activity).get(&app).map(|a| a[0]);
        lock(&shared.activity).insert(5, [1, 2, 3, 4]);
        watch.net(&shared, &[e, quiet], 1000);
        assert_eq!((net(5), net(6)), (Some(i64::MAX), None));
        e.mask = 0;
        // Short gaps, and seconds in which nothing is known, do not end it.
        watch.net(&shared, &[e, quiet], 1003);
        watch.net(&shared, &[], 1004);
        assert_eq!(net(5), Some(i64::MAX));
        watch.net(&shared, &[], 1005);
        assert_eq!(lock(&shared.activity)[&5], [1000, 2, 3, 4]);
    }

    #[test]
    #[ignore = "speed"]
    fn speed_watch_tick() {
        let shared = Shared::new(None);
        let (tx, rx) = channel();
        shared.control.set(tx).unwrap();
        // 400 processes of 120 apps, a third of them with network use.
        let procs: Vec<_> = (0..400).map(|i| proc(i * 4 + 4, 8)).collect();
        let apps: HashMap<_, _> = procs
            .iter()
            .enumerate()
            .map(|(i, p)| (p.key, i as u32 % 120))
            .collect();
        let cur: Vec<_> = (0..120)
            .map(|id| Entry {
                id,
                mask: u32::from(id % 3 == 0) << A_NET_RX,
                ..Entry::default()
            })
            .collect();
        let mut watch = Watch::default();
        let mut run = |what: &str| {
            watch.tick(&shared, &procs, &apps, &cur, &[]);
            let mut us: Vec<f64> = (0..1000)
                .map(|_| {
                    let t = Instant::now();
                    watch.tick(&shared, &procs, &apps, &cur, &[]);
                    t.elapsed().as_secs_f64() * 1e6
                })
                .collect();
            us.sort_by(f64::total_cmp);
            println!("{what}: median {:.1} us, 99% {:.1} us", us[500], us[990]);
            assert!(us[500] < 20.0);
        };
        run("no rules");
        for app in 0..10 {
            rule_for(&shared, app, Some(Prio::Normal));
        }
        run("10 priority rules, 34 processes");
        for app in 0..120 {
            rule_for(&shared, app, Some(Prio::Normal));
        }
        run("a rule for every process");
        for app in 0..120 {
            rule_for(&shared, app, Some(Prio::High));
        }
        run("every process with the wrong priority");
        lock(&shared.rules).apps.clear();
        for app in 0..20 {
            let state = State {
                auto: auto::Auto::unpack(4 | 2 << 4 | 1 << 8 | 1 << 20),
                ..State::default()
            };
            lock(&shared.rules).apps.insert(app, state);
        }
        shared.rules_gen.fetch_add(1, Release);
        run("20 automatic rules");
        drop(rx);
        for app in 0..120 {
            rule_for(&shared, app, Some(Prio::Normal));
        }
        watch.tick(&shared, &procs, &apps, &cur, &[]);
        let started: Vec<_> = apps.iter().take(20).map(|(k, a)| (*k, *a)).collect();
        let t = Instant::now();
        watch.tick(&shared, &procs, &apps, &cur, &started);
        println!(
            "20 starts at once: {:.1} us",
            t.elapsed().as_secs_f64() * 1e6
        );
    }

    /// The first tick reports every process of the PC. They are only asked about.
    #[test]
    #[ignore = "speed"]
    fn speed_first_start() {
        let mut w = worker(&Fake::default());
        let mut snap = Snapshot::default();
        let mut all = Vec::new();
        for p in snap.take().unwrap() {
            // SAFETY: the handle only has the right to ask.
            let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, p.key.pid) };
            let h = h.map(|h| unsafe { windows::core::Owned::new(h) });
            let path = h.ok().and_then(|h| target::test_path(*h));
            let path = path.unwrap_or_else(|| p.image.clone());
            all.push((p.key, see(&w.shared, &path, &[p.key])));
        }
        let t = Instant::now();
        w.started(&all);
        println!(
            "{} processes: {:.1} ms",
            all.len(),
            t.elapsed().as_secs_f64() * 1e3
        );
        println!("guarded by a look at them: {}", w.guards.len());
    }

    /// Opens processes of Windows only to ask about them. Acting is not possible: `Target::act`.
    #[test]
    #[ignore = "needs admin"]
    fn admin_every_critical_process_is_guarded() {
        // Fails without administrator rights.
        if crate::single::enable_debug_privilege().is_err() {
            return println!("skipped: no administrator rights");
        }
        let mut snap = Snapshot::default();
        let (mut critical, mut security, mut nameless, mut closed) = (0, 0, 0, 0);
        for p in snap.take().unwrap() {
            if p.key.pid == std::process::id() {
                continue;
            }
            // SAFETY: the handle only has the right to ask.
            let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, p.key.pid) };
            if h.as_ref()
                .is_err_and(|e| e.code() == ERROR_INVALID_PARAMETER.to_hresult())
            {
                continue; // it has just ended
            }
            let Ok(h) = h else {
                closed += 1;
                println!("{} {}: cannot be opened", p.key.pid, p.image);
                assert!(!file_like(&p.image), "{}", p.image);
                assert_eq!(guard_of(&app(&p.image), false), Some(Guard::NoPath));
                continue;
            };
            let h = unsafe { windows::core::Owned::new(h) };
            let mut is = windows::core::BOOL::default();
            let known = unsafe { IsProcessCritical(*h, &mut is) }.is_ok();
            // The app as the sampler names it, or by its bare name.
            let meta = app(&target::test_path(*h).unwrap_or_else(|| p.image.clone()));
            let got = Target::open(p.key, &meta, true, PROCESS_QUERY_LIMITED_INFORMATION);
            if known && is.as_bool() {
                critical += 1;
                assert!(matches!(got, Err(No::Guarded(_))), "{}", p.image);
            }
            match got {
                Err(No::Guarded(Guard::Security)) => security += 1,
                Err(No::Guarded(Guard::NoPath)) => {
                    nameless += 1;
                    println!("{} {}: no file", p.key.pid, p.image);
                }
                _ => {}
            }
        }
        println!("critical {critical}, protected {security}, no file {nameless}, closed {closed}");
        assert!(critical >= 3);
    }
}
