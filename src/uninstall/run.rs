//! Runs an uninstaller as the desktop user, and tells when and how it ended.
//!
//! The command of an entry is only ever run by a copy of ours that has no administrator rights, the
//! helper. More rights come from Windows' own question alone, as if that program had asked itself.
//! The helper runs as the user, so any program of the user can tamper with it: its exit code is
//! used for words on the screen and for nothing else.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::core::{w, Owned, HRESULT, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_CANCELLED, FILETIME, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Security::{TOKEN_DUPLICATE, TOKEN_IMPERSONATE, TOKEN_QUERY};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW,
    WaitForSingleObject, INFINITE, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Shell::{
    ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS,
    SHELLEXECUTEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, SW_SHOWNORMAL};

use super::command::Env;
use super::guard::{packages, uninstaller_gone};
use super::{keys, list, remove, App, Hive, How, Origin, What};
use crate::apps;
use crate::lang;
use crate::launch::{self, Found};
use crate::model::ProcKey;
use crate::reg::{self, Root};
use crate::sample::nt::{ProcRaw, Snapshot};
use crate::setup::leftovers;
use crate::single::{is_elevated, lower, process_sid, user_sid};
use crate::system::startup;

/// The user whose desktop this is. We may run as another account.
#[derive(Clone, PartialEq, Debug)]
pub struct Desk {
    pub sid: String,
    /// Processes to borrow the user's rights from, best first.
    pub donors: Vec<u32>,
}

impl Desk {
    /// The user of the shell, and our own if no shell runs.
    pub fn read() -> Result<Desk, String> {
        let mut all: Vec<u32> = launch::shell_pid().into_iter().collect();
        // `sihost` has the rights of the user also when no shell runs.
        let sihost = format!(r"{}\System32\sihost.exe", apps::windows_dir()).to_lowercase();
        let mut snap = Snapshot::default();
        let procs = snap.take().map_err(|e| e.message())?;
        let named = procs
            .iter()
            .filter(|p| p.image.eq_ignore_ascii_case("sihost.exe"));
        let real = named.filter(|p| image(p.key.pid).is_some_and(|i| i.to_lowercase() == sihost));
        all.extend(real.map(|p| p.key.pid));
        let users: Vec<_> = all
            .into_iter()
            .filter(|&pid| same_session(pid))
            .filter_map(|pid| Some((pid, process_sid(*open(pid)?).ok()?)))
            .collect();
        let sid = match users.first() {
            Some((_, sid)) => sid.clone(),
            None => user_sid().map_err(|e| e.message())?,
        };
        let donors = users.into_iter().filter(|(_, s)| *s == sid);
        Ok(Desk {
            donors: donors.map(|(pid, _)| pid).collect(),
            sid,
        })
    }

    /// The token of the user, to ask for the user's folders. `None`: it is ours.
    pub(super) fn token(&self) -> Result<Option<Owned<HANDLE>>, String> {
        if user_sid().is_ok_and(|sid| sid == self.sid) {
            return Ok(None);
        }
        let token = self.donors.iter().find_map(|&pid| {
            let process = open(pid)?;
            let mut token = HANDLE::default();
            let rights = TOKEN_QUERY | TOKEN_IMPERSONATE | TOKEN_DUPLICATE;
            // SAFETY: the handle is closed by `Owned`.
            let token = unsafe {
                OpenProcessToken(*process, rights, &mut token).ok()?;
                Owned::new(token)
            };
            // The ID can be that of another process by now.
            (process_sid(*process).ok()? == self.sid).then_some(token)
        });
        token
            .map(Some)
            .ok_or(t!("The user of this desktop could not be asked").into())
    }
}

fn open(pid: u32) -> Option<Owned<HANDLE>> {
    // SAFETY: the handle is closed by `Owned`.
    unsafe {
        Some(Owned::new(
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?,
        ))
    }
}

fn same_session(pid: u32) -> bool {
    let session = |pid| {
        let mut id = 0;
        // SAFETY: `id` outlives the call.
        unsafe { ProcessIdToSessionId(pid, &mut id) }
            .is_ok()
            .then_some(id)
    };
    session(pid).is_some_and(|s| session(std::process::id()) == Some(s))
}

/// The file of a process, where it is now.
pub(crate) fn image(pid: u32) -> Option<String> {
    let process = open(pid)?;
    let mut buf = [0u16; 2048];
    let mut len = buf.len() as u32;
    let to = PWSTR(buf.as_mut_ptr());
    // SAFETY: `len` is the size of `buf`.
    unsafe { QueryFullProcessImageNameW(*process, PROCESS_NAME_WIN32, to, &mut len) }.ok()?;
    String::from_utf16(&buf[..len as usize]).ok()
}

/// How waiting for an uninstaller ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Ended {
    /// Only for words on the screen: another program of the user could have made it up.
    pub code: Option<u32>,
    /// The user did not want to wait any longer.
    pub stopped: bool,
}

/// What the registry and the disk say afterwards.
#[derive(Clone, PartialEq, Debug)]
pub enum Verdict {
    Gone { restart: bool },
    Still { why: String, cancelled: bool },
}

// ---- The helper ----

const RUN: &str = "--run-uninstaller";
const PACKAGE: &str = "--remove-package";
pub(super) const RECYCLE: &str = "--recycle";
pub(super) const FORGET: &str = "--forget";

/// Exit codes of the helper itself, which no uninstaller has: this and the error of Windows.
const NOT_STARTED: u32 = 0x2000_0000;

pub(crate) fn is_job(kind: &str) -> bool {
    [RUN, PACKAGE, RECYCLE, FORGET].contains(&kind)
}

/// In the helper: does one thing with the rights it was started with, and returns the exit code.
pub(crate) fn job(kind: &str, first: Option<OsString>, second: Option<OsString>) -> i32 {
    job_with(kind, first, second, &|run| {
        // SAFETY: the texts in `run` live in the caller.
        unsafe { ShellExecuteExW(run) }
    })
}

type Execute<'a> = &'a dyn Fn(&mut SHELLEXECUTEINFOW) -> windows::core::Result<()>;

fn job_with(kind: &str, first: Option<OsString>, second: Option<OsString>, exec: Execute) -> i32 {
    // The one thing that is also done with administrator rights. What the others get was written by
    // others.
    if kind != RECYCLE && is_elevated() {
        return refused();
    }
    let first = first.and_then(|a| a.into_string().ok());
    let text = |hex: Option<OsString>| unhex(&hex?.into_string().ok()?);
    match (kind, first) {
        (RUN, Some(from)) => match text(second) {
            Some(command) => run_uninstaller(&from, &command, exec),
            None => refused(),
        },
        (PACKAGE, Some(name)) => unhex(&name).map_or_else(refused, |n| remove_package(&n)),
        (RECYCLE, Some(path)) => {
            unhex(&path).map_or_else(refused, |p| remove::recycle(Path::new(&p)))
        }
        (FORGET, Some(key)) => {
            let Ok(sid) = user_sid() else {
                return refused();
            };
            let hive = Hive::User(sid);
            let done = match (unhex(&key), second) {
                (Some(key), None) => keys::delete(&hive, &key),
                (Some(key), value) => match text(value) {
                    Some(value) => keys::delete_value(&hive, &key, &value),
                    None => return refused(),
                },
                _ => return refused(),
            };
            i32::from(done.is_err())
        }
        _ => refused(),
    }
}

fn refused() -> i32 {
    (NOT_STARTED | 87) as i32 // ERROR_INVALID_PARAMETER
}

/// Two digits for each byte, so that no rule for quotes matters.
pub(super) fn hex(text: &str) -> String {
    // One digit ahead, so that an empty text is still an argument.
    text.bytes()
        .fold("x".into(), |all, b| format!("{all}{b:02x}"))
}

fn unhex(hex: &str) -> Option<String> {
    let digits = hex.strip_prefix('x')?.as_bytes();
    let pairs = digits.chunks(2).map(|pair| {
        let [a, b] = *pair else { return None };
        let digit = |c: u8| char::from(c).to_digit(16);
        Some((digit(a)? * 16 + digit(b)?) as u8)
    });
    String::from_utf8(pairs.collect::<Option<_>>()?).ok()
}

/// The verb for a command: whether Windows is to ask for administrator rights.
fn verb(from: &str, args: &str) -> PCWSTR {
    // A link with a scheme is for a program that runs already and must not become administrator,
    // such as Steam.
    if from == "m" && !args.contains("://") {
        w!("runas")
    } else {
        PCWSTR::null()
    }
}

const WINGET: &str = r"%LOCALAPPDATA%\Microsoft\WindowsApps\winget.exe";

/// The program of a command, and what follows it. `winget` is only in a folder of the user, where
/// any program could take its place: it is never looked for if it would run as administrator.
fn program<'a>(from: &str, command: &'a str) -> Option<(PathBuf, &'a str)> {
    startup::program(command).or_else(|| {
        let end = command.find(' ').unwrap_or(command.len());
        let (name, args) = command.split_at(end);
        let is = |n: &str| name.eq_ignore_ascii_case(n);
        if from != "u" || !is("winget") && !is("winget.exe") {
            return None;
        }
        // The alias of a Store app, which cannot be opened as a file.
        let file = PathBuf::from(startup::expand(WINGET));
        std::fs::symlink_metadata(&file).ok()?;
        Some((file, args))
    })
}

/// Starts what the entry says and waits for it. `from`: "m" for an entry of the machine.
fn run_uninstaller(from: &str, command: &str, exec: Execute) -> i32 {
    let command = startup::expand(command);
    let Some((file, args)) = program(from, command.trim()) else {
        return (NOT_STARTED | 2) as i32; // ERROR_FILE_NOT_FOUND
    };
    let ends = ["exe", "com", "cmd", "bat"];
    let known = file.extension().and_then(|e| e.to_str());
    if !known.is_some_and(|e| ends.iter().any(|k| k.eq_ignore_ascii_case(e))) {
        return refused();
    }
    let (path, params) = (HSTRING::from(file.as_path()), HSTRING::from(args.trim()));
    // SAFETY: the texts outlive the call; the process handle is closed once.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let mut run = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpVerb: verb(from, args),
            lpFile: PCWSTR(path.as_ptr()),
            lpParameters: PCWSTR(params.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        if let Err(e) = exec(&mut run) {
            return (NOT_STARTED | e.code().0 as u32 & 0xffff) as i32;
        }
        if run.hProcess.is_invalid() {
            return 0; // handed to a program that runs already
        }
        let process = Owned::new(run.hProcess);
        let mut code = 0;
        WaitForSingleObject(*process, INFINITE);
        let _ = GetExitCodeProcess(*process, &mut code);
        code as i32
    }
}

fn remove_package(name: &str) -> i32 {
    let run = || -> windows::core::Result<HRESULT> {
        let done = packages()?.RemovePackageAsync(&HSTRING::from(name))?;
        done.join()?.ExtendedErrorCode()
    };
    run().unwrap_or_else(|e| e.code()).0
}

/// Our own program with a job, as `launch` starts it.
fn helper(job: &[&str]) -> Result<Found, String> {
    let path = std::env::current_exe().map_err(|e| e.to_string())?;
    let path = path.into_os_string().into_string();
    let path = path.map_err(|_| t!("Our own path is not usable"))?;
    let line = format!("\"{path}\" {}", own_args(job).join(" "));
    Ok(Found {
        path,
        line,
        writable: false,
    })
}

/// The arguments for a job. The words of one have no spaces and no quotes.
pub(super) fn own_args(job: &[&str]) -> Vec<String> {
    let own: &[&str] = if cfg!(test) {
        &[
            "--exact",
            "uninstall::run::tests::helper_child",
            "--ignored",
            "--nocapture",
            "--", // what follows is no option of the test program
            "job",
        ]
    } else {
        &[]
    };
    own.iter().chain(job).map(|a| a.to_string()).collect()
}

/// Starts the helper as the desktop user.
pub(super) fn start_helper(desk: &Desk, job: &[&str]) -> Result<(u32, Owned<HANDLE>), String> {
    launch::run_held(&helper(job)?, &desk.donors, &desk.sid)
}

/// When the process was started, as `Snapshot` has it.
fn started(process: &HANDLE) -> Option<i64> {
    let mut times = [FILETIME::default(); 4];
    let [start, end, kernel, user] = &mut times;
    // SAFETY: the times outlive the call.
    unsafe { GetProcessTimes(*process, start, end, kernel, user) }.ok()?;
    Some(i64::from(start.dwHighDateTime) << 32 | i64::from(start.dwLowDateTime))
}

/// The exit code, if the process ended in time.
pub(super) fn wait(process: &HANDLE, at_most: Duration) -> Option<u32> {
    let mut code = 0;
    // SAFETY: the handle is open for as long as this runs.
    unsafe {
        let ms = at_most.as_millis().min(u128::from(INFINITE - 1)) as u32;
        if WaitForSingleObject(*process, ms) != WAIT_OBJECT_0 {
            return None;
        }
        GetExitCodeProcess(*process, &mut code).ok()?;
    }
    Some(code)
}

// ---- Waiting ----

const LOOK: Duration = Duration::from_millis(250);
/// Nothing may run for this long before it counts as the end.
const QUIET: Duration = Duration::from_secs(2);

/// Everything that one process started, and what that started, also after some of them ended.
#[derive(Default)]
struct Tree {
    /// Start time by ID, and when it was first seen to be gone.
    all: HashMap<u32, (i64, Option<i64>)>,
}

impl Tree {
    /// Takes in what is new and returns those that run. `now`: when `procs` was read.
    fn grow(&mut self, procs: &[ProcRaw], now: i64) -> Vec<ProcKey> {
        let runs: HashMap<u32, i64> = procs.iter().map(|p| (p.key.pid, p.key.start)).collect();
        for (pid, (start, gone)) in &mut self.all {
            if gone.is_none() && runs.get(pid) != Some(start) {
                *gone = Some(now);
            }
        }
        // A child can be listed before its parent.
        loop {
            let new = procs.iter().find(|p| {
                let known = self.all.get(&p.key.pid);
                // Its parent was there when it started: not only a process with the same ID.
                let parent = self.all.get(&p.parent);
                known.is_none_or(|(start, _)| *start != p.key.start)
                    && parent.is_some_and(|(start, gone)| {
                        *start <= p.key.start && gone.is_none_or(|gone| p.key.start <= gone)
                    })
            });
            let Some(new) = new else { break };
            self.all.insert(new.key.pid, (new.key.start, None));
        }
        let live = self.all.iter().filter(|(_, (_, gone))| gone.is_none());
        live.map(|(&pid, &(start, _))| ProcKey { pid, start })
            .collect()
    }

    /// Takes in what began since `begun`, has lost its parent and is `near`: many uninstallers go on
    /// as a copy in Temp, and end so fast that nobody saw them.
    fn adopt(&mut self, procs: &[ProcRaw], begun: i64, near: &dyn Fn(u32) -> bool) {
        for p in procs.iter().filter(|p| p.key.start >= begun) {
            let known = self
                .all
                .get(&p.key.pid)
                .is_some_and(|(s, _)| *s == p.key.start);
            // The parent, and not one that got its ID later.
            let parent = |q: &ProcRaw| q.key.pid == p.parent && q.key.start <= p.key.start;
            if !known && !procs.iter().any(parent) && near(p.key.pid) {
                self.all.insert(p.key.pid, (p.key.start, None));
            }
        }
    }
}

/// Whether what still runs is at work for the uninstallation, or something it opened at its end,
/// such as a browser.
fn at_work(file: Option<&str>, folders: &[PathBuf]) -> bool {
    // One that does not say where it is can be at work.
    file.is_none_or(|file| {
        let file = lower(Path::new(file));
        folders.iter().any(|f| file.starts_with(f))
    })
}

/// Runs the uninstaller of `app` and waits until it is through or `stop` is set. An error means that
/// nothing was started.
pub fn uninstall(desk: &Desk, app: &App, stop: &AtomicBool) -> Result<Ended, String> {
    let from = match app.origin {
        Origin::Machine | Origin::Machine32 => "m",
        _ => "u",
    };
    let (pid, helper) = match &app.how {
        How::Command(command) => start_helper(desk, &[RUN, from, &hex(command)])?,
        How::Msi(code) => {
            if !is_guid(code) {
                return Err(t!("Its entry is damaged").into());
            }
            let msi = format!(
                r#""{}\System32\msiexec.exe" /x {code}"#, // lang: no
                apps::windows_dir()
            );
            // Its service asks for rights by itself.
            start_helper(desk, &[RUN, "u", &hex(&msi)])?
        }
        How::Package(name) => start_helper(desk, &[PACKAGE, &hex(name)])?,
        How::Missing => return Err(t!("Its uninstaller is gone").into()),
        How::Refused(why) => return Err(lang::get(why).into()),
    };
    // So that the first window of the uninstaller, or Windows' question, comes to the front.
    // SAFETY: plain call; without it that only blinks in the taskbar.
    let _ = unsafe { AllowSetForegroundWindow(pid) };

    let mut folders = vec![
        lower(&PathBuf::from(apps::windows_dir()).join("Temp")), // lang: no
        lower(&std::env::temp_dir()),
    ];
    folders.extend(temp_of(desk).map(|t| lower(&t)));
    folders.extend(app.folder.as_deref().map(lower));

    let Some(begun) = started(&helper) else {
        // It runs, so this is no error: those mean that nothing was started.
        return Ok(Ended {
            code: None,
            stopped: true,
        });
    };
    let mut snap = Snapshot::default();
    let mut tree = Tree::default();
    tree.all.insert(pid, (begun, None));
    let mut quiet: Option<Instant> = None;
    loop {
        if stop.load(Ordering::Relaxed) {
            let code = wait(&helper, Duration::ZERO);
            return Ok(Ended {
                code,
                stopped: true,
            });
        }
        let ended = wait(&helper, LOOK);
        if ended.is_some() {
            std::thread::sleep(LOOK);
        }
        // Without a list it is not known what runs: look again.
        let live = match snap.take() {
            Ok(_) => {
                let near = |pid| image(pid).is_some_and(|i| at_work(Some(&i), &folders));
                tree.adopt(snap.procs(), begun, &near);
                tree.grow(snap.procs(), snap.time())
            }
            Err(_) => continue,
        };
        let done = ended.is_some() && {
            let works = |p: &ProcKey| at_work(image(p.pid).as_deref(), &folders);
            live.is_empty() || !live.iter().any(works) && !is_listed(desk, app).unwrap_or(true)
        };
        if !done {
            quiet = None;
        } else if quiet.get_or_insert_with(Instant::now).elapsed() >= QUIET {
            return Ok(Ended {
                code: ended,
                stopped: false,
            });
        }
    }
}

/// `{8-4-4-4-12}` and nothing else.
pub(super) fn is_guid(text: &str) -> bool {
    let parts = text.strip_prefix('{').and_then(|t| t.strip_suffix('}'));
    parts.is_some_and(|t| {
        let parts: Vec<_> = t.split('-').collect();
        parts.iter().map(|p| p.len()).eq([8, 4, 4, 4, 12])
            && t.bytes().all(|b| b == b'-' || b.is_ascii_hexdigit())
    })
}

fn temp_of(desk: &Desk) -> Option<PathBuf> {
    let key = format!(r"{}\Volatile Environment", desk.sid);
    let local = reg::text(Root::Users, &key, "LOCALAPPDATA").ok()??;
    Some(Path::new(&local).join("Temp")) // lang: no
}

// ---- The result ----

/// Whether the app is still in the list of installed apps.
fn is_listed(desk: &Desk, app: &App) -> Result<bool, String> {
    if let Some((hive, key)) = app.entry(&desk.sid) {
        let (root, key) = match hive {
            Hive::Machine => (Root::Machine, key),
            Hive::User(sid) => (Root::Users, format!(r"{sid}\{key}")),
        };
        return reg::exists(root, &key).map_err(|e| e.message());
    }
    let How::Package(name) = &app.how else {
        return Err(t!("Its entry is damaged").into());
    };
    let find = || -> windows::core::Result<bool> {
        let all = packages()?.FindPackagesByUserSecurityId(&HSTRING::from(&desk.sid))?;
        for package in all {
            if package
                .Id()?
                .FullName()?
                .to_string_lossy()
                .eq_ignore_ascii_case(name)
            {
                return Ok(true);
            }
        }
        Ok(false)
    };
    find().map_err(|e| e.message())
}

/// What the list of apps has of an app at one time, to tell later whether it was installed again.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Listed {
    /// All of its entry. Empty: it is not in the list.
    pub(super) entry: String,
    /// The uninstaller that the entry names is surely gone.
    pub(super) gone: bool,
}

impl Listed {
    /// Nothing is installed: at most the entry stayed.
    pub fn is_left(&self) -> bool {
        self.entry.is_empty() || self.gone
    }

    /// Nothing was installed between this and `now`. An installation with the very same entry shows
    /// only by an uninstaller that is there again.
    pub fn is_still(&self, now: &Listed) -> bool {
        now.entry.is_empty() || now.entry == self.entry && (now.gone || !self.gone)
    }
}

pub fn listed(desk: &Desk, app: &App) -> Result<Listed, String> {
    let Some((hive, key)) = app.entry(&desk.sid) else {
        let entry = match is_listed(desk, app)? {
            true => app.id.clone(),
            false => String::new(),
        };
        return Ok(Listed { entry, gone: false });
    };
    let entry = keys::part(&What::Key(hive.clone(), key.clone()))?;
    if entry.is_empty() {
        return Ok(Listed::default());
    }
    let (root, key) = match hive {
        Hive::Machine => (Root::Machine, key),
        Hive::User(sid) => (Root::Users, format!(r"{sid}\{key}")),
    };
    let env = env_of(desk, app)?;
    let gone = is_left_over(&list::how_now(root, &key, &env), &env);
    Ok(Listed { entry, gone })
}

/// Whether an entry that is there stands for nothing that is installed.
fn is_left_over(how: &How, env: &Env) -> bool {
    // One that its uninstaller emptied names no app or no uninstaller any more.
    *how == How::Refused(list::NO_COMMAND) || uninstaller_gone(how, env)
}

/// What names in the entry of the app mean.
fn env_of(desk: &Desk, app: &App) -> Result<Env, String> {
    match app.origin {
        Origin::User => Env::user(desk),
        _ => Ok(Env::machine()),
    }
}

/// Whether the app is gone, whatever its uninstaller said.
pub fn verdict(desk: &Desk, app: &App, ended: Ended) -> Result<Verdict, String> {
    let env = env_of(desk, app)?;
    let there = is_listed(desk, app)? && !uninstaller_gone(&app.how, &env);
    let folder = app.folder.as_deref();
    let waits = folder.is_some_and(|f| leftovers::waits(f).unwrap_or(false));
    Ok(judge(&app.name, there, waits, ended))
}

fn judge(name: &str, there: bool, waits: bool, ended: Ended) -> Verdict {
    let code = ended.code.unwrap_or(0);
    if !there {
        return Verdict::Gone {
            restart: waits || matches!(code, 3010 | 1641),
        };
    }
    let started = code & !0xffff != NOT_STARTED;
    let error = if started { code } else { code & 0xffff };
    let cancelled = ended.stopped || matches!(error, 1602) || error == ERROR_CANCELLED.0;
    let why = match error {
        _ if ended.stopped => tf!("{app} is still installed.", app = name),
        _ if cancelled => t!("It was cancelled.").into(),
        1618 => t!("Another installation is running. Try again when that is through.").into(),
        1605 | 1612 => t!("Windows Installer cannot find what it needs.").into(),
        _ if !started => tf!("The uninstaller of {app} could not be started.", app = name),
        0 => tf!(
            "{app} is still installed. Its uninstaller ended without a word.",
            app = name
        ),
        3010 | 1641 => tf!(
            "{app} is still installed. Restart the PC and look again.",
            app = name
        ),
        // An error of Windows, which is known by its other form.
        code if code > 0xffff => {
            tf!(
                "{app} is still installed. Its uninstaller ended with code {code}.",
                app = name,
                code = format!("0x{code:08X}")
            )
        }
        code => tf!(
            "{app} is still installed. Its uninstaller ended with code {code}.",
            app = name,
            code = code
        ),
    };
    Verdict::Still { why, cancelled }
}

#[cfg(test)]
mod tests;
