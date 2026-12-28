//! Tests whose names start with `admin_` install a test copy under its own names, in CI only. The
//! copy is this test program: under the name of the real one it plays its part, see `play`.

use std::io::Read;

use windows::core::w;
use windows::Win32::Foundation::{E_ACCESSDENIED, LRESULT};
use windows::Win32::System::Diagnostics::Debug::{SetErrorMode, SEM_FAILCRITICALERRORS};
use windows::Win32::System::Threading::GetProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, MsgWaitForMultipleObjectsEx, PeekMessageW,
    PostQuitMessage, RegisterClassW, MSG, MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT, WM_APP,
    WM_QUIT, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};

use super::*;
use crate::app;
use crate::single::tests::{run_child_unelevated, CHILD_VAR};
use crate::single::DATA_DIR;

// ----- The part of the real program -----

/// Runs before `main` and its test runner. `std` works by then: the C runtime is set up.
#[used]
#[link_section = ".CRT$XCU"]
static PLAY: extern "C" fn() = {
    extern "C" fn play() {
        let exe = std::env::current_exe().unwrap_or_default();
        let name = exe.file_name().unwrap_or_default().to_string_lossy();
        let ours = [
            "taskcontrol.exe",
            "taskcontrol.new.exe",
            "taskcontrol.update.exe",
        ];
        if ours.contains(&&*name) {
            std::process::exit(app::start(running_copy));
        }
    }
    play
};

/// Shows no window: writes its process ID into the file `shown` instead. The file `hang` makes it
/// ignore `WM_CLOSE`, and `WM_APP` makes it crash.
///
/// These files are only for a new version, not for the one of `install_old`: `mute`, it never says
/// that it works; `opening`, it goes on opening the history; `off`, it says that the history is off;
/// `crash`, it ends when it shall show its window, and `leave`, it ends then as the user would have it
/// end; `upgrade`, it opens the history, which changes an old one.
fn running_copy(copy: app::Copy) -> i32 {
    unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if m != WM_CLOSE {
            return unsafe { DefWindowProcW(h, m, w, l) };
        }
        if !data("hang").exists() {
            unsafe { PostQuitMessage(0) };
        }
        LRESULT(0)
    }
    let new = !fs::read(std::env::current_exe().unwrap())
        .unwrap()
        .ends_with(b"old");
    let told = |name: &str| new && data(name).exists();
    let dir = copy.shared.data_dir.as_deref();
    let dir = dir.filter(|_| told("upgrade"));
    let mut history = dir.and_then(|dir| db::open(dir).unwrap().0);
    let class = wide(CLASS);
    let class = PCWSTR(class.as_ptr());
    unsafe {
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            lpszClassName: class,
            ..Default::default()
        });
        let style = WS_EX_TOOLWINDOW;
        CreateWindowExW(
            style,
            class,
            w!(""),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        if !told("mute") {
            alive((!told("opening")).then(|| !told("off")));
        }
        loop {
            let show = [copy.guard.show_event()];
            let flags = MWMO_INPUTAVAILABLE;
            if MsgWaitForMultipleObjectsEx(Some(&show), INFINITE, QS_ALLINPUT, flags)
                == WAIT_OBJECT_0
            {
                if told("crash") {
                    return 1;
                }
                if told("leave") {
                    ended();
                    return 0;
                }
                fs::write(data("shown"), std::process::id().to_string()).unwrap();
            }
            let mut msg = MSG::default();
            if PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                match msg.message {
                    WM_APP => std::ptr::without_provenance_mut::<u64>(8).write_volatile(1),
                    WM_QUIT => {
                        if let Some(history) = history.take() {
                            history.close_clean();
                        }
                        ended();
                        return 0;
                    }
                    _ => {
                        DispatchMessageW(&msg);
                    }
                }
            }
        }
    }
}

fn data(name: &str) -> PathBuf {
    Path::new(DATA_DIR).join(name)
}

// ----- Without administrator rights -----

/// Deletes what a test has made. A virus scanner may still read a program that has just ended.
fn clear(dir: &Path) {
    let since = Instant::now();
    while let Err(why) = fs::remove_dir_all(dir) {
        assert!(since.elapsed() < Duration::from_secs(10), "{why}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A new folder in the temp folder, with this program in it as `name`.
fn temp_copy(test: &str, name: &str) -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("taskcontrol-{test}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir).unwrap();
    let exe = dir.join(name);
    fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
    (dir, exe)
}

/// The test `child` below, in the program `exe`.
fn child_in(exe: &Path, job: &str) -> Command {
    let mut c = Command::new(exe);
    c.args(["--exact", "setup::tests::child", "--ignored", "--nocapture"]);
    c.env(CHILD_VAR, job).creation_flags(CREATE_NO_WINDOW.0);
    c
}

#[test]
fn names_are_the_test_ones() {
    for name in [
        DIR,
        EXE,
        NEW,
        OLD,
        UPDATE,
        RESTORE,
        STATE_KEY,
        LINK,
        ENTRY,
        CLASS,
        MUTEX,
        SHOW_EVENT,
        DATA_DIR,
        task::NAME,
    ] {
        assert!(name.contains(" Test"), "{name}");
    }
    assert!([EXE, NEW, OLD, UPDATE, RESTORE]
        .iter()
        .all(|f| f.starts_with(DIR)));
}

#[test]
fn versions_compare_by_number() {
    assert!(newer("0.10.0", "0.9.9") && newer("1.0", "0.9.9") && newer("0.1.1", "0.1"));
    assert!(!newer("0.1.0", "0.1.0") && !newer("0.1.0", "0.2.0") && !newer("junk", "0.1.0"));
}

#[test]
fn a_start_counts_once_the_copy_says_so() {
    let (long, short) = (Duration::from_secs(60), Duration::from_millis(500));
    let wait = |said, runs, limit, alone| wait_alive(|| said, || runs, [limit, long], alone);
    assert_eq!(wait(Some(OPEN), true, long, long), Ok(OPEN));
    // It has said so, and is replaced or closed already.
    assert_eq!(wait(Some(OFF), false, long, long), Ok(OFF));
    // It crashed, or never gets ready.
    for said in [Some(WAITS), Some(77), None] {
        let begun = Instant::now();
        let ended = wait(said, false, long, short).unwrap_err();
        let slow = wait(said, true, short, long).unwrap_err();
        assert!(ended.contains("ended again") && slow.contains("in time"));
        assert!((short * 2..long).contains(&begun.elapsed()));
    }
    // One crash that another copy follows is not the end.
    let begun = Instant::now();
    let said = || (begun.elapsed() > short * 4).then_some(OPEN);
    let runs = || (begun.elapsed().as_millis() / 400).is_multiple_of(2);
    assert_eq!(wait_alive(said, runs, [long; 2], short * 2), Ok(OPEN));
    // Nobody waits, and this is not the installed copy.
    alive(Some(true));
    assert_eq!(reg::number(Root::Machine, STATE_KEY, ALIVE), Ok(None));
}

/// A large history takes longer than anything else, and the user may close the copy meanwhile.
#[test]
fn a_copy_that_opens_the_history_gets_its_time() {
    let (long, short) = (Duration::from_secs(60), Duration::from_millis(500));
    for end in [OPEN, OFF, LEFT] {
        let begun = Instant::now();
        let said = || {
            Some(if begun.elapsed() < short * 3 {
                OPENING
            } else {
                end
            })
        };
        let runs = || end != LEFT || said() == Some(OPENING);
        assert_eq!(wait_alive(said, runs, [short, long], long), Ok(end));
    }
    // Windows does not say it for a while, when only the longer limit is not over yet.
    let begun = Instant::now();
    let said = || match begun.elapsed() {
        t if t < short => Some(OPENING),
        t if t < short * 3 => None,
        _ => Some(OPEN),
    };
    assert_eq!(wait_alive(said, || true, [short, long], long), Ok(OPEN));
    // It hangs for good, or has crashed.
    let wait = |runs, limit, alone| wait_alive(|| Some(OPENING), || runs, [short, limit], alone);
    assert!(wait(true, short, long).unwrap_err().contains("history"));
    assert!(wait(false, long, short).unwrap_err().contains("ended"));
}

/// While the PC sleeps the clock goes on, but no round does.
#[test]
fn sleep_does_not_count_as_waiting() {
    let rounds = Cell::new(0);
    let said = || {
        // Each round seems to take longer than the limit.
        std::thread::sleep(Duration::from_millis(300));
        rounds.set(rounds.get() + 1);
        (rounds.get() > 3).then_some(OPEN)
    };
    let limit = Duration::from_millis(700);
    assert_eq!(wait_alive(said, || true, [limit; 2], limit), Ok(OPEN));
}

/// Only then is there no history that could go back.
#[test]
fn a_data_folder_is_missing_only_if_windows_says_so() {
    let dir = std::env::temp_dir();
    let gone = dir.join("taskcontrol-no-such-folder").join("data");
    assert_eq!(not_used(&gone, Why::Open), Ok(()));
    assert_eq!(not_used(&dir, Why::Rule), Ok(()));
    for why in [Why::Open, Why::Lock, Why::Path] {
        assert!(not_used(&dir, why).is_err(), "{why:?}");
    }
    // What `place` says when the registry cannot be read.
    assert!(not_used(Path::new("? (why)"), Why::Path).is_err());
}

#[test]
fn undo_runs_backwards_and_past_a_failure() {
    let seen = Rc::new(RefCell::new(String::new()));
    let mut undo = Undo::default();
    for c in ['a', 'b', 'c'] {
        let seen = seen.clone();
        undo.add(move || {
            seen.borrow_mut().push(c);
            if c == 'b' {
                return Err("b is left".into());
            }
            Ok(())
        });
    }
    assert_eq!(undo.run(), ["b is left"]);
    assert_eq!(*seen.borrow(), "cba");
}

/// The new version is still in use, or a virus scanner holds it.
#[test]
fn the_old_version_stays_if_it_cannot_come_back() {
    let (dir, exe) = temp_copy("way-back", "taskcontrol.exe");
    let old = dir.join("taskcontrol.old.exe");
    let name = |p: &Path| -> &'static str { p.display().to_string().leak() };
    for held in [true, false] {
        fs::write(&old, "old").unwrap();
        fs::write(&exe, "new").unwrap();
        let mut undo = Undo::default();
        let (e, g) = old_version(name(&old), name(&exe));
        undo.add(e);
        undo.add(g);
        let hold = OpenOptions::new().read(true).share_mode(3).open(&exe);
        let hold = hold.ok().filter(|_| held);
        let left = undo.run();
        drop(hold);
        assert_eq!(old.exists(), held);
        if held {
            assert!(left.len() == 1 && left[0].contains(name(&old)), "{left:?}");
            assert_eq!(fs::read(&old).unwrap(), b"old");
        } else {
            assert!(left.is_empty() && fs::read(&exe).unwrap() == b"old");
        }
    }
    // Before g there is nothing to put back.
    fs::write(&old, "old").unwrap();
    assert_eq!(old_version(name(&old), name(&exe)).0(), Ok(()));
    assert!(!old.exists());
    clear(&dir);
}

/// The table of S11, row by row.
#[test]
fn uninstall_goes_on_or_stops_as_planned() {
    use Step::*;
    let run = |everything: bool, bad: &[Step]| {
        let mut seen = Vec::new();
        let out = run_steps(everything, &mut |step| {
            seen.push(step);
            if bad.contains(&step) {
                return Err(format!("{step:?} failed"));
            }
            Ok((step == Driver).then(|| "note".to_string()))
        });
        let names: Vec<_> = bad.iter().map(|s| format!("{s:?} failed")).collect();
        (seen, out.removed, out.failed == names, out.notes.len())
    };
    let all = vec![Redirect, Close, Rules, Driver, Entries, History, Program];
    let without = |gone: &[Step]| -> Vec<Step> {
        all.iter().copied().filter(|s| !gone.contains(s)).collect()
    };
    assert_eq!(run(true, &[]), (all.clone(), true, true, 1));
    assert_eq!(run(false, &[]), (without(&[History]), true, true, 1));
    // Nothing else is touched.
    assert_eq!(run(true, &[Redirect]), (vec![Redirect], false, true, 0));
    assert_eq!(run(true, &[Close]), (vec![Redirect, Close], false, true, 0));
    // The rest goes on, and the program stays.
    assert_eq!(run(true, &[Rules]), (without(&[Program]), false, true, 1));
    assert_eq!(run(true, &[Driver]), (without(&[Program]), false, true, 0));
    assert_eq!(run(true, &[Entries]), (without(&[Program]), false, true, 1));
    let three = [Rules, Driver, Entries];
    assert_eq!(run(true, &three), (without(&[Program]), false, true, 0));
    // The history needs no program.
    assert_eq!(run(true, &[History]), (all.clone(), true, true, 1));
    assert_eq!(run(true, &[Program]), (all.clone(), false, true, 1));
}

#[test]
fn uninstall_says_what_is_left() {
    let mut out = Outcome {
        removed: true,
        ..Default::default()
    };
    let text = report(&out, false);
    assert!(text.starts_with("Task Control was removed.") && text.contains(DATA_DIR));
    assert!(text.contains("Startup apps") && !report(&out, true).contains(DATA_DIR));
    out.notes.push("a note".into());
    out.waiting.push("a locked file".into());
    out.failed = vec!["first".into(), "second".into()];
    for removed in [true, false] {
        out.removed = removed;
        let text = report(&out, true);
        for part in ["- first", "- second", "a note", "a locked file", "restarts"] {
            assert!(text.contains(part), "{text}");
        }
        assert_eq!(text.contains("run the uninstall again"), !removed);
        assert_eq!(text.contains("was not removed"), !removed);
    }
}

#[test]
fn only_a_driver_in_use_keeps_the_program() {
    assert_eq!(driver_waits(Ok(Removal::Removed)), Ok(false));
    assert_eq!(driver_waits(Ok(Removal::NotOurs)), Ok(false));
    assert_eq!(driver_waits(Ok(Removal::AfterRestart)), Ok(true));
    assert!(driver_waits(Ok(Removal::InUse))
        .unwrap_err()
        .contains("Close"));
    assert!(driver_waits(Err("why".into())).unwrap_err().contains("why"));
}

/// Shows the real question: only through the launcher for the invisible desktop.
#[test]
#[ignore = "opens a window"]
fn desktop_question_has_its_three_answers() {
    const TDM_CLICK_BUTTON: u32 = 0x400 + 102;
    let found = [
        ("History and settings", 123_456_789),
        ("Memory dumps", 5_000),
    ];
    for (button, answer) in [(KEEP, Some(false)), (EVERYTHING, Some(true)), (2, None)] {
        let click = std::thread::spawn(move || {
            let end = Instant::now() + Duration::from_secs(20);
            while Instant::now() < end {
                std::thread::sleep(Duration::from_millis(300));
                // SAFETY: plain calls.
                unsafe {
                    let w = FindWindowExW(None, None, w!("#32770"), w!("Task Control"));
                    let Ok(w) = w else { continue };
                    PostMessageW(
                        Some(w),
                        TDM_CLICK_BUTTON,
                        WPARAM(button as usize),
                        LPARAM(0),
                    )
                    .unwrap();
                    return;
                }
            }
        });
        assert_eq!(ask(&found), Ok(answer));
        click.join().unwrap();
    }
}

/// P2. Without the link arguments, each of the three makes the start fail with "bad image".
#[test]
fn libraries_beside_the_program_are_not_loaded() {
    let (dir, exe) = temp_copy("libraries", "taskcontrol.exe");
    // The child takes this over: an error must not open a message box.
    unsafe { SetErrorMode(SEM_FAILCRITICALERRORS) };
    let starts = |what: &str| {
        let out = Command::new(&exe).arg("--version").output().unwrap();
        assert!(out.status.success(), "{what}: {out:?}");
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), VERSION);
    };
    let local = dir.join("taskcontrol.exe.local");
    fs::create_dir(&local).unwrap();
    for name in [
        "advapi32",
        "bcryptprimitives",
        "cryptbase",
        "d2d1",
        "dwmapi",
        "dwrite",
        "iphlpapi",
        "powrprof",
        "profapi",
        "rstrtmgr",
        "taskschd",
        "uxtheme",
        "version",
        "wtsapi32",
    ] {
        fs::write(local.join(format!("{name}.dll")), "broken").unwrap();
        fs::write(dir.join(format!("{name}.dll")), "broken").unwrap();
    }
    starts("files and a .local folder");
    let manifest = r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
<assemblyIdentity type="win32" name="x" version="1.0.0.0" processorArchitecture="amd64"/>
<file name="dwmapi.dll"/></assembly>"#;
    fs::write(dir.join("taskcontrol.exe.manifest"), manifest).unwrap();
    starts("a manifest");
    clear(&dir);
}

#[test]
fn command_line_refuses_what_it_cannot_do() {
    let (dir, exe) = temp_copy("arguments", "taskcontrol.exe");
    let run = |args: &[&str]| {
        let out = Command::new(&exe).args(args).output().unwrap();
        (out.status.code(), String::from_utf8(out.stderr).unwrap())
    };
    // What follows `--taskmgr` is not read. No copy to show and, in a test, nothing to open.
    let (code, text) = run(&["--taskmgr", r"C:\Windows\System32\Taskmgr.exe", "--install"]);
    assert!(
        code == Some(1) && text.starts_with("Windows Task Manager could not be opened."),
        "{text}"
    );
    assert!(text.contains(RESTORE) && !Path::new(DIR).exists());
    for args in [
        &["--install", "--data", r"C:\x"][..],
        &["--uninstall", "--data", r"C:\x"],
        &["--restore", "--data", r"C:\x"],
        &["--quiet"],
        &["--all"],
        &["--uninstall", "--all"],
        &["--install", "--quiet", "--all"],
        &["--restore", "--quiet", "--all"],
        &["--install", "now"],
        &["--after-crash"],
    ] {
        let (code, text) = run(args);
        assert!(
            code == Some(2) && text.contains("usage:"),
            "{args:?} {text}"
        );
    }
    clear(&dir);
}

/// P4.
#[test]
fn a_swapped_program_file_is_not_taken_for_ours() {
    let (dir, exe) = temp_copy("moved", "a.exe");
    let out = child_in(&exe, "moved").output().unwrap();
    println!("{}", String::from_utf8_lossy(&out.stdout));
    assert!(out.status.success(), "{out:?}");
    clear(&dir);
}

#[test]
fn a_changed_environment_does_not_lead_us_astray() {
    let mut c = child_in(&std::env::current_exe().unwrap(), "environment");
    for name in ["SystemRoot", "windir", "SystemDrive", "ProgramData", "PATH"] {
        c.env(name, r"C:\nowhere");
    }
    let out = c.output().unwrap();
    println!("{}", String::from_utf8_lossy(&out.stdout));
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn deletes_only_the_program_after_its_end() {
    let (dir, exe) = temp_copy("delete", "a b.exe");
    let (other, name) = (dir.join("other.txt"), |p: &Path| p.display().to_string());
    fs::write(&other, "not ours").unwrap();
    let mut running = child_in(&exe, "wait")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    delete_after_us(&name(&dir), &name(&exe)).unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    assert!(exe.exists(), "deleted while it ran");
    drop(running.stdin.take());
    running.wait().unwrap();
    until("the program is deleted", || !exe.exists());
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(fs::read_to_string(&other).unwrap(), "not ours");

    // With nothing else in it, the folder goes too.
    fs::remove_file(&other).unwrap();
    fs::write(&exe, "").unwrap();
    delete_after_us(&name(&dir), &name(&exe)).unwrap();
    until("the folder is deleted", || !dir.exists());
}

pub(crate) fn until(what: &str, done: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < end, "not after 20 s: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

// ----- With administrator rights -----

/// Leaves nothing of the test installation behind, also after a failed test.
pub(super) struct Clean;

impl Clean {
    /// `None`, and says so, without administrator rights.
    pub(super) fn start() -> Option<Clean> {
        if !single::is_elevated() {
            println!("skipped: this test needs administrator rights, so it proves nothing here");
            return None;
        }
        Clean::now();
        Some(Clean)
    }

    fn now() {
        let _com = Com::new();
        let _ = fs::remove_file(data("hang"));
        let _ = close(copies());
        let _ = block::remove_all();
        let _ = task::tests::delete_any(task::NAME);
        let _ = reg::delete_key(Root::Machine, ENTRY);
        let _ = reg::delete_key(Root::Machine, STATE_KEY);
        let _ = remove(programs_dir().unwrap().join(LINK));
        let _ = fs::remove_dir(DIR); // a link: only the link
        let _ = fs::remove_dir_all(DIR);
        let _ = fs::remove_dir_all(DATA_DIR);
    }
}

impl Drop for Clean {
    fn drop(&mut self) {
        Clean::now();
    }
}

/// Everything an installation changes.
#[derive(PartialEq, Debug)]
struct Seen {
    files: Vec<(String, u64, u64)>,
    task: Option<String>,
    entry: Vec<(String, Option<String>, Option<u32>)>,
    link: bool,
    running: bool,
}

fn seen() -> Seen {
    let _com = Com::new();
    let hash = |p: &Path| {
        let bytes = fs::read(p).unwrap();
        let add = |h: u64, b: &u8| (h ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3);
        (
            bytes.len() as u64,
            bytes.iter().fold(0xcbf2_9ce4_8422_2325, add),
        )
    };
    let mut files: Vec<_> = fs::read_dir(DIR)
        .into_iter()
        .flatten()
        .map(|f| {
            let path = f.unwrap().path();
            let (len, hash) = hash(&path);
            (path.display().to_string(), len, hash)
        })
        .collect();
    files.sort();
    let m = Root::Machine;
    let entry = reg::values(m, ENTRY).unwrap().into_iter().map(|name| {
        let text = reg::text(m, ENTRY, &name).ok().flatten();
        let number = reg::number(m, ENTRY, &name).ok().flatten();
        (name, text, number)
    });
    Seen {
        files,
        entry: entry.collect(),
        task: task::xml().unwrap().map(|t| t.0),
        link: programs_dir().unwrap().join(LINK).exists(),
        running: copies().iter().any(|c| c.installed),
    }
}

fn shown() -> Option<String> {
    fs::read_to_string(data("shown")).ok()
}

/// Installs, then turns the installed file into an "older" one that still runs, and runs it.
fn install_old() {
    put_in(|_| Ok(())).unwrap();
    let _com = Com::new();
    close(copies()).unwrap();
    let mut old = fs::read(EXE).unwrap();
    old.extend(b"old");
    fs::write(EXE, old).unwrap();
    task::register(false).unwrap();
    write_entry("0.0.9", 5).unwrap();
    task::run().unwrap();
    assert!(show_window(15));
}

#[test]
#[ignore = "needs admin"]
fn admin_install_update_remove() {
    let Some(_clean) = Clean::start() else { return };
    let _com = Com::new();
    assert!(first_install());
    assert!(!first_install(), "only the first time");
    let new = seen();
    let own = fs::read(std::env::current_exe().unwrap()).unwrap();
    assert!(fs::read(EXE).unwrap() == own && new.link && new.running);
    let names: Vec<_> = new.files.iter().map(|f| f.0.as_str()).collect();
    assert_eq!(names, [RESTORE, EXE]);
    assert!(task::state().unwrap().unwrap().at_logon);
    until("the window", || shown().is_some());

    // Over a running, older copy whose start at logon is off.
    install_old();
    let _ = fs::remove_file(data("shown"));
    put_in(|_| Ok(())).unwrap();
    until("the window", || shown().is_some());
    let updated = seen();
    assert_eq!((&updated.files, &updated.entry), (&new.files, &new.entry));
    assert!(!task::state().unwrap().unwrap().at_logon);
    assert_eq!(copies().len(), 1);

    // Over a copy that does not react.
    fs::write(data("hang"), "").unwrap();
    let before = copies().remove(0);
    let began = Instant::now();
    put_in(|_| Ok(())).unwrap();
    assert!(began.elapsed() >= Duration::from_secs(10));
    assert_eq!(
        unsafe { WaitForSingleObject(*before.process, 0) },
        WAIT_OBJECT_0
    );
    fs::remove_file(data("hang")).unwrap();

    // What is disabled or blocked runs again without the program.
    let app = data("app.exe").display().to_string();
    block::disable(&app).unwrap();
    block::cut(&app, "app").unwrap();
    let out = take_out(false, &|_| Ok(())).unwrap().1;
    assert!(out.removed && out.failed.is_empty(), "{out:?}");
    assert_eq!(block::found(), Ok(block::Found::default()));
    assert_eq!(seen(), nothing());
    assert!(!Path::new(DIR).exists() && Path::new(DATA_DIR).exists());
    assert!(take_out(false, &|_| Ok(())).is_err());
}

fn nothing() -> Seen {
    Seen {
        files: Vec::new(),
        task: None,
        entry: Vec::new(),
        link: false,
        running: false,
    }
}

/// The driver is not touched: without our mark it is not ours, and its row fails by plan.
/// Windows would refuse to install until a restart, also for the tests that come after.
fn nothing_waits() {
    let (key, name) = (
        r"SYSTEM\CurrentControlSet\Control\Session Manager",
        "PendingFileRenameOperations",
    );
    let list = reg::list(Root::Machine, key, name).unwrap();
    let mut keep: Vec<u16> = Vec::new();
    // Pairs: a file, and its new name or nothing.
    let parts: Vec<&[u16]> = list.split(|&u| u == 0).collect();
    for pair in parts.chunks(2) {
        let file = String::from_utf16_lossy(pair[0]).to_lowercase();
        if !file.is_empty() && !file.contains(&DATA_DIR.to_lowercase()) {
            keep.extend(pair[0]);
            keep.push(0);
            keep.extend(pair.get(1).copied().unwrap_or_default());
            keep.push(0);
        }
    }
    match keep.pop() {
        None => reg::delete_value(Root::Machine, key, name).unwrap(),
        Some(_) => reg::set_list(Root::Machine, key, name, &keep).unwrap(),
    }
    assert_eq!(leftovers::data_waits(), Ok(false));
}

#[test]
#[ignore = "needs admin"]
fn admin_uninstall_all() {
    let Some(_clean) = Clean::start() else { return };
    let _com = Com::new();
    let app = data("app.exe").display().to_string();
    let install = || {
        put_in(|_| Ok(())).unwrap();
        until("the window", || shown().is_some());
        block::disable(&app).unwrap();
        block::cut(&app, "app").unwrap();
    };
    let go = |everything: bool, bad: Option<Step>| {
        let planted = |s: Step| {
            if Some(s) == bad {
                return Err("planted".to_string());
            }
            if s == Step::Close {
                let _ = fs::remove_file(data("shown")); // not one of our names
            }
            Ok(())
        };
        let out = take_out(everything, &planted).unwrap().1;
        println!("everything: {everything}, bad: {bad:?}: {out:?}");
        out
    };

    // A step fails: the program and its entry stay, and it can be run again.
    for step in [
        Step::Redirect,
        Step::Close,
        Step::Rules,
        Step::Driver,
        Step::Entries,
    ] {
        install();
        fs::write(data("history.db"), "damaged").unwrap();
        let out = go(false, Some(step));
        assert!(!out.removed && out.failed == ["planted"], "{step:?}");
        assert!(Path::new(EXE).exists() && !seen().entry.is_empty());
        assert!(data("history.db").exists());
        let stopped = matches!(step, Step::Redirect | Step::Close);
        if stopped {
            until("the program runs", || seen().running);
        }
        assert_eq!(block::found().unwrap().whole.is_empty(), !stopped);
        assert_eq!(seen().task.is_some(), stopped);
        let out = go(false, None);
        assert!(out.removed && out.failed.is_empty());
        assert_eq!(seen(), nothing());
        assert_eq!(fs::read(data("history.db")).unwrap(), b"damaged");
    }

    // A program file in use: named, and the entry stays for the next time.
    install();
    fs::write(OLD, "old").unwrap();
    let open = |path: &Path| OpenOptions::new().read(true).share_mode(3).open(path);
    let held = open(Path::new(OLD)).unwrap();
    let out = go(false, None);
    assert!(!out.removed && out.failed.len() == 1 && out.failed[0].contains(OLD));
    assert!(!seen().entry.is_empty());
    drop(held);
    assert!(go(false, None).removed);

    // Everything, with no history, a damaged one and one in use.
    let report = known_folder(&windows::Win32::UI::Shell::FOLDERID_ProgramData)
        .unwrap()
        .join(r"Microsoft\Windows\WER\ReportArchive\AppCrash_taskcontrol.exe_test");
    for history in ["none", "damaged", "in use"] {
        install();
        let _ = fs::remove_file(data("history.db"));
        fs::create_dir_all(&report).unwrap();
        let text = format!("AppPath={EXE}\r\n");
        let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        fs::write(report.join("Report.wer"), bytes).unwrap();
        fs::create_dir_all(data("dumps")).unwrap();
        fs::write(data(r"dumps\a.exe-1-20261228-010203.dmp"), "dump").unwrap();
        let mut held = None;
        if history != "none" {
            fs::write(data("history.db"), "damaged").unwrap();
        }
        if history == "in use" {
            held = Some(open(&data("history.db")).unwrap());
        }
        let out = go(true, None);
        assert!(out.removed && out.failed.is_empty() && !report.exists());
        assert_eq!(seen(), nothing());
        assert_eq!(block::found(), Ok(block::Found::default()));
        assert!(!reg::exists(Root::Machine, STATE_KEY).unwrap());
        assert!(!data("dumps").exists());
        assert_eq!(Path::new(DATA_DIR).exists(), held.is_some());
        let history = data("history.db").display().to_string();
        let waits = [history, DATA_DIR.to_string()];
        assert_eq!(out.waiting, if held.is_some() { &waits[..] } else { &[] });
        if held.is_some() {
            let manager = r"SYSTEM\CurrentControlSet\Control\Session Manager";
            let out = Command::new("reg")
                .arg("query")
                .arg(format!(r"HKLM\{manager}"))
                .args(["/v", "PendingFileRenameOperations"])
                .output()
                .unwrap();
            assert!(String::from_utf8_lossy(&out.stdout).contains(DATA_DIR));
            nothing_waits();
        }
        drop(held);
    }

    // Later, for the data that an earlier removal kept. A file of somebody else stays.
    fs::write(data("history.db"), "kept").unwrap();
    fs::write(data("notes.txt"), "not ours").unwrap();
    let out = go(true, None);
    assert!(out.failed.is_empty() && out.notes.iter().any(|n| n.contains(DATA_DIR)));
    assert!(!data("history.db").exists() && data("notes.txt").exists());
}

/// A chosen data folder outlasts an update and a normal removal, and goes with everything.
#[test]
#[ignore = "needs admin"]
fn admin_a_chosen_folder_is_kept_or_goes() {
    let Some(_clean) = Clean::start() else { return };
    let _com = Com::new();
    let (dir, _exe) = temp_copy("chosen", "unused.exe");
    let chosen = dir.join("data");
    // Both as the program makes them.
    for folder in [Path::new(DATA_DIR), &chosen] {
        drop(single::private_folder(folder).unwrap());
    }
    fs::write(chosen.join("history.db"), "kept").unwrap();
    reg::create(Root::Machine, STATE_KEY, false).unwrap();
    let text = chosen.display().to_string();
    reg::set_text(Root::Machine, STATE_KEY, "Data", &text).unwrap();
    reg::set_number(Root::Machine, STATE_KEY, "Restored", 1).unwrap();
    let go = |everything: bool| {
        let planted = |s: Step| {
            if s == Step::Close {
                let _ = fs::remove_file(data("shown")); // not one of our names
            }
            Ok(())
        };
        let out = take_out(everything, &planted).unwrap().1;
        assert!(out.removed && out.failed.is_empty(), "{out:?}");
        report(&out, everything)
    };
    for _ in 0..2 {
        put_in(|_| Ok(())).unwrap();
        until("the window", || shown().is_some());
        assert_eq!(place::current(), chosen);
    }
    assert!(go(false).contains(&text));
    assert_eq!(place::current(), chosen);
    assert_eq!(reg::values(Root::Machine, STATE_KEY).unwrap(), ["Data"]);
    assert_eq!(fs::read(chosen.join("history.db")).unwrap(), b"kept");

    put_in(|_| Ok(())).unwrap();
    until("the window", || shown().is_some());
    go(true);
    assert!(!chosen.exists() && !Path::new(DATA_DIR).exists());
    assert!(!reg::exists(Root::Machine, STATE_KEY).unwrap());
    let _ = fs::remove_dir_all(dir);
}

#[test]
#[ignore = "needs admin"]
fn admin_restore_from_portable_copy() {
    let Some(_clean) = Clean::start() else { return };
    let _com = Com::new();
    put_in(|_| Ok(())).unwrap();
    let app = data("app.exe").display().to_string();
    block::disable(&app).unwrap();
    block::cut(&app, "app").unwrap();
    fs::write(data("history.db"), "damaged").unwrap();
    // The copy switches it on at its start if that is stored.
    close(copies()).unwrap();
    reg::create(Root::Machine, STATE_KEY, false).unwrap();
    reg::set_number(Root::Machine, STATE_KEY, "Redirect", 1).unwrap();
    task::run().unwrap();
    until("Task Manager is replaced", || {
        taskmgr::state() == Redirect::On
    });

    let (dir, exe) = temp_copy("restore", "taskcontrol.exe");
    let restore = || {
        let mut c = Command::new(&exe);
        let out = c.args(["--restore", "--quiet"]).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        String::from_utf8(out.stderr).unwrap()
    };
    let text = restore();
    println!("{text}");
    assert!(text.contains(&app) && text.contains("Windows Task Manager"));
    assert_ne!(taskmgr::state(), Redirect::On);
    assert_eq!(block::found(), Ok(block::Found::default()));
    assert!(copies().is_empty() && take_restored());
    // Only the rules: the program and the history are as they were.
    let now = seen();
    assert!(now.task.is_some() && now.link && !now.entry.is_empty() && !now.files.is_empty());
    assert_eq!(fs::read(data("history.db")).unwrap(), b"damaged");
    assert!(restore().contains("nothing to restore"));
    clear(&dir);
}

/// The whole way through the command line, and the end of the installed file by its own hand.
#[test]
#[ignore = "needs admin"]
fn admin_command_line_installs_and_removes() {
    let Some(_clean) = Clean::start() else { return };
    let (dir, exe) = temp_copy("commands", "taskcontrol.exe");
    let run = |exe: &Path, what: &str| {
        let out = Command::new(exe).args([what, "--quiet"]).output().unwrap();
        println!("{what}: {}", String::from_utf8_lossy(&out.stderr));
        out.status.code()
    };
    assert_eq!(run(&exe, "--restore"), Some(0));
    assert!(take_restored() && !take_restored());
    assert_eq!(run(&exe, "--install"), Some(0));
    assert!(seen().running);
    assert_eq!(run(Path::new(EXE), "--install"), Some(2));
    assert_eq!(run(Path::new(EXE), "--uninstall"), Some(0));
    until("the folder is deleted", || !Path::new(DIR).exists());
    let left = seen();
    assert!(left.task.is_none() && left.entry.is_empty() && !left.link && !left.running);
    clear(&dir);
}

#[test]
#[ignore = "needs admin"]
fn admin_install_fails_at() {
    let Some(_clean) = Clean::start() else { return };
    let _com = Com::new();
    for old in [false, true] {
        if old {
            install_old();
        }
        let before = seen();
        assert_eq!(before.running, old);
        for step in 'a'..='j' {
            let planted = |s| {
                if s == step {
                    return Err(format!("planted at {s}"));
                }
                Ok(())
            };
            let (code, text) = put_in(planted).unwrap_err();
            println!("over an old copy: {old}, step {step}: {code} {text:?}");
            assert_eq!(code, if step == 'a' { 2 } else { 1 });
            assert!(text.starts_with("planted") && !text.contains("Still to do"));
            if old {
                until("the old copy runs", || !copies().is_empty());
                assert!(show_window(15));
            }
            assert_eq!(seen(), before, "step {step}");
            assert_eq!(Path::new(DIR).exists(), old);
        }
    }
}

/// The new version starts and answers, and still does not work.
#[test]
#[ignore = "needs admin"]
fn admin_a_new_version_that_does_not_work_is_taken_back() {
    let Some(_clean) = Clean::start() else { return };
    let _com = Com::new();
    install_old();
    let before = seen();
    let waits = || {
        let values = reg::values(Root::Machine, STATE_KEY).unwrap();
        values.iter().any(|name| name == ALIVE)
    };
    for (files, why) in [
        (&["mute"][..], "not ready in time"),
        (&["crash", "mute"], "ended again"),
        (&["mute", "hang"], "not ready in time"),
        (&["opening"], "history open in time"),
    ] {
        for file in files {
            fs::write(data(file), "").unwrap();
        }
        let (code, text) = put_in(|_| Ok(())).unwrap_err();
        println!("{files:?}: {code} {text:?}");
        for file in files {
            fs::remove_file(data(file)).unwrap();
        }
        assert!(code == 1 && text.contains(why) && !text.contains("Still to do"));
        until("the old copy runs", || !copies().is_empty());
        assert!(show_window(15));
        assert_eq!(seen(), before, "{files:?}");
        assert!(!waits());
    }
    // Closed by the user while the history is opened: no reason to take it back.
    for file in ["opening", "leave"] {
        fs::write(data(file), "").unwrap();
    }
    put_in(|_| Ok(())).unwrap();
    assert!(!waits() && seen().entry != before.entry);
}

/// The new version changes the history, and the old one gets it back as it was.
#[test]
#[ignore = "needs admin"]
fn admin_the_history_goes_back_with_the_program() {
    use crate::db::tests::{contents, make_version_1, version_of};
    let Some(_clean) = Clean::start() else { return };
    let _com = Com::new();
    install_old();
    let before = seen();
    let file = data("history.db");
    make_version_1(&file, true);
    let history = contents(&file);
    fs::write(data("upgrade"), "").unwrap();
    // It is closed by a message, then by force, and once it has opened nothing.
    for (tries, files) in [&["mute"][..], &["mute", "hang"], &["off"]]
        .iter()
        .enumerate()
    {
        for name in *files {
            fs::write(data(name), "").unwrap();
        }
        let (code, text) = put_in(|_| Ok(())).unwrap_err();
        println!("{files:?}: {code} {text:?}");
        for name in *files {
            fs::remove_file(data(name)).unwrap();
        }
        assert!(code == 1 && !text.contains("Still to do"));
        assert!(text.contains("history.damaged-"), "it is not named");
        until("the old copy runs", || !copies().is_empty());
        assert!(show_window(15));
        assert_eq!(seen(), before, "{files:?}");
        assert_eq!(version_of(&file), 1);
        assert!(
            contents(&file) == history,
            "{files:?}: the history has changed"
        );
        let kept = fs::read_dir(DATA_DIR).unwrap().filter(|f| {
            let name = f.as_ref().unwrap().file_name();
            let name = name.to_string_lossy();
            name.starts_with("history.damaged-") && name.ends_with(".db")
        });
        assert_eq!(kept.count(), tries + 1);
    }
    put_in(|_| Ok(())).unwrap();
    assert_eq!(version_of(&file), db::VERSION);
    assert!(contents(&file) == history && data("history.v1.bak").exists());
}

/// The whole way of an update, all but the network.
#[test]
#[ignore = "needs admin"]
fn admin_an_update_goes_over_the_running_copy() {
    use crate::update::fetch::{Failure, Wanted};
    use crate::update::load;
    let Some(_clean) = Clean::start() else { return };
    let _com = Com::new();
    install_old();
    let before = seen();
    let own = fs::read(std::env::current_exe().unwrap()).unwrap();
    let news = load::tests::news(&own);
    let update = |bytes: &[u8]| {
        let fetch = |_: Wanted, _: u64, out: &mut dyn io::Write| {
            out.write_all(bytes).map_err(|_| Failure::NotWritten)
        };
        load::run(&Shared::new(None), &news, &fetch)
    };
    // Not what was signed: the old copy does not even notice.
    let pid = |c: &Running| unsafe { GetProcessId(*c.process) };
    let old = pid(&copies()[0]);
    assert!(update(&own[1..]).is_err());
    assert!(seen() == before && pid(&copies()[0]) == old);
    // It does not work.
    fs::write(data("mute"), "").unwrap();
    let why = update(&own).unwrap_err();
    println!("{why}");
    assert!(why.starts_with(NOT_INSTALLED) && why.contains("not ready in time"));
    fs::remove_file(data("mute")).unwrap();
    until("the old copy runs", || !copies().is_empty());
    assert!(show_window(15));
    assert_eq!(seen(), before);

    update(&own).unwrap();
    let now = seen();
    let names: Vec<_> = now.files.iter().map(|f| f.0.as_str()).collect();
    assert!(names == [RESTORE, EXE] && now.running);
    assert!(fs::read(EXE).unwrap() == own && now.entry != before.entry);
}

/// Written by the program or left by a power cut, and in no way a user can change.
#[test]
#[ignore = "needs admin"]
fn admin_user_cannot_change_an_update() {
    let Some(_clean) = Clean::start() else { return };
    let _com = Com::new();
    put_in(|_| Ok(())).unwrap();
    fs::copy(std::env::current_exe().unwrap(), UPDATE).unwrap();
    let before = seen();
    let job = "change the update";
    assert_eq!(run_child_unelevated("setup::tests::child", job), 0);
    assert_eq!(seen(), before);
    // It goes with the program.
    let out = take_out(false, &|_| Ok(())).unwrap().1;
    assert!(out.removed && out.failed.is_empty(), "{out:?}");
    assert!(!Path::new(DIR).exists());
}

#[test]
#[ignore = "needs admin"]
fn admin_folder_refused() {
    let Some(_clean) = Clean::start() else { return };
    let refused = |why: &str| {
        let (code, text) = put_in(|_| Ok(())).unwrap_err();
        println!("{why}: {text}");
        assert_eq!(code, 2, "{why}");
        let now = seen();
        assert!(
            now.files.is_empty() && now.task.is_none() && now.entry.is_empty(),
            "{now:?}"
        );
    };
    let target = std::env::temp_dir().join(format!("taskcontrol-target-{}", std::process::id()));
    fs::create_dir(&target).unwrap();
    let made = Command::new("cmd")
        .args(["/c", "mklink", "/J", DIR])
        .arg(&target)
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    refused("a link");
    fs::remove_dir(DIR).unwrap();
    fs::remove_dir(&target).unwrap();

    fs::create_dir(DIR).unwrap();
    refused("a folder with the rights of the folder above");
    fs::remove_dir(DIR).unwrap();

    let more = DIR_SDDL.replace("0x1200a9", "0x1301bf");
    drop(single::open_folder(Path::new(DIR), &more).unwrap());
    refused("a folder that users may change");
}

/// The user's normal programs may start the program through the task, and nothing else (P5).
#[test]
#[ignore = "needs admin"]
fn admin_user_cannot_change() {
    let Some(_clean) = Clean::start() else { return };
    let _com = Com::new();
    put_in(|_| Ok(())).unwrap();
    let before = seen();
    assert_eq!(run_child_unelevated("setup::tests::child", "change"), 0);
    assert_eq!(seen(), before);
    close(copies()).unwrap();
    assert!(!seen().running);
    let _ = fs::remove_file(data("shown"));
    assert_eq!(run_child_unelevated("setup::tests::child", "run"), 0);
    until("the window", || shown().is_some());
    assert!(seen().running); // counts only copies with administrator rights
}

/// Everyone may make tasks. Taking one over would leave our rights in its owner's hands.
#[test]
#[ignore = "needs admin"]
fn admin_foreign_task_refused() {
    let Some(_clean) = Clean::start() else { return };
    let _com = Com::new();
    task::tests::make(task::NAME, &task::tests::normal_xml()).unwrap();
    let (code, text) = put_in(|_| Ok(())).unwrap_err();
    println!("{text}");
    assert!(code == 2 && text.contains("was not made by Task Control"));
    assert!(task::register(true).is_err() && task::remove().is_err());
    assert!(!Path::new(DIR).exists());
}

/// The way out of P3: Windows starts a task again only if it could not be started.
#[test]
#[ignore = "needs admin"]
fn admin_starts_again_after_a_crash() {
    let Some(_clean) = Clean::start() else { return };
    let _com = Com::new();
    put_in(|_| Ok(())).unwrap();
    for n in 1..=4 {
        let copy = copies().remove(0);
        unsafe { PostMessageW(copy.window, WM_APP, WPARAM(0), LPARAM(0)) }.unwrap();
        assert_eq!(
            unsafe { WaitForSingleObject(*copy.process, 10_000) },
            WAIT_OBJECT_0
        );
        let log = fs::read_to_string(data("crash.log")).unwrap();
        println!("{}", log.lines().last().unwrap());
        assert_eq!(log.lines().count(), n);
        if n <= 3 {
            until("it runs again", || {
                copies().iter().any(|c| c.window.is_some())
            });
        }
    }
    std::thread::sleep(Duration::from_secs(3));
    assert!(copies().is_empty(), "a fourth start");
}

/// Not a test of its own: what the tests above run in another process.
#[test]
#[ignore = "helper run by other tests in a child process"]
fn child() {
    let Ok(job) = std::env::var(CHILD_VAR) else {
        return;
    };
    let _com = Com::new();
    let denied = |r: windows::core::Result<()>| assert_eq!(r.unwrap_err().code(), E_ACCESSDENIED);
    let no_file = |r: io::Result<()>| assert_eq!(r.unwrap_err().raw_os_error(), Some(5));
    match &*job {
        "wait" => {
            let _ = io::stdin().read_line(&mut String::new());
        }
        "moved" => {
            let a = std::env::current_exe().unwrap();
            let ours = fs::read(&a).unwrap();
            let read = || {
                let mut bytes = Vec::new();
                own_file().unwrap().read_to_end(&mut bytes).unwrap();
                bytes
            };
            assert!(read() == ours);
            let b = a.with_file_name("b.exe");
            // As patient as the installer: a virus scanner may look at the file just now.
            let moved = |from: &Path, to: &Path| {
                for_5_s(|| fs::rename(from, to).map_err(|e| e.to_string())).unwrap()
            };
            moved(&a, &b);
            assert!(read() == ours, "after a rename");
            fs::write(&a, "another program").unwrap();
            assert!(read() == ours, "with another file in its place");
            fs::remove_file(&a).unwrap();
            moved(&b, &a);
            let own = own_file().unwrap();
            assert!(fs::rename(&a, &b).is_err(), "can be moved while it is read");
            assert!(OpenOptions::new().write(true).open(&a).is_err());
            drop(own);
        }
        "environment" => {
            app::trust_only_windows();
            task::service().unwrap();
            let dir = programs_dir().unwrap();
            assert!(dir.starts_with(r"C:\ProgramData"), "{dir:?}");
        }
        "change" => {
            assert!(!single::is_elevated());
            assert!(fs::read(EXE).is_ok());
            no_file(OpenOptions::new().append(true).open(EXE).map(drop));
            no_file(fs::remove_file(EXE));
            no_file(fs::rename(EXE, NEW));
            no_file(fs::rename(DIR, format!("{DIR} moved")));
            no_file(fs::write(Path::new(DIR).join("dwmapi.dll"), "x"));
            no_file(fs::write(data("lock"), "x"));
            assert!(reg::set_text(Root::Machine, ENTRY, "UninstallString", "x").is_err());
            task::tests::try_to_change(denied);
        }
        "change the update" => {
            assert!(!single::is_elevated());
            assert!(fs::read(UPDATE).is_ok());
            no_file(OpenOptions::new().append(true).open(UPDATE).map(drop));
            no_file(fs::remove_file(UPDATE));
            no_file(fs::rename(UPDATE, format!("{UPDATE} moved")));
            assert!(reg::create(Root::Machine, STATE_KEY, false).is_err());
        }
        "run" => {
            task::run().unwrap();
            assert!(show_window(10));
        }
        other => panic!("unknown job {other}"),
    }
}
