//! Stand-in for Windows Task Manager. S3.
//!
//! Windows starts the program named under `Debugger` in place of Task Manager. Our key is volatile:
//! a restart takes it away, so a PC whose copy of Task Control is gone or broken has its task
//! manager back. It is there only while the installed copy runs, or after that copy crashed.
//! Another program's setting in the same place is never changed.

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::{Error, Owned, Result, PCWSTR};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, E_FAIL};
use windows::Win32::System::Diagnostics::Debug::{
    DebugActiveProcessStop, DebugSetProcessKillOnExit,
};
use windows::Win32::System::Threading::{
    CreateMutexW, OpenMutexW, OpenProcess, DEBUG_ONLY_THIS_PROCESS,
    PROCESS_QUERY_LIMITED_INFORMATION, SYNCHRONIZATION_SYNCHRONIZE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetSystemMetrics, GetWindowThreadProcessId, IsHungAppWindow, IsWindowVisible,
    SM_CLEANBOOT,
};

use super::{image, installed, is_exe, name, plain, start_by_task, tell, EXE, RESTORE, STATE_KEY};
use crate::lang;
use crate::recorder::{Notice, Shared};
use crate::reg::{self, Root::Machine};
use crate::single::{self, wide, SHOW_EVENT};

/// What the settings screen shows for "Replace Task Manager".
#[derive(Clone, PartialEq, Debug)]
pub enum Redirect {
    Off,
    On,
    NotInstalled,
    /// Someone else's setting, or one that could not be read. It is left as it is.
    Other,
}

impl Redirect {
    /// The line beside the switch. The settings screen shows it with every state, so the user has
    /// read the one for `Off` before switching on.
    pub fn note(&self) -> &'static str {
        match self {
            Redirect::Off => {
                t!(
                    "Antivirus programs may report this setting. The shortcut of Task Control works \
                     without it."
                )
            }
            Redirect::On => t!("Task Control opens in place of Task Manager while it runs."),
            Redirect::NotInstalled => t!("Install Task Control to use this."),
            Redirect::Other => {
                t!(
                    "Another program has changed how Task Manager opens. Task Control leaves that as \
                     it is."
                )
            }
        }
    }
}

const PLACE: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options"; // lang: no
/// The file name that Windows looks up. Tests have their own, never the real one.
const TARGET: &str = if cfg!(test) {
    "taskcontrol-test-taskmgr.exe"
} else {
    "taskmgr.exe"
};
const DEBUGGER: &str = "Debugger"; // lang: no
/// In `STATE_KEY`: what the user chose, as the numbers below.
const STORED: &str = "Redirect"; // lang: no
const OFF: u32 = 0;
const ON: u32 = 1;
/// Someone took our key away while we ran. Off, and said once at the next start.
const TAKEN: u32 = 2;
/// Held while the real Task Manager is being opened.
const ORIGINAL: &str = name!(r"Local\TaskControl.Original", "");
/// shortcut: the class of the main window, as in `ui/window.rs`, which has no name for it.
pub(super) const MAIN: &str = "TaskControl.Main";

/// This process made the key, so it takes it away at its end.
static MADE: AtomicBool = AtomicBool::new(false);

fn key() -> String {
    format!(r"{PLACE}\{TARGET}")
}

fn debugger() -> String {
    format!("\"{EXE}\" --taskmgr") // lang: no
}

/// Exactly what we write, in any case. Anything else may be meant by someone.
fn ours(value: &str) -> bool {
    value.eq_ignore_ascii_case(&debugger())
}

fn fail<T>(text: &str) -> Result<T> {
    Err(Error::new(E_FAIL, text))
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Key {
    None,
    /// Nothing in it.
    Empty,
    /// Our value and nothing else.
    Ours,
    /// Our value, and values that someone added.
    Shared,
    Other,
}

fn look() -> Result<Key> {
    let key = key();
    if !reg::exists(Machine, &key)? {
        return Ok(Key::None);
    }
    let values = reg::values(Machine, &key)?;
    let has = |name: &str| values.iter().any(|v| v.eq_ignore_ascii_case(name));
    // With `UseFilter` or keys below, the values count for some paths only: not ours to judge.
    if !reg::subkeys(Machine, &key)?.is_empty() || has("UseFilter") {
        return Ok(Key::Other);
    }
    if values.is_empty() {
        return Ok(Key::Empty);
    }
    if !has(DEBUGGER) || !reg::text(Machine, &key, DEBUGGER)?.is_some_and(|v| ours(&v)) {
        return Ok(Key::Other);
    }
    Ok(if values.len() == 1 {
        Key::Ours
    } else {
        Key::Shared
    })
}

fn on() -> Result<()> {
    const OTHER: &str = n!("Another program has changed how Task Manager opens");
    let key = key();
    match look()? {
        Key::Shared => return Ok(()),
        Key::Other => return fail(lang::get(OTHER)),
        // Made again, so that it is volatile whoever made it.
        // shortcut: what another program writes between the look and this is lost, a moment of
        // microseconds; rename it away first, as `block.rs` does, if that is ever seen.
        Key::Ours | Key::Empty => reg::delete_key(Machine, &key)?,
        Key::None => {}
    }
    if !reg::create(Machine, &key, true)? {
        return fail(lang::get(OTHER)); // made by another program just now
    }
    reg::set_text(Machine, &key, DEBUGGER, &debugger())?;
    // Users must not be able to change what starts in place of Task Manager.
    if look()? != Key::Ours || !reg::is_protected(&key)? {
        let _ = off();
        return fail(t!("Windows did not keep the setting"));
    }
    Ok(())
}

/// Takes away what is ours, and nothing else.
fn off() -> Result<()> {
    let key = key();
    match look()? {
        Key::Ours => reg::delete_key(Machine, &key),
        Key::Shared => reg::delete_value(Machine, &key, DEBUGGER),
        // Also beside a filter or keys of another program: it would point to a removed file.
        Key::Other if reg::text(Machine, &key, DEBUGGER)?.is_some_and(|v| ours(&v)) => {
            reg::delete_value(Machine, &key, DEBUGGER)
        }
        _ => Ok(()),
    }
}

fn stored() -> Result<Option<u32>> {
    reg::number(Machine, STATE_KEY, STORED)
}

fn store(value: u32) -> Result<()> {
    reg::create(Machine, STATE_KEY, false)?;
    reg::set_number(Machine, STATE_KEY, STORED, value)
}

/// Safe mode is for repairs: Windows' own Task Manager opens.
fn safe_mode() -> bool {
    // SAFETY: plain call.
    unsafe { GetSystemMetrics(SM_CLEANBOOT) != 0 }
}

/// As Windows has it now. Before switching on, show `Redirect::note` of this.
pub fn state() -> Redirect {
    match look() {
        Ok(Key::Ours | Key::Shared) => Redirect::On,
        Ok(Key::None | Key::Empty) if installed() => Redirect::Off,
        Ok(Key::None | Key::Empty) => Redirect::NotInstalled,
        Ok(Key::Other) | Err(_) => Redirect::Other,
    }
}

/// Switches on only in the installed copy, which needs administrator rights for it. Switching off
/// works from every copy, and leaves another program's setting alone.
pub fn set(on_now: bool) -> std::result::Result<(), String> {
    if !on_now {
        MADE.store(false, Relaxed);
        return store(OFF).and_then(|()| off()).map_err(plain);
    }
    if !installed() {
        return Err(Redirect::NotInstalled.note().into());
    }
    if let Err(e) = store(ON).and_then(|()| on()) {
        let _ = store(OFF);
        return Err(plain(e));
    }
    MADE.store(true, Relaxed);
    Ok(())
}

/// For a copy that is about to install itself: the installed one then switches this on as it starts,
/// and says so if it cannot. False takes it back.
pub fn after_install(on: bool) -> std::result::Result<(), String> {
    store(if on { ON } else { OFF }).map_err(plain)
}

/// The running copy is ready.
pub fn started(shared: &Arc<Shared>) {
    if !installed() || !single::is_elevated() || safe_mode() {
        return;
    }
    let say = |text: String| {
        shared.notify(Notice::Say {
            title: t!("Task Manager").into(), // lang: max 63
            text,
            warning: true,
        })
    };
    match stored() {
        Ok(Some(ON)) => match on() {
            Ok(()) => MADE.store(true, Relaxed),
            Err(e) => say(format!(
                "{} {}",
                t!("Task Control does not open in place of Task Manager."),
                plain(e)
            )),
        },
        Ok(Some(TAKEN)) => {
            let _ = store(OFF);
            // lang: max 255
            say(t!("Another program switched off \"Replace Task Manager\". \
                 You can switch it on again in Settings.")
            .into());
        }
        _ => {}
    }
}

/// Before every orderly end.
pub fn ended() {
    if !MADE.swap(false, Relaxed) || !matches!(stored(), Ok(Some(ON))) {
        return;
    }
    match look() {
        Ok(Key::Ours | Key::Shared) => drop(off()),
        // Someone took it away or changed the key, and may have meant it: it is not put back.
        Ok(_) => drop(store(TAKEN).and_then(|()| off())),
        Err(_) => {}
    }
}

fn original() -> Option<PathBuf> {
    if cfg!(test) {
        return Some(PathBuf::from(single::DATA_DIR).join(TARGET));
    }
    Some(super::system_dir()?.join("Taskmgr.exe"))
}

/// Opens the Task Manager of Windows, also while we stand in for it: Windows does not look for a
/// stand-in when a program is started to be debugged, and we let go of it at once. Needs no
/// administrator rights.
pub fn open_original() -> Result<()> {
    let file = original().ok_or(E_FAIL)?;
    let mut start = Command::new(&file);
    start.creation_flags(DEBUG_ONLY_THIS_PROCESS.0);
    // Without it, a program that starts under a debugger checks its memory slowly for good.
    start.env("_NO_DEBUG_HEAP", "1");
    if let Some(dir) = file.parent() {
        start.current_dir(dir);
    }
    let end = Instant::now() + Duration::from_secs(3);
    let mut child = loop {
        match start.spawn() {
            // An antivirus program may hold the file for a moment.
            Err(e)
                if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION.0 as i32)
                    && Instant::now() < end =>
            {
                std::thread::sleep(Duration::from_millis(100))
            }
            child => break child?,
        }
    };
    // SAFETY: plain calls, on the thread that started the process, as Windows asks.
    let let_go = unsafe {
        DebugSetProcessKillOnExit(false).and_then(|()| DebugActiveProcessStop(child.id()))
    };
    if let_go.is_err() {
        let _ = child.kill(); // or it would stand still for as long as we live
    }
    let_go
}

/// What `--taskmgr` does, as which Windows starts us in place of Task Manager: shows the running
/// copy, or starts it. If no window of ours answers, the Task Manager of Windows opens, so there is
/// always one. Never becomes the running copy and never reads the rest of its command line.
pub fn answer_redirect() -> i32 {
    let name = wide(ORIGINAL);
    let name = PCWSTR(name.as_ptr());
    // Task Manager may start itself once more as administrator, which lands here again.
    // SAFETY: the name ends with NUL; the handle is closed once.
    let again = match unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, name) } {
        Ok(h) => {
            drop(unsafe { Owned::new(h) });
            true
        }
        Err(e) => e.code() == ERROR_ACCESS_DENIED.to_hresult(),
    };
    if !again && !safe_mode() && in_time(Duration::from_secs(15), shown) {
        return 0;
    }
    // SAFETY: as above. Held until this process ends.
    let _held = unsafe { CreateMutexW(None, false, name).map(|h| Owned::new(h)) };
    match open_original() {
        Ok(()) => {
            std::thread::sleep(Duration::from_secs(15));
            0
        }
        Err(e) => {
            let text = format!(
                "{} {}\n\n{}\n{RESTORE}",
                t!("Windows Task Manager could not be opened."),
                plain(e),
                t!("If it never opens, open this file to get it back:")
            );
            tell(cfg!(test), false, &text);
            1
        }
    }
}

/// What `f` says, or false if it takes longer: Task Scheduler has no time limit of its own.
fn in_time(limit: Duration, f: impl FnOnce() -> bool + Send + 'static) -> bool {
    let (tx, rx) = channel();
    let started = std::thread::Builder::new().spawn(move || {
        let _ = tx.send(f()); // nobody waits any more
    });
    started.is_ok() && rx.recv_timeout(limit).unwrap_or(false)
}

/// A copy runs, or was started through its task, and its window is there and answers.
fn shown() -> bool {
    if !single::signal(SHOW_EVENT) && !start_by_task() {
        return false;
    }
    let end = Instant::now() + Duration::from_secs(4);
    loop {
        let seen = window_answers();
        if seen || Instant::now() >= end {
            return seen;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Any program can make a window of our class, also in front of ours.
fn window_answers() -> bool {
    let class = wide(MAIN);
    let mut last = None;
    // SAFETY: plain calls; `class` ends with NUL.
    unsafe {
        while let Ok(w) = FindWindowExW(None, last, PCWSTR(class.as_ptr()), None) {
            let mut pid = 0;
            GetWindowThreadProcessId(w, Some(&mut pid));
            if IsWindowVisible(w).as_bool() && !IsHungAppWindow(w).as_bool() && runs_exe(pid) {
                return true;
            }
            last = Some(w);
        }
    }
    false
}

/// Whether this process runs from the installed file.
fn runs_exe(pid: u32) -> bool {
    // SAFETY: the handle is closed once.
    let process = unsafe {
        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).map(|h| Owned::new(h))
    };
    process.is_ok_and(|p| image(&p).is_some_and(|i| is_exe(&i)))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use windows::Win32::Foundation::ERROR_CHILD_MUST_BE_VOLATILE;
    use windows::Win32::System::Threading::GetProcessId;

    use super::super::tests::{until, Clean};
    use super::super::{close, copies, put_in, take_out, task, Com};
    use super::*;
    use crate::apps::windows_dir;
    use crate::single::tests::{run_child_unelevated, CHILD_VAR};

    #[test]
    fn only_our_own_value_is_ours() {
        assert!(TARGET != "taskmgr.exe" && ORIGINAL.contains(" Test") && EXE.contains(" Test"));
        let value = debugger();
        assert!(ours(&value) && ours(&value.to_uppercase()) && ours(&value.to_lowercase()));
        for other in [
            "",
            EXE,
            &format!("{EXE} --taskmgr"),
            &format!("\"{EXE}\""),
            &format!("\"{EXE}\" --taskmgr x"),
            &format!(" {value}"),
            r#""C:\Program Files\Other\taskcontrol.exe" --taskmgr"#,
        ] {
            assert!(!ours(other), "{other}");
        }
        assert!(Redirect::Off.note().contains("Antivirus"));
    }

    #[test]
    fn a_check_that_hangs_ends_in_time() {
        let began = Instant::now();
        let hangs = || {
            std::thread::sleep(Duration::from_secs(30));
            true
        };
        assert!(!in_time(Duration::from_millis(50), hangs));
        assert!(began.elapsed() < Duration::from_secs(10));
        let limit = Duration::from_secs(10);
        assert!(in_time(limit, || true) && !in_time(limit, || false));
    }

    #[test]
    fn only_the_installed_file_is_ours() {
        assert!(!runs_exe(std::process::id()) && !runs_exe(0));
    }

    /// Reads only. The test names are in nobody's Windows.
    #[test]
    fn nothing_is_there_without_an_installation() {
        assert_eq!(look().unwrap(), Key::None);
        assert_eq!(state(), Redirect::NotInstalled);
        assert_eq!(set(true), Err(Redirect::NotInstalled.note().into()));
        ended();
        assert_eq!(look().unwrap(), Key::None);
    }

    /// Everything under the test name, as Windows prints it.
    fn dump() -> String {
        let key = format!(r"HKLM\{}", key());
        let out = Command::new("reg").args(["query", &key, "/s"]).output();
        String::from_utf8_lossy(&out.unwrap().stdout).into()
    }

    fn is_volatile() -> bool {
        let below = format!(r"{}\x", key());
        let made = reg::create(Machine, &below, false);
        if made.is_ok() {
            reg::delete_key(Machine, &below).unwrap();
        }
        made.is_err_and(|e| e.code() == ERROR_CHILD_MUST_BE_VOLATILE.to_hresult())
    }

    struct Back;

    impl Drop for Back {
        fn drop(&mut self) {
            let _ = reg::delete_key(Machine, &key());
        }
    }

    /// P1 and P6, with a made-up file name. Never with `taskmgr.exe`.
    #[test]
    #[ignore = "needs admin"]
    fn admin_redirect_round_trip() {
        let Some(_clean) = Clean::start() else { return };
        let (_back, _com, key) = (Back, Com::new(), key());
        let _ = reg::delete_key(Machine, &key);

        // ----- The key -----
        on().unwrap();
        assert_eq!((look().unwrap(), state()), (Key::Ours, Redirect::On));
        assert!(is_volatile() && reg::is_protected(&key).unwrap());
        println!("{}", dump());
        assert_eq!(
            run_child_unelevated("setup::taskmgr::tests::child", "write"),
            0
        );
        on().unwrap(); // again
        assert_eq!(look().unwrap(), Key::Ours);
        // A value that someone adds stays, and only ours goes.
        reg::set_number(Machine, &key, "Other", 1).unwrap();
        assert_eq!((look().unwrap(), state()), (Key::Shared, Redirect::On));
        on().unwrap();
        off().unwrap();
        assert_eq!(reg::values(Machine, &key).unwrap(), ["Other"]);
        assert_eq!(state(), Redirect::Other);
        reg::delete_key(Machine, &key).unwrap();
        // An empty one that stays over a restart is made again as one that does not.
        reg::create(Machine, &key, false).unwrap();
        assert!(look().unwrap() == Key::Empty && !is_volatile());
        on().unwrap();
        assert!(is_volatile());
        set(false).unwrap();
        assert_eq!((look().unwrap(), stored().unwrap()), (Key::None, Some(OFF)));

        let theirs = r"C:\other\tool.exe";
        for what in [
            "a debugger",
            "no debugger",
            "ours with a filter",
            "ours with a key below",
            "another type",
        ] {
            reg::create(Machine, &key, false).unwrap();
            let text = |v: &str| reg::set_text(Machine, &key, DEBUGGER, v).unwrap();
            match what {
                "a debugger" => text(theirs),
                "no debugger" => reg::set_number(Machine, &key, "Other", 1).unwrap(),
                "ours with a filter" => {
                    text(&debugger());
                    reg::set_number(Machine, &key, "UseFilter", 0).unwrap();
                }
                "ours with a key below" => {
                    text(&debugger());
                    reg::create(Machine, &format!(r"{key}\x"), false).unwrap();
                }
                _ => reg::set_number(Machine, &key, DEBUGGER, 1).unwrap(),
            }
            let before = dump();
            let names = || {
                (
                    reg::values(Machine, &key).unwrap(),
                    reg::subkeys(Machine, &key).unwrap(),
                )
            };
            let (mut values, keys) = names();
            let refused = on().unwrap_err();
            println!("{what}: {}", refused.message());
            assert_eq!(state(), Redirect::Other, "{what}");
            let _ = set(false);
            let _ = off();
            if what.starts_with("ours") {
                values.retain(|v| v != DEBUGGER);
            } else {
                assert_eq!(dump(), before, "{what}");
            }
            assert_eq!(names(), (values, keys), "{what}");
            reg::delete_key(Machine, &key).unwrap();
        }

        // ----- With an installed copy that runs -----
        put_in(|_| Ok(())).unwrap();
        until("the copy runs", || !copies().is_empty());
        // SAFETY: the handle is open.
        assert!(runs_exe(unsafe { GetProcessId(*copies()[0].process) }));
        assert_eq!(look().unwrap(), Key::None); // not stored, so not made
        let target = original().unwrap();
        fs::copy(format!(r"{}\System32\hostname.exe", windows_dir()), &target).unwrap();
        // Whether the target itself ran: it prints the name of the PC.
        let start = |c: &mut Command| {
            let t = Instant::now();
            let out = c.output().unwrap();
            (out.status.code(), !out.stdout.is_empty(), t.elapsed())
        };
        let hold = Duration::from_secs(15);
        let (code, ran, took) = start(&mut Command::new(&target));
        assert!(code == Some(0) && ran && took < hold, "off: {took:?}");

        let again = || {
            close(copies()).unwrap();
            task::run().unwrap();
            until("the copy runs again", || !copies().is_empty());
        };
        store(ON).unwrap();
        again();
        // The copy is there before it has made the key.
        until("Task Manager is redirected", || state() == Redirect::On);
        assert!(is_volatile());
        let shown = Path::new(single::DATA_DIR).join("shown");
        let _ = fs::remove_file(&shown);
        // The copy has no window in this test, as if it hung: the target opens all the same,
        // although its name is redirected.
        let (code, ran, took) = start(&mut Command::new(&target));
        println!("redirected: {code:?}, target ran: {ran}, {took:?}");
        assert!(code == Some(0) && ran && took >= hold && shown.exists());
        // By hand, with no copy to show.
        close(copies()).unwrap();
        assert_eq!((look().unwrap(), stored().unwrap()), (Key::None, Some(ON)));
        let (code, ran, took) = start(Command::new(EXE).arg("--taskmgr"));
        println!("no copy: {code:?}, target ran: {ran}, {took:?}");
        assert!(code == Some(0) && ran && took >= hold);
        close(copies()).unwrap();

        // Taken away by someone while the copy runs: off, and not put back.
        again();
        until("it is redirected again", || look() == Ok(Key::Ours));
        // The copy looks at the key once more after making it, and has to see it there.
        std::thread::sleep(Duration::from_secs(1));
        reg::delete_key(Machine, &key).unwrap();
        close(copies()).unwrap();
        assert_eq!(
            (look().unwrap(), stored().unwrap()),
            (Key::None, Some(TAKEN))
        );
        again();
        until("it is said", || stored().unwrap() == Some(OFF));
        assert_eq!(look().unwrap(), Key::None);

        // Another program's setting at the start and at the end.
        close(copies()).unwrap();
        store(ON).unwrap();
        reg::create(Machine, &key, false).unwrap();
        reg::set_text(Machine, &key, DEBUGGER, theirs).unwrap();
        let before = dump();
        again();
        close(copies()).unwrap();
        assert_eq!((dump(), stored().unwrap()), (before, Some(ON)));

        // Switched on by a copy after the uninstallation had switched it off.
        reg::delete_key(Machine, &key).unwrap();
        on().unwrap();
        let out = take_out(false, &|_| Ok(())).unwrap().1;
        assert!(out.removed && out.failed.is_empty(), "{out:?}");
        assert_eq!((look().unwrap(), stored().unwrap()), (Key::None, None));
    }

    /// Not a test of its own: what the test above runs as a normal program.
    #[test]
    #[ignore = "helper run by other tests in a child process"]
    fn child() {
        if std::env::var(CHILD_VAR).as_deref() != Ok("write") {
            return;
        }
        assert!(!single::is_elevated());
        let key = key();
        assert!(reg::set_text(Machine, &key, DEBUGGER, "x.exe").is_err());
        assert!(reg::set_number(Machine, &key, "UseFilter", 1).is_err());
        assert!(reg::create(Machine, &format!(r"{key}\x"), true).is_err());
        assert!(reg::delete_key(Machine, &key).is_err());
        assert!(on().is_err() && off().is_err());
    }
}
