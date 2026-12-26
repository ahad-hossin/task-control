//! Tests whose names start with `admin_` install a test copy under its own names, in CI only. The
//! copy is this test program: under the name of the real one it plays its part, see `play`.

use std::cell::RefCell;
use std::io::Read;
use std::rc::Rc;

use windows::core::w;
use windows::Win32::Foundation::{E_ACCESSDENIED, LRESULT};
use windows::Win32::System::Diagnostics::Debug::{SetErrorMode, SEM_FAILCRITICALERRORS};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, MsgWaitForMultipleObjectsEx, PeekMessageW,
    PostQuitMessage, RegisterClassW, MSG, MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT, WM_APP,
    WM_QUIT, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};

use super::*;
use crate::app;
use crate::single::tests::{run_child_unelevated, CHILD_VAR};

// ----- The part of the real program -----

/// Runs before `main` and its test runner. `std` works by then: the C runtime is set up.
#[used]
#[link_section = ".CRT$XCU"]
static PLAY: extern "C" fn() = {
    extern "C" fn play() {
        let exe = std::env::current_exe().unwrap_or_default();
        let name = exe.file_name().unwrap_or_default().to_string_lossy();
        if ["taskcontrol.exe", "taskcontrol.new.exe"].contains(&&*name) {
            std::process::exit(app::start(running_copy));
        }
    }
    play
};

/// Shows no window: writes its process ID into the file `shown` instead. The file `hang` makes it
/// ignore `WM_CLOSE`, and `WM_APP` makes it crash.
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
        loop {
            let show = [copy.guard.show_event()];
            let flags = MWMO_INPUTAVAILABLE;
            if MsgWaitForMultipleObjectsEx(Some(&show), INFINITE, QS_ALLINPUT, flags)
                == WAIT_OBJECT_0
            {
                fs::write(data("shown"), std::process::id().to_string()).unwrap();
            }
            let mut msg = MSG::default();
            if PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                match msg.message {
                    WM_APP => std::ptr::without_provenance_mut::<u64>(8).write_volatile(1),
                    WM_QUIT => {
                        let _ = fs::write(data("closed"), "");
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
        RESTORE,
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
    assert!([EXE, NEW, OLD, RESTORE].iter().all(|f| f.starts_with(DIR)));
}

#[test]
fn versions_compare_by_number() {
    assert!(newer("0.10.0", "0.9.9") && newer("1.0", "0.9.9") && newer("0.1.1", "0.1"));
    assert!(!newer("0.1.0", "0.1.0") && !newer("0.1.0", "0.2.0") && !newer("junk", "0.1.0"));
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
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn command_line_refuses_what_it_cannot_do() {
    let (dir, exe) = temp_copy("arguments", "taskcontrol.exe");
    let run = |args: &[&str]| {
        let out = Command::new(&exe).args(args).output().unwrap();
        (out.status.code(), String::from_utf8(out.stderr).unwrap())
    };
    for args in [
        &["--restore"][..],
        &["--taskmgr", r"C:\Windows\System32\Taskmgr.exe", "--install"],
        &["--pick", "file"],
    ] {
        let text = format!("{} is not available in this version.\n", args[0]);
        assert_eq!(run(args), (Some(1), text));
    }
    for args in [
        &["--install", "--data", r"C:\x"][..],
        &["--uninstall", "--data", r"C:\x"],
        &["--quiet"],
        &["--install", "now"],
        &["--after-crash"],
    ] {
        let (code, text) = run(args);
        assert!(
            code == Some(2) && text.contains("usage:"),
            "{args:?} {text}"
        );
    }
    fs::remove_dir_all(dir).unwrap();
}

/// P4.
#[test]
fn a_swapped_program_file_is_not_taken_for_ours() {
    let (dir, exe) = temp_copy("moved", "a.exe");
    let out = child_in(&exe, "moved").output().unwrap();
    println!("{}", String::from_utf8_lossy(&out.stdout));
    assert!(out.status.success(), "{out:?}");
    fs::remove_dir_all(dir).unwrap();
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

fn until(what: &str, done: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < end, "not after 20 s: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

// ----- With administrator rights -----

/// Leaves nothing of the test installation behind, also after a failed test.
struct Clean;

impl Clean {
    /// `None`, and says so, without administrator rights.
    fn start() -> Option<Clean> {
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
        let _ = task::tests::delete_any(task::NAME);
        let _ = reg::delete_key(Root::Machine, ENTRY);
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
    put_in(|_| Ok(())).unwrap();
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

    take_out().map(drop).unwrap();
    let nothing = Seen {
        files: Vec::new(),
        task: None,
        entry: Vec::new(),
        link: false,
        running: false,
    };
    assert_eq!(seen(), nothing);
    assert!(!Path::new(DIR).exists() && Path::new(DATA_DIR).exists());
    assert_eq!(take_out().unwrap_err().0, 2);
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
    assert_eq!(run(&exe, "--install"), Some(0));
    assert!(seen().running);
    assert_eq!(run(Path::new(EXE), "--install"), Some(2));
    assert_eq!(run(Path::new(EXE), "--uninstall"), Some(0));
    until("the folder is deleted", || !Path::new(DIR).exists());
    let left = seen();
    assert!(left.task.is_none() && left.entry.is_empty() && !left.link && !left.running);
    fs::remove_dir_all(dir).unwrap();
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
    let _before = seen();
    assert_eq!(run_child_unelevated("setup::tests::child", "change"), 0);
    println!(
        "PROBE running after stop: {} closed {}",
        seen().running,
        data("closed").exists()
    );
    std::thread::sleep(Duration::from_secs(8));
    println!(
        "PROBE running 8 s after stop: {} closed {}",
        seen().running,
        data("closed").exists()
    );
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
    assert_eq!(run_child_unelevated("setup::tests::child", "squat"), 0);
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
            fs::rename(&a, &b).unwrap();
            assert!(read() == ours, "after a rename");
            fs::write(&a, "another program").unwrap();
            assert!(read() == ours, "with another file in its place");
            fs::remove_file(&a).unwrap();
            fs::rename(&b, &a).unwrap();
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
        "run" => {
            task::run().unwrap();
            assert!(show_window(10));
        }
        "squat" => {
            assert!(!single::is_elevated());
            println!(
                "PROBE full {:?}",
                task::tests::make(task::NAME, &task::tests::normal_xml())
            );
            let min = r#"<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task"><Actions><Exec><Command>C:\x.exe</Command></Exec></Actions></Task>"#;
            println!("PROBE min {:?}", task::tests::make(task::NAME, min));
            let o = Command::new(r"C:\Windows\System32\schtasks.exe")
                .args([
                    "/create",
                    "/tn",
                    task::NAME,
                    "/tr",
                    r"C:\x.exe",
                    "/sc",
                    "once",
                    "/st",
                    "23:59",
                ])
                .output()
                .unwrap();
            println!("PROBE schtasks {o:?}");
        }
        other => panic!("unknown job {other}"),
    }
}
