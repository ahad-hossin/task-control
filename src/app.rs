//! Argument handling, thread start/stop order, and the start after a crash.

use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::io::{Cursor, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags};
use windows::core::{Owned, PCWSTR, PWSTR};
use windows::Win32::System::Diagnostics::Debug::{SetUnhandledExceptionFilter, EXCEPTION_POINTERS};
use windows::Win32::System::LibraryLoader::{
    SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::System::Threading::{
    CreateProcessW, GetCurrentProcess, OpenProcess, SetEvent, TerminateProcess,
    WaitForSingleObject, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, PROCESS_SYNCHRONIZE,
    STARTUPINFOW,
};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

use crate::dump;
use crate::etw;
use crate::frames;
use crate::lang;
use crate::model::Level;
use crate::place::{self, Place};
use crate::recorder::{self, lock, Shared};
use crate::setup;
use crate::single::{self, Guard, Start};
use crate::system::locks;
use crate::ui;
use crate::uninstall;
use crate::update::fetch;

/// `crash.log` starts again from empty before it would pass this size.
const CRASH_MAX: u64 = 256 * 1024;

// lang: no
const USAGE: &str =
    "usage: taskcontrol [--headless | --dbinfo] [--data <dir>] [--dpi <n>] [--measure] [--tray]
       taskcontrol --install | --uninstall | --restore [--quiet]
       taskcontrol --uninstall --quiet --all   (deletes the history and all other data too)
       taskcontrol --version
       taskcontrol --mcp       (started by an AI client, which talks to it on stdin and stdout)";

#[derive(PartialEq)]
enum Mode {
    Tray,
    Headless,
    DbInfo,
    Install,
    Uninstall,
    Restore,
}

/// What the running copy works with.
pub(crate) struct Copy {
    pub guard: Guard,
    pub shared: Arc<Shared>,
    headless: bool,
    /// Open the window at once.
    open: bool,
    dpi: Option<u32>,
    /// Write what each thread costs to `measure.log` in the data folder.
    measure: bool,
}

/// Runs the program and returns its exit code.
pub fn run() -> i32 {
    start(record)
}

/// Everything around the running copy, which `main` is: tests put a small one there.
pub(crate) fn start(main: fn(Copy) -> i32) -> i32 {
    trust_only_windows();
    let (mut mode, mut data, mut dpi) = (Mode::Tray, None::<PathBuf>, None::<u32>);
    let (mut measure, mut tray) = (false, false);
    let (mut quiet, mut all, mut open, mut crashed) = (false, false, false, None::<u32>);
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        let known = match arg.to_str() {
            Some("--headless") => {
                mode = Mode::Headless;
                true
            }
            Some("--dbinfo") => {
                mode = Mode::DbInfo;
                true
            }
            Some("--data") => {
                data = args.next().map(PathBuf::from);
                data.is_some()
            }
            Some("--dpi") => {
                dpi = args.next().and_then(|v| v.to_str()?.parse().ok());
                dpi.is_some()
            }
            Some("--install") => {
                mode = Mode::Install;
                true
            }
            Some("--uninstall") => {
                mode = Mode::Uninstall;
                true
            }
            Some("--restore") => {
                mode = Mode::Restore;
                true
            }
            Some("--measure") => {
                measure = true;
                true
            }
            Some("--tray") => {
                tray = true;
                true
            }
            Some("--quiet") => {
                quiet = true;
                true
            }
            Some("--all") => {
                all = true;
                true
            }
            Some(setup::APART) => true,
            // After a hang the user was waiting for the window.
            Some(SHOW) => {
                open = true;
                true
            }
            Some("--after-crash") => {
                crashed = args.next().and_then(|v| v.to_str()?.parse().ok());
                crashed.is_some()
            }
            Some("--version") => {
                use_console(false);
                println!("{}", env!("CARGO_PKG_VERSION"));
                return 0;
            }
            // An AI client starts this without rights: no folder, no guard, no window.
            Some("--mcp") => return crate::ai::mcp::run(),
            // For the user, once: which frames Windows reports of each game. Not in `USAGE`.
            Some(frames::probe::SWITCH) => {
                lang::choose("");
                return frames::probe::run(data.as_deref());
            }
            // Our own copy asks for a file or folder: see `system::locks::pick`.
            Some("--pick") => {
                let folder = args.next().is_some_and(|k| k == "folder");
                let said = args.next().and_then(|l| l.into_string().ok());
                lang::choose(&said.unwrap_or_default());
                return locks::pick_child(folder);
            }
            // Our own copy does something for an uninstallation: see `uninstall::run`.
            Some(kind) if uninstall::run::is_job(kind) => {
                return uninstall::run::job(kind, args.next(), args.next());
            }
            // Our own copy saves a memory dump: see `dump::start_writer`.
            Some(dump::CHILD) => return dump::write_child(),
            // Our own copy asks the network: see `update::fetch`.
            Some(fetch::CHILD) => return fetch::child(args),
            // Ends here: what follows `--taskmgr` comes from any program and is never read.
            Some("--taskmgr") => {
                lang::choose("");
                return setup::taskmgr::answer_redirect();
            }
            _ => false,
        };
        if !known {
            use_console(false);
            eprintln!("{USAGE}");
            return 2;
        }
    }
    let setup = matches!(mode, Mode::Install | Mode::Uninstall | Mode::Restore);
    if (setup && data.is_some()) || (quiet && !setup) {
        use_console(false);
        eprintln!("--data does not go with --install, --uninstall or --restore, and only they take --quiet.\n{USAGE}");
        return 2;
    }
    if all && !(quiet && mode == Mode::Uninstall) {
        use_console(false);
        eprintln!("--all goes only with --uninstall --quiet.\n{USAGE}");
        return 2;
    }
    // Before anything that asks Windows for a size. Failing leaves a blurry window.
    // SAFETY: plain call.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    if mode != Mode::Tray {
        use_console(mode == Mode::Headless);
    }
    // The setting is in the history, which is not open yet, and may never be.
    lang::choose("");
    match mode {
        Mode::Install => return setup::install(quiet),
        Mode::Uninstall => return setup::uninstall(quiet, all),
        Mode::Restore => return setup::restore(quiet),
        _ => {}
    }
    if let Some(pid) = crashed {
        wait_for_end(pid);
        let log = std::fs::read_to_string(place::current().join("crash.log"));
        if !may_start_again(&log.unwrap_or_default(), unix_now()) {
            etw::stop_all(); // nobody else will
            return 1;
        }
    }
    if mode == Mode::DbInfo {
        // Read only, and beside a running copy, which holds the lock: so without the guard.
        return dbinfo(&Place::find(data.as_deref()).dir);
    }

    if std::env::args_os().len() == 1 {
        if setup::start_apart() {
            return 0;
        }
        if let Some(code) = setup::offer_update() {
            return code;
        }
        if setup::first_install() {
            return 0;
        }
    }

    open = opens(open, tray, setup::installed());
    loop {
        let mut place = Place::find(data.as_deref());
        // `single::start` alone decides whether that folder is written to.
        let guard = match single::start(&place.dir, place.may_make()) {
            Start::Run(guard) => guard,
            Start::Signalled | Start::Relaunched => return 0,
        };
        let dir = guard.data_dir().map(Path::to_path_buf);
        if let Some(dir) = &dir {
            log_crashes(dir);
            dump::remove_old_parts(dir);
            // Only from the folder nobody else can write to: the new copy gets our rights.
            if mode == Mode::Tray && data.is_none() && setup::installed() {
                start_again_after_crash();
            }
        }
        let shared = Shared::new(dir);
        if let Some(why) = guard.refused() {
            place.refused(why);
            place::spoil_news();
        }
        lock(&shared.notices).extend(place.notice());
        let _ = shared.place.set(place);
        setup::started(&shared);
        let code = main(Copy {
            guard,
            shared,
            headless: mode == Mode::Headless,
            open: std::mem::take(&mut open),
            dpi,
            measure,
        });
        // The folder is not held any more.
        *lock(&CRASH_LOG) = None;
        if !place::again() {
            return code;
        }
    }
}

/// Whether the window opens at once. Windows starts only the installed copy by itself, at sign-in. Any
/// other was started by hand.
fn opens(asked: bool, tray: bool, installed: bool) -> bool {
    asked || !tray && !installed
}

/// The running copy: records until Exit or the end of the session.
fn record(copy: Copy) -> i32 {
    // Without it, processes of other users cannot be opened and are named by their image name.
    let _ = single::enable_debug_privilege();
    // On a thread of its own, since it reads the history file: with a disk that everybody waits
    // for, the tray icon and the window come first. Usually it is done at once.
    let (tx, started) = channel();
    let shared = copy.shared.clone();
    let start = std::thread::Builder::new().name("start".into());
    let start = start.spawn(move || {
        let threads = recorder::start(shared.clone());
        place::tidy(&shared);
        let _ = tx.send(threads);
    });
    let mut threads = started.recv_timeout(START_WAIT).ok();
    let stop = move || {
        setup::ended();
        dump::cancel();
        place::cancel();
        if threads.is_none() && start.is_ok() {
            threads = started.recv().ok();
        }
        if let Some(threads) = threads {
            threads.stop();
        }
        dump::stop();
        place::stop();
    };
    if let (true, Some(dir)) = (copy.measure, copy.guard.data_dir()) {
        crate::measure::log(copy.shared.clone(), dir.join("measure.log"));
    }
    if copy.headless {
        wait_for_ctrl_c();
        stop();
        return 0;
    }
    if copy.open {
        // SAFETY: the event is open as long as the guard.
        let _ = unsafe { SetEvent(copy.guard.show_event()) };
    }
    ui::run_message_loop(copy.shared, &copy.guard, copy.dpi, Box::new(stop))
}

/// We may run with administrator rights that a normal program of the same user asked for, and that
/// program chose our folder and our environment. So libraries come only from System32, and the
/// variables by which Windows finds its own files are set again.
pub(crate) fn trust_only_windows() {
    // SAFETY: plain call. The libraries the program names itself are covered by link arguments, see
    // `.cargo/config.toml`.
    let _ = unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
    for (name, value) in setup::windows_variables() {
        std::env::set_var(name, value);
    }
}

/// How long the first window waits for the recorder.
const START_WAIT: Duration = Duration::from_secs(1);
const SHOW: &str = "--show";

/// How often the program starts again within `CRASH_SPAN` seconds.
const CRASH_STARTS: usize = 3;
const CRASH_SPAN: i64 = 600;
/// Command line of the copy that follows a crash, ready before anything is broken.
static AGAIN: OnceLock<Vec<u16>> = OnceLock::new();
/// `crash.log` in the data folder, as long as that is held.
static CRASH_LOG: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Windows' scheduled task starts a program again only if it could not be started, not after a
/// crash. So a crashing copy starts its successor, which waits for it to be gone.
fn start_again_after_crash() {
    let line = format!("\"{}\" --after-crash {}", setup::EXE, std::process::id()); // lang: no
    let _ = AGAIN.set(single::wide(line));
    // SAFETY: the filter is a function that lives as long as the program.
    unsafe { SetUnhandledExceptionFilter(Some(on_exception)) };
}

/// Any crash that is not a panic, such as a bad pointer.
unsafe extern "system" fn on_exception(info: *const EXCEPTION_POINTERS) -> i32 {
    // Not waited for: this thread may have it.
    let log = CRASH_LOG.try_lock();
    if let Some(log) = log.as_deref().ok().and_then(Option::as_ref) {
        // SAFETY: Windows passes valid pointers.
        let (code, at) = unsafe {
            let record = &*(*info).ExceptionRecord;
            (record.ExceptionCode.0, record.ExceptionAddress as usize)
        };
        // Told as an offset, since the program lies elsewhere in memory after each restart.
        let base = &raw const IMAGE as usize;
        let mut msg = [0u8; 64];
        let mut text = Cursor::new(&mut msg[..]);
        let _ = write!(text, "exception {code:#x}"); // lang: no
        let len = text.position() as usize;
        let msg = std::str::from_utf8(&msg[..len]).unwrap_or("?");
        crash_line(log, "?", msg, ("offset", at.wrapping_sub(base) as u32));
    }
    drop(log);
    start_again(false);
    etw::stop_all(); // last, since it may need what is broken
    1 // EXCEPTION_EXECUTE_HANDLER: end now, without a window from Windows
}

extern "C" {
    /// Set by the linker: the first byte of the program in memory.
    #[link_name = "__ImageBase"]
    static IMAGE: u8;
}

/// Runs inside a crash, so it allocates nothing. `show`: the new copy opens its window.
fn start_again(show: bool) {
    static ONCE: AtomicBool = AtomicBool::new(false);
    let Some(line) = AGAIN.get() else {
        return;
    };
    let mut buf = [0u16; 128];
    if ONCE.swap(true, Relaxed) || line.len() > buf.len() {
        return;
    }
    buf[..line.len()].copy_from_slice(line);
    let more = line.len() - 1; // over the NUL
    if show && more + SHOW.len() + 2 <= buf.len() {
        let text = " ".bytes().chain(SHOW.bytes()).map(u16::from);
        buf[more..].iter_mut().zip(text).for_each(|(to, c)| *to = c);
    }
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut made = PROCESS_INFORMATION::default();
    // SAFETY: the command line ends with NUL and starts with a quoted full path. The handles of
    // the new process are left to the end of this one.
    let _ = unsafe {
        CreateProcessW(
            PCWSTR::null(),
            Some(PWSTR(buf.as_mut_ptr())),
            None,
            None,
            false,
            PROCESS_CREATION_FLAGS(0),
            None,
            PCWSTR::null(),
            &startup,
            &mut made,
        )
    };
}

/// An allocation has failed for good, and the caller ends the program. Only the log line may need
/// memory, so it comes last; a second failure in it goes past here.
pub(crate) fn out_of_memory(size: usize) {
    static ONCE: AtomicBool = AtomicBool::new(false);
    if ONCE.swap(true, Relaxed) {
        return;
    }
    start_again(false);
    let at = ("bytes", size.min(u32::MAX as usize) as u32);
    with_log(|log| crash_line(log, "?", "out of memory", at)); // lang: no
    etw::stop_all();
}

/// Not waited for: who asks may have it.
fn with_log(write: impl FnOnce(&Path)) {
    let log = CRASH_LOG.try_lock();
    if let Some(log) = log.as_deref().ok().and_then(Option::as_ref) {
        write(log);
    }
}

/// The window thread hangs, as `what` says. Not counted as a crash: the line begins with a word.
pub(crate) fn log_hang(what: &str) {
    let version = env!("CARGO_PKG_VERSION");
    let line = format!("hang {} v{version} {what}\n", unix_now()); // lang: no
    with_log(|log| append(log, line.as_bytes()));
}

/// The window thread hangs for good. An installed copy starts again, with its window, as after a
/// crash and no more often than that. Every other copy goes on recording.
pub(crate) fn leave_hang() {
    if AGAIN.get().is_none() {
        return;
    }
    with_log(|log| crash_line(log, "ui", "the window did not answer", ("?", 0))); // lang: no
    start_again(true);
    // SAFETY: plain call. Not `exit`, which waits for libraries that the thread may be stuck in.
    let _ = unsafe { TerminateProcess(GetCurrentProcess(), 1) };
}

/// Ends the program once `run` has returned, when everything is saved and closed.
///
/// Not `exit`, which lets every library clean up first. After the window had been open, Windows' own
/// `CoreUIComponents.dll` failed at that each time, and Windows recorded a crash of Task Control.
pub fn leave(code: i32) -> ! {
    let _ = std::io::stdout().flush();
    // SAFETY: plain call. It does not return.
    let _ = unsafe { TerminateProcess(GetCurrentProcess(), code as u32) };
    std::process::exit(code)
}

fn wait_for_end(pid: u32) {
    // SAFETY: plain calls on a handle that is closed once. A process that is gone has none.
    unsafe {
        if let Ok(process) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            WaitForSingleObject(*Owned::new(process), 60_000);
        }
    }
}

/// `log` is `crash.log`. Without a line for this crash nothing counts them, so there is no start.
fn may_start_again(log: &str, now: i64) -> bool {
    let times = log
        .lines()
        .filter_map(|l| l.split(' ').next()?.parse().ok());
    let recent = times.filter(|&t: &i64| t >= now - CRASH_SPAN).count();
    (1..=CRASH_STARTS).contains(&recent)
}

fn unix_now() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |d| d.as_secs() as i64)
}

static CTRL: OnceLock<Sender<()>> = OnceLock::new();

// The crate's console functions sit behind a feature that is not enabled, for these few calls.
#[link(name = "kernel32")]
extern "system" {
    fn SetConsoleCtrlHandler(
        handler: Option<unsafe extern "system" fn(u32) -> i32>,
        add: i32,
    ) -> i32;
    fn AttachConsole(pid: u32) -> i32;
    fn AllocConsole() -> i32;
    fn GetStdHandle(which: u32) -> isize;
    fn SetStdHandle(which: u32, handle: isize) -> i32;
    fn GetFileType(handle: isize) -> u32;
}

/// The program is built without a console, or one would open with every start from Explorer. So
/// what prints, or waits for Ctrl+C, joins the terminal it was started from. With `or_new` it gets
/// a console of its own if there is none, as after the admin prompt, so that Ctrl+C is possible.
/// The tray never does this: it would end when the terminal is closed.
fn use_console(or_new: bool) {
    const PARENT: u32 = u32::MAX;
    const OUT_AND_ERR: [u32; 2] = [-11i32 as u32, -12i32 as u32];
    // SAFETY: plain calls; a handle that is not valid only makes them fail.
    unsafe {
        let before = OUT_AND_ERR.map(|which| GetStdHandle(which));
        if AttachConsole(PARENT) == 0 && or_new {
            AllocConsole();
        }
        // Joining a console replaces the output handles, also those of `> file` and of a pipe.
        for (which, handle) in OUT_AND_ERR.into_iter().zip(before) {
            if matches!(GetFileType(handle), 1 | 3) {
                SetStdHandle(which, handle); // 1: a file, 3: a pipe
            }
        }
    }
}

unsafe extern "system" fn on_ctrl(kind: u32) -> i32 {
    if let Some(tx) = CTRL.get() {
        let _ = tx.send(());
    }
    // Ctrl+C (0) and Ctrl+Break (1) leave the process alone. After a close, logoff or shutdown
    // Windows ends it as soon as this returns, so the stop order gets its time first.
    if kind > 1 {
        std::thread::sleep(Duration::from_secs(4));
    }
    1
}

fn wait_for_ctrl_c() {
    let (tx, rx) = channel();
    let _ = CTRL.set(tx);
    // SAFETY: the handler is a function that lives as long as the program.
    unsafe { SetConsoleCtrlHandler(Some(on_ctrl), 1) };
    let _ = rx.recv();
}

/// Appends each panic to `crash.log` in `dir`, which must be the checked data folder: this
/// process is elevated and writes nowhere else. Nothing is sent anywhere. The hook runs before
/// the abort that a panic ends in, in a release build.
pub(crate) fn log_crashes(dir: &Path) {
    static ONCE: Once = Once::new();
    *lock(&CRASH_LOG) = Some(dir.join("crash.log"));
    ONCE.call_once(hook_panics);
}

fn hook_panics() {
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let payload = info.payload();
        let msg = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str));
        let thread = std::thread::current();
        let at = info.location().map_or(("?", 0), |l| (l.file(), l.line()));
        let log = CRASH_LOG.try_lock();
        if let Some(path) = log.as_deref().ok().and_then(Option::as_ref) {
            crash_line(path, thread.name().unwrap_or("?"), msg.unwrap_or("?"), at);
        }
        drop(log);
        before(info);
        // Otherwise a panic ends its thread, not the program.
        if cfg!(panic = "abort") {
            start_again(false);
            etw::stop_all(); // the next copy does the same, if there is one
        }
    }));
}

/// One line: Unix time, version, thread, message, place. Built in a fixed buffer, so a panic
/// about memory can still be written; a longer line is cut.
fn crash_line(path: &Path, thread: &str, msg: &str, at: (&str, u32)) {
    let mut buf = [0u8; 512];
    let mut line = Cursor::new(&mut buf[..]);
    let now = unix_now();
    let version = env!("CARGO_PKG_VERSION");
    let _ = writeln!(
        line,
        "{now} v{version} [{thread}] {msg} at {}:{}", // lang: no
        at.0, at.1
    );
    let len = line.position() as usize;
    buf[len - 1] = b'\n';
    append(path, &buf[..len]);
}

fn append(path: &Path, line: &[u8]) {
    let full = std::fs::metadata(path).is_ok_and(|m| m.len() + line.len() as u64 > CRASH_MAX);
    let mut options = OpenOptions::new();
    let file = options
        .create(true)
        .write(true)
        .append(!full)
        .truncate(full);
    if let Ok(mut file) = file.open(path) {
        let _ = file.write_all(line);
    }
}

fn dbinfo(dir: &Path) -> i32 {
    let path = dir.join("history.db");
    match info(&path) {
        Ok(text) => {
            print!("{text}");
            0
        }
        Err(e) => {
            eprintln!("{}: {e}", path.display());
            1
        }
    }
}

/// Size, rows and time span per level, app count and `quick_check` of the history file.
///
/// The connection is read-only: nothing is created, no setting of the file is changed, the log
/// is not copied into it and its clean mark stays as it is. Works while a copy is recording.
pub(crate) fn info(path: &Path) -> rusqlite::Result<String> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.busy_timeout(Duration::from_secs(2))?;
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    let size = |p: &Path| std::fs::metadata(p).map_or(0, |m| m.len());
    let mut out = String::new();
    let _ = writeln!(out, "file {}", path.display()); // lang: no
    let _ = writeln!(out, "size {} bytes", size(path) + size(Path::new(&wal))); // lang: no
    for level in [Level::S1, Level::M1, Level::M5] {
        let table = level.table();
        let sql = format!("SELECT count(*), min(t), max(t) FROM {table}");
        let (rows, first, last): (i64, Option<i64>, Option<i64>) =
            conn.query_row(&sql, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        let _ = write!(out, "{table} rows {rows}"); // lang: no
        let _ = writeln!(out, " first {first:?} last {last:?}"); // lang: no
    }
    let apps: i64 = conn.query_row("SELECT count(*) FROM app", [], |r| r.get(0))?;
    let _ = writeln!(out, "apps {apps}"); // lang: no
    let check: String = conn.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
    let _ = writeln!(out, "quick_check {check}"); // lang: no
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recorder::{spawn_writer, test_dir, WriterMsg};
    use std::ffi::c_void;

    /// A library that fails while the program ends, as one of Windows did, is not asked any more.
    #[test]
    fn the_end_leaves_libraries_alone_and_keeps_the_code() {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "app::tests::child_leaves", "--ignored"])
            .arg("--nocapture")
            .output()
            .unwrap();
        let out = String::from_utf8_lossy(&child.stdout);
        assert_eq!(child.status.code(), Some(7), "{out}");
        assert!(out.ends_with("the last words"), "{out}");
    }

    #[test]
    #[ignore = "only as the child of the test before"]
    fn child_leaves() {
        windows::core::link!("kernel32.dll" "system" fn FlsAlloc(
            f: unsafe extern "system" fn(*const c_void)) -> u32);
        windows::core::link!("kernel32.dll" "system" fn FlsSetValue(i: u32, v: *const c_void) -> i32);
        /// Windows calls it at the same moment as the libraries.
        unsafe extern "system" fn fails(_: *const c_void) {
            let _ = unsafe { TerminateProcess(GetCurrentProcess(), 3) };
        }
        // SAFETY: the function lives as long as the program, and the value is only compared with 0.
        let set = unsafe { FlsSetValue(FlsAlloc(fails), std::ptr::dangling()) };
        assert_ne!(set, 0);
        print!("the last words");
        leave(7);
    }

    #[test]
    fn dbinfo_reads_beside_a_running_copy_and_changes_nothing() {
        let dir = test_dir("dbinfo");
        let shared = Shared::new(Some(dir.clone()));
        let (tx, thread) = spawn_writer(shared);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let t0 = now.as_secs() as i64 - 30;
        for t in t0..t0 + 3 {
            let row = crate::model::Row {
                t,
                ..Default::default()
            };
            tx.send(WriterMsg::Row(row)).unwrap();
        }
        tx.send(WriterMsg::Flush).unwrap();
        let path = dir.join("history.db");
        // While the writer has the file open: the rows show up once the flush is through.
        let begun = std::time::Instant::now();
        let text = loop {
            match info(&path) {
                Ok(text) if text.contains(&format!("s1 rows 3 first Some({t0})")) => break text,
                other if begun.elapsed() > Duration::from_secs(10) => panic!("{other:?}"),
                _ => std::thread::sleep(Duration::from_millis(50)),
            }
        };
        assert!(text.contains("quick_check ok"), "{text}");

        tx.send(WriterMsg::Stop).unwrap();
        thread.join().unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(info(&path).unwrap().contains("s1 rows 3"));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        // A missing file is an error, not a new file.
        let missing = dir.join("none.db");
        assert!(info(&missing).is_err());
        assert!(!missing.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_start_by_hand_shows_the_window() {
        assert!(opens(false, false, false));
        assert!(!opens(false, false, true), "at sign-in");
        assert!(!opens(false, true, false));
        assert!(opens(true, false, true), "after a hang");
    }

    #[test]
    fn starts_again_at_most_three_times_in_ten_minutes() {
        let log = |times: &[i64]| -> String {
            let line = |t| format!("{t} v0.1.0 [ui] index out of bounds at src/x.rs:7\n");
            times.iter().map(line).collect()
        };
        let now = 1_800_000_000;
        assert!(!may_start_again("", now));
        assert!(!may_start_again(&log(&[now - 601]), now));
        assert!(may_start_again(&log(&[now - 5000, now - 601, now]), now));
        assert!(may_start_again(&log(&[now - 590, now - 300, now]), now));
        assert!(!may_start_again(
            &log(&[now - 590, now - 300, now - 9, now]),
            now
        ));
        assert!(!may_start_again("no time in here\n", now));
        let hang = format!("hang {now} v0.1.0 no answer for 3 s: win32u.dll+1534\n");
        assert!(!may_start_again(&hang.repeat(9), now));
        assert!(may_start_again(&(hang + &log(&[now])), now));
    }

    #[test]
    fn crash_log_gets_one_line_per_panic_and_stays_small() {
        let dir = test_dir("crash");
        let path = dir.join("crash.log");
        crash_line(&path, "sampler", "index out of bounds", ("src/x.rs", 7));
        crash_line(&path, "writer", &"long ".repeat(300), ("src/y.rs", 9));
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert!(lines[0].ends_with("[sampler] index out of bounds at src/x.rs:7"));
        assert!(lines[0].contains(concat!(" v", env!("CARGO_PKG_VERSION"), " ")));
        assert_eq!(lines[1].len(), 511);

        std::fs::write(&path, vec![b'x'; CRASH_MAX as usize - 10]).unwrap();
        crash_line(&path, "ui", "again", ("src/z.rs", 1));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.len() < 100 && text.contains("[ui] again"),
            "{}",
            text.len()
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
