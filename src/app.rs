//! Argument handling and thread start/stop order. T9 (`--headless`, `--dbinfo`, `--data`), T13 (default run).

use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::io::{Cursor, Write as _};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Sender};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

use crate::model::Level;
use crate::recorder::{self, Notice, Shared};
use crate::single::{self, Start, DATA_DIR};
use crate::ui;

/// `crash.log` starts again from empty before it would pass this size.
const CRASH_MAX: u64 = 256 * 1024;

#[derive(PartialEq)]
enum Mode {
    Tray,
    Headless,
    DbInfo,
}

/// Runs the program and returns its exit code.
/// Arguments: none, `--headless`, `--dbinfo`, `--dpi <n>`, `--data <dir>`.
pub fn run() -> i32 {
    let (mut mode, mut data, mut dpi) = (Mode::Tray, None::<PathBuf>, None::<u32>);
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
            _ => false,
        };
        if !known {
            use_console(false);
            eprintln!("usage: taskcontrol [--headless | --dbinfo] [--data <dir>] [--dpi <n>]");
            return 2;
        }
    }
    if mode != Mode::Tray {
        use_console(mode == Mode::Headless);
    }
    let fallback = || PathBuf::from(DATA_DIR);
    if mode == Mode::DbInfo {
        // Read only, and beside a running copy, which holds the lock: so without the guard.
        return dbinfo(&data.unwrap_or_else(fallback));
    }

    // `single::start` alone decides which folder is written to.
    let guard = match single::start(data.as_deref()) {
        Start::Run(guard) => guard,
        Start::Signalled | Start::Relaunched => return 0,
    };
    let dir = guard.data_dir().map(Path::to_path_buf);
    if let Some(dir) = &dir {
        log_crashes(dir);
    }
    // Without it, processes of other users cannot be opened and are named by their image name.
    let _ = single::enable_debug_privilege();
    let shared = Shared::new(dir.clone());
    if dir.is_none() {
        shared.notify(Notice::FolderRefused(data.unwrap_or_else(fallback)));
    }
    if mode == Mode::Headless {
        let threads = recorder::start(shared);
        wait_for_ctrl_c();
        threads.stop();
        return 0;
    }
    // Before anything that asks Windows for a size. Failing leaves a blurry window.
    // SAFETY: plain call.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let threads = recorder::start(shared.clone());
    ui::run_message_loop(shared, &guard, dpi, Box::new(move || threads.stop()))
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
fn log_crashes(dir: &Path) {
    let path = dir.join("crash.log");
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let payload = info.payload();
        let msg = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str));
        let thread = std::thread::current();
        let at = info.location().map_or(("?", 0), |l| (l.file(), l.line()));
        crash_line(&path, thread.name().unwrap_or("?"), msg.unwrap_or("?"), at);
        before(info);
    }));
}

/// One line: Unix time, version, thread, message, place. Built in a fixed buffer, so a panic
/// about memory can still be written; a longer line is cut.
fn crash_line(path: &Path, thread: &str, msg: &str, at: (&str, u32)) {
    let mut buf = [0u8; 512];
    let mut line = Cursor::new(&mut buf[..]);
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let now = now.map_or(0, |d| d.as_secs());
    let version = env!("CARGO_PKG_VERSION");
    let _ = writeln!(
        line,
        "{now} v{version} [{thread}] {msg} at {}:{}",
        at.0, at.1
    );
    let len = line.position() as usize;
    buf[len - 1] = b'\n';
    let full = std::fs::metadata(path).is_ok_and(|m| m.len() + len as u64 > CRASH_MAX);
    let mut options = OpenOptions::new();
    let file = options
        .create(true)
        .write(true)
        .append(!full)
        .truncate(full);
    if let Ok(mut file) = file.open(path) {
        let _ = file.write_all(&buf[..len]);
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
    let _ = writeln!(out, "file {}", path.display());
    let _ = writeln!(out, "size {} bytes", size(path) + size(Path::new(&wal)));
    for level in [Level::S1, Level::M1, Level::M5] {
        let table = level.table();
        let sql = format!("SELECT count(*), min(t), max(t) FROM {table}");
        let (rows, first, last): (i64, Option<i64>, Option<i64>) =
            conn.query_row(&sql, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        let _ = writeln!(out, "{table} rows {rows} first {first:?} last {last:?}");
    }
    let apps: i64 = conn.query_row("SELECT count(*) FROM app", [], |r| r.get(0))?;
    let _ = writeln!(out, "apps {apps}");
    let check: String = conn.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
    let _ = writeln!(out, "quick_check {check}");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recorder::{spawn_writer, test_dir, WriterMsg};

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
