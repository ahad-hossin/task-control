//! What needs an uninstaller or an entry in the real list of apps is an `admin_` test for GitHub and
//! returns at once everywhere else. The others only touch keys below
//! `HKCU\Software\TaskControlTest`.

use super::*;
use crate::uninstall::guard::tests::app;
use crate::uninstall::keys::tests::Lab;
use crate::uninstall::remove::tests::{on_github, Dir};
use crate::uninstall::ENTRIES;

/// Not a test of its own: the helper, as `app` runs it in the real program. No test asks for
/// administrator rights: a command that would is taken as cancelled.
#[test]
#[ignore = "started by other tests"]
fn helper_child() {
    let mut args = std::env::args_os().skip_while(|a| a != "job").skip(1);
    let Some(kind) = args.next().and_then(|k| k.into_string().ok()) else {
        return;
    };
    let (first, second) = (args.next(), args.next());
    if args.next().is_some_and(|a| a == "may-ask") {
        std::process::exit(job(&kind, first, second)); // only from `pc_uac_question`
    }
    std::process::exit(job_with(&kind, first, second, &no_question));
}

fn no_question(run: &mut SHELLEXECUTEINFOW) -> windows::core::Result<()> {
    if !run.lpVerb.is_null() {
        return Err(ERROR_CANCELLED.into());
    }
    run.nShow = 0; // no window on anybody's desktop
                   // SAFETY: as in `job`.
    unsafe { ShellExecuteExW(run) }
}

#[test]
fn a_job_survives_the_command_line() {
    for text in [
        "",
        "a",
        r#""C:\Foo Bar\u.exe" /x "a b" %TEMP% ü文 'x' ^& | \"#,
    ] {
        let hex = hex(text);
        assert!(hex.bytes().all(|b| b.is_ascii_alphanumeric()));
        assert_eq!(unhex(&hex).as_deref(), Some(text));
    }
    for bad in ["", "61", "x6", "xzz", "xff", "x61 ", "x+1"] {
        assert_eq!(unhex(bad), None, "{bad}");
    }
    for (kind, is) in [
        ("--recycle", true),
        ("--forget", true),
        ("--install", false),
        ("", false),
    ] {
        assert_eq!(is_job(kind), is);
    }
}

#[test]
fn only_entries_of_the_machine_ask_for_rights() {
    let asks = |from, args| !verb(from, args).is_null();
    assert!(asks("m", "/S") && asks("m", ""));
    assert!(!asks("m", "steam://uninstall/400") && !asks("u", "/S") && !asks("", ""));
}

/// Many portable apps from `winget` name nothing else, and it is only in the user's own folder.
#[test]
fn winget_is_found_for_the_user_only() {
    let file = startup::expand(WINGET);
    let there = std::fs::symlink_metadata(&file).is_ok();
    let want = there.then(|| (PathBuf::from(&file), " uninstall --product-code a b"));
    for name in ["winget", "WinGet.exe"] {
        let command = format!("{name} uninstall --product-code a b");
        assert_eq!(program("u", &command), want);
        // Never with administrator rights: every program of the user could take its place.
        assert_eq!(program("m", &command), None);
    }
    assert_eq!(program("u", "wingetx uninstall"), None);
}

/// Some uninstallers empty their entry and leave the key.
#[test]
fn an_emptied_entry_is_only_a_leftover() {
    let lab = Lab::new("emptied");
    let env = Env::machine();
    let left = || is_left_over(&list::how_now(Root::User, &lab.top, &env), &env);
    let set = |name, value| reg::set_text(Root::User, &lab.top, name, value).unwrap();
    assert!(left());
    set("UninstallString", r"C:\Windows\System32\cmd.exe");
    assert!(left(), "it has no name");
    set("DisplayName", "Foo");
    assert!(!left());
    set("UninstallString", "");
    assert!(left(), "it names no uninstaller");
    reg::set_number(Root::User, &lab.top, "NoRemove", 1).unwrap();
    assert!(!left());
}

#[test]
fn commands_that_are_not_run() {
    if is_elevated() {
        return; // it refuses earlier, see `admin_an_elevated_helper_refuses`
    }
    let dir = Dir::new("commands");
    let never: Execute = &|_| panic!("it was run");
    let text = dir.file("a.txt");
    let script = dir.file("a.js");
    for (command, code) in [
        (dir.0.join("not.exe").display().to_string(), NOT_STARTED | 2),
        (r"\\pc\share\u.exe".into(), NOT_STARTED | 2),
        ("https://example.invalid".into(), NOT_STARTED | 2),
        (String::new(), NOT_STARTED | 2),
        (text.display().to_string(), NOT_STARTED | 87),
        (script.display().to_string(), NOT_STARTED | 87),
    ] {
        assert_eq!(
            run_uninstaller("u", &command, never) as u32,
            code,
            "{command}"
        );
    }
    let args = |a: &str| Some(OsString::from(a));
    for (kind, first, second) in [
        (RUN, args("u"), None),
        (RUN, None, None),
        (RUN, args("u"), args("text")),
        (PACKAGE, args("text"), None),
        (FORGET, None, None),
        (FORGET, args("text"), None),
        ("--other", args("x61"), None),
    ] {
        assert_eq!(job_with(kind, first, second, never), refused(), "{kind}");
    }
}

fn proc(pid: u32, start: i64, parent: u32) -> ProcRaw {
    ProcRaw {
        key: ProcKey { pid, start },
        parent,
        image: String::new(),
        cpu_100ns: 0,
        mem_kb: 0,
        read: None,
        write: None,
        threads: 1,
        handles: 1,
        base_priority: 8,
    }
}

fn pids(mut live: Vec<ProcKey>) -> Vec<u32> {
    live.sort_by_key(|k| k.pid);
    live.into_iter().map(|k| k.pid).collect()
}

#[test]
fn everything_that_the_uninstaller_starts_is_followed() {
    let mut tree = Tree::default();
    tree.all.insert(10, (100, None));
    // The grandchild is listed first. 14 is older than its parent, so that is another process.
    let procs = [
        proc(13, 120, 12),
        proc(12, 110, 10),
        proc(10, 100, 1),
        proc(14, 90, 10),
        proc(20, 130, 1),
    ];
    assert_eq!(pids(tree.grow(&procs, 200)), [10, 12, 13]);
    // The copy goes on alone, and starts another.
    let procs = [proc(13, 120, 12), proc(15, 210, 13)];
    assert_eq!(pids(tree.grow(&procs, 300)), [13, 15]);
    // Somebody else got the ID of 12, and starts something.
    let procs = [proc(13, 120, 12), proc(12, 310, 1), proc(16, 320, 12)];
    assert_eq!(pids(tree.grow(&procs, 400)), [13]);
    assert!(tree.grow(&[], 500).is_empty());

    // One whose parent ended before anybody saw it.
    let mut tree = Tree::default();
    tree.all.insert(10, (100, None));
    let procs = [
        proc(31, 150, 30),
        proc(32, 150, 1),
        proc(33, 50, 30),
        proc(34, 150, 30),
        proc(1, 1, 0),
    ];
    tree.adopt(&procs, 100, &|pid| pid != 34);
    assert_eq!(pids(tree.grow(&procs, 200)), [31]);
}

#[test]
fn a_browser_at_the_end_is_not_waited_for() {
    let folders = [r"c:\program files\foo", r"c:\users\x\temp"].map(PathBuf::from);
    for (file, works) in [
        (Some(r"C:\Program Files\Foo\u.exe"), true),
        (Some(r"C:\Users\X\Temp\~nsu\Au_.exe"), true),
        (Some(r"C:\Program Files\Foobar\u.exe"), false),
        (Some(r"C:\Program Files\Browser\b.exe"), false),
        (None, true),
    ] {
        assert_eq!(at_work(file, &folders), works, "{file:?}");
    }
}

#[test]
fn what_the_end_means() {
    let end = |code| Ended {
        code: Some(code),
        stopped: false,
    };
    for (code, waits, restart) in [
        (0, false, false),
        (3010, false, true),
        (1641, false, true),
        (0, true, true),
        (1, false, false),
    ] {
        let found = judge("Foo", false, waits, end(code));
        assert_eq!(found, Verdict::Gone { restart });
    }
    for (code, words, no) in [
        (1602, "cancelled", true),
        (1223, "cancelled", true),
        (NOT_STARTED | 1223, "cancelled", true),
        (1618, "Another installation", false),
        (1605, "cannot find", false),
        (NOT_STARTED | 2, "could not be started", false),
        (0, "Foo is still installed", false),
        (7, "code 7", false),
        (0x8007_0005, "0x80070005", false),
    ] {
        let Verdict::Still { why, cancelled } = judge("Foo", true, false, end(code)) else {
            panic!("{code}");
        };
        assert!(why.contains(words) && cancelled == no, "{code}: {why}");
    }
    let stopped = Ended {
        code: None,
        stopped: true,
    };
    let there = judge("Foo", true, false, stopped);
    assert!(matches!(
        there,
        Verdict::Still {
            cancelled: true,
            ..
        }
    ));
    let gone = judge("Foo", false, false, stopped);
    assert!(matches!(gone, Verdict::Gone { .. }));
}

#[test]
fn product_codes() {
    assert!(is_guid("{90160000-008C-0000-1000-0000000FF1CE}"));
    for bad in [
        "",
        "{}",
        "90160000-008C-0000-1000-0000000FF1CE",
        "{90160000-008C-0000-1000-0000000FF1CE} /qn",
        "{90160000-008C-0000-1000-0000000FF1C }",
        "{9016000-0008C-0000-1000-0000000FF1CE}",
    ] {
        assert!(!is_guid(bad), "{bad}");
    }
}

#[test]
fn what_has_no_uninstaller_is_not_run() {
    let desk = Desk::read().unwrap();
    let mut app = app(Origin::User, "TaskControlTest none", None);
    for how in [How::Missing, How::Refused("x"), How::Msi("{x} /qn".into())] {
        app.how = how;
        assert!(uninstall(&desk, &app, &AtomicBool::new(false)).is_err());
    }
}

/// The helper has the rights of the user of the desktop, and touches only what it is told.
#[test]
fn the_helper_forgets_keys_and_values_of_the_user() {
    let lab = Lab::new("forget");
    let mut desk = Desk::read().unwrap();
    if lab.hive != Hive::User(desk.sid.clone()) {
        return; // we run as somebody else here
    }
    // With our own rights, less those of an administrator: a program from the Store has its own view
    // of the registry, and if the tests are run by one, a child of the shell does not see the key.
    let donors = std::mem::take(&mut desk.donors);
    let key = lab.key("app");
    reg::set_text(Root::User, &key, "a b", "x").unwrap();
    reg::set_text(Root::User, &key, "", "x").unwrap();
    for (name, left) in [("a b", 1), ("", 0)] {
        let (_, helper) = start_helper(&desk, &[FORGET, &hex(&key), &hex(name)]).unwrap();
        assert!(!crate::single::process_elevated(*helper));
        assert_eq!(wait(&helper, Duration::from_secs(30)), Some(0));
        assert_eq!(reg::values(Root::User, &key).unwrap().len(), left);
    }
    let (_, helper) = start_helper(&desk, &[FORGET, &hex(&key)]).unwrap();
    assert_eq!(wait(&helper, Duration::from_secs(30)), Some(0));
    assert!(!reg::exists(Root::User, &key).unwrap());
    assert!(reg::exists(Root::User, &lab.top).unwrap());
    // As anybody else it never begins.
    let other = Desk {
        sid: "S-1-5-21-1-2-3-4".into(),
        donors,
    };
    let refused = start_helper(&other, &[FORGET, &hex(&lab.top)]);
    assert!(refused.is_err_and(|e| e.contains("as the user")));
    assert!(reg::exists(Root::User, &lab.top).unwrap());
}

/// PF 6, the reading half.
#[test]
fn packages_of_a_user_can_be_asked_for() {
    let mut app = app(Origin::Store, "No.Such_1.0.0.0_x64__abc", None);
    app.how = How::Package("No.Such_1.0.0.0_x64__abc".into());
    assert_eq!(is_listed(&Desk::read().unwrap(), &app), Ok(false));
}

/// Only reads.
#[test]
fn the_entries_of_this_pc_are_what_they_were() {
    let desk = Desk::read().unwrap();
    for app in list::registry(&desk).unwrap() {
        let (now, then) = (listed(&desk, &app), listed(&desk, &app));
        let now = now.unwrap_or_else(|e| panic!("{e}"));
        assert!(!now.entry.is_empty() && now.is_still(&then.unwrap()));
        assert!(!now.is_still(&Listed {
            entry: "x".into(),
            ..now.clone()
        }));
        assert!(now.gone || app.how != How::Missing);
    }
    let none = app(Origin::Machine, "No such app", None);
    assert_eq!(listed(&desk, &none), Ok(Listed::default()));
}

// ----- Only on GitHub -----

#[test]
#[ignore = "needs administrator rights"]
fn admin_an_elevated_helper_refuses() {
    if !is_elevated() {
        return;
    }
    let never: Execute = &|_| panic!("it was run");
    let args = |a: &str| Some(OsString::from(a));
    let lab = Lab::new("elevated");
    let run = job_with(RUN, args("u"), args(&hex("notepad.exe")), never);
    assert_eq!(run, refused());
    assert_eq!(job_with(PACKAGE, args(&hex("x")), None, never), refused());
    let forget = job_with(FORGET, args(&hex(&lab.top)), None, never);
    assert_eq!(forget, refused());
    assert!(reg::exists(Root::User, &lab.top).unwrap());
}

/// Not a test of its own: a planted uninstaller. The first copies itself to `Temp` and ends, and the
/// copy removes the entry, as many real ones do.
#[test]
#[ignore = "started by other tests"]
fn planted() {
    let args: Vec<_> = std::env::args().collect();
    let Some(at) = args.iter().position(|a| a == "planted") else {
        return;
    };
    let (step, dir, key) = (&args[at + 1], Path::new(&args[at + 2]), &args[at + 3]);
    let log = |text: String| {
        let file = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(dir.join("log"));
        std::io::Write::write_all(&mut file.unwrap(), text.as_bytes()).unwrap();
    };
    log(format!("{step} {}\n", is_elevated()));
    if step == "first" {
        let copy = dir.join("Temp").join("copy.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();
        let mut next = std::process::Command::new(copy);
        next.args(&args[1..at])
            .args(["planted", "copy"])
            .arg(dir)
            .arg(key);
        next.spawn().unwrap();
        std::process::exit(5);
    }
    std::thread::sleep(Duration::from_secs(1));
    if key != "keep" {
        let key = format!(r"{ENTRIES}\{}", key.replace('?', " "));
        keys::delete(&Hive::User(user_sid().unwrap()), &key).unwrap();
    }
    log("end\n".into());
    std::process::exit(0);
}

/// An entry of the test in the list of this user, gone at the end.
struct Entry(App, String);

impl Entry {
    fn new(dir: &Dir, name: &str, removes: bool) -> Entry {
        let name = format!("TaskControlTest {name} {}", std::process::id());
        let folder = dir.folder("app");
        dir.folder("Temp");
        let exe = folder.join("uninstall.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        let mut app = app(Origin::User, &name, Some(folder));
        let key = if removes {
            name.replace(' ', "?")
        } else {
            "keep".into()
        };
        app.how = How::Command(format!(
            "\"{}\" --exact uninstall::run::tests::planted --ignored --nocapture planted first \"{}\" \"{key}\"",
            exe.display(),
            dir.0.display(),
        ));
        let key = format!(r"{ENTRIES}\{name}");
        reg::create(Root::User, &key, true).unwrap();
        reg::set_text(Root::User, &key, "DisplayName", &name).unwrap();
        Entry(app, key)
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        let _ = keys::delete(&Hive::User(user_sid().unwrap()), &self.1);
    }
}

#[test]
#[ignore = "puts an entry in the list of apps"]
fn admin_a_planted_uninstaller_is_run_and_waited_for() {
    if !on_github() {
        return;
    }
    let dir = Dir::new("planted");
    let entry = Entry::new(&dir, "runs", true);
    let desk = Desk::read().unwrap();
    assert!(is_listed(&desk, &entry.0).unwrap());
    let ended = uninstall(&desk, &entry.0, &AtomicBool::new(false)).unwrap();
    // Both ran without administrator rights, and the copy was waited for.
    let log = std::fs::read_to_string(dir.0.join("log")).unwrap();
    assert_eq!(log, "first false\ncopy false\nend\n");
    let want = Ended {
        code: Some(5),
        stopped: false,
    };
    assert_eq!(ended, want);
    let found = verdict(&desk, &entry.0, ended).unwrap();
    assert_eq!(found, Verdict::Gone { restart: false });
}

#[test]
#[ignore = "puts an entry in the list of apps"]
fn admin_an_uninstaller_that_leaves_its_entry() {
    if !on_github() {
        return;
    }
    let dir = Dir::new("leaves");
    let entry = Entry::new(&dir, "stays", false);
    let desk = Desk::read().unwrap();
    let ended = uninstall(&desk, &entry.0, &AtomicBool::new(false)).unwrap();
    let found = verdict(&desk, &entry.0, ended).unwrap();
    let Verdict::Still { why, cancelled } = found else {
        panic!("{found:?}");
    };
    assert!(why.contains("code 5") && !cancelled);
    let command = |c: &str| reg::set_text(Root::User, &entry.1, "UninstallString", c).unwrap();
    let How::Command(uninstaller) = &entry.0.how else {
        unreachable!()
    };
    command(uninstaller);
    let before = listed(&desk, &entry.0).unwrap();
    assert!(!before.is_left());
    // Its uninstaller is gone: then the entry is only a leftover.
    std::fs::remove_file(dir.0.join("app/uninstall.exe")).unwrap();
    let found = verdict(&desk, &entry.0, ended).unwrap();
    assert!(matches!(found, Verdict::Gone { .. }));
    let left = listed(&desk, &entry.0).unwrap();
    assert!(left.is_left() && before.is_still(&left));
    assert!(!left.is_still(&before), "it is installed again");

    // One of the machine asks. Nobody may answer here, so the helper stops before the question.
    let dir = Dir::new("asks");
    let entry = Entry::new(&dir, "asks", true);
    let mut app = entry.0.clone();
    app.origin = Origin::Machine;
    let ended = uninstall(&desk, &app, &AtomicBool::new(false)).unwrap();
    assert_eq!(ended.code, Some(NOT_STARTED | 1223));
    assert!(!dir.0.join("log").exists());
    // The user does not wait.
    let ended = uninstall(&desk, &app, &AtomicBool::new(true)).unwrap();
    assert!(ended.stopped);
}

/// PF 1, by the user: Windows asks twice whether this program may make changes. Say No to the first
/// question and Yes to the second. The planted uninstaller changes nothing.
#[test]
#[ignore = "asks the user for administrator rights"]
fn pc_uac_question() {
    let dir = Dir::new("question");
    dir.folder("Temp");
    let exe = std::env::current_exe().unwrap();
    let command = format!(
        "\"{}\" --exact uninstall::run::tests::planted --ignored --nocapture planted copy \"{}\" keep",
        exe.display(),
        dir.0.display(),
    );
    let desk = Desk::read().unwrap();
    for yes in [false, true] {
        println!("Say {}.", if yes { "Yes" } else { "No" });
        let job = [RUN, "m", &hex(&command), "may-ask"];
        let (pid, helper) = start_helper(&desk, &job).unwrap();
        let mut tree = Tree::default();
        tree.all.insert(pid, (started(&helper).unwrap(), None));
        let mut snap = Snapshot::default();
        let mut most = 0;
        let code = loop {
            snap.take().unwrap();
            most = most.max(tree.grow(snap.procs(), snap.time()).len());
            if let Some(code) = wait(&helper, LOOK) {
                break code;
            }
        };
        let log = std::fs::read_to_string(dir.0.join("log")).unwrap_or_default();
        println!("code {code:#x}, at most {most} processes, log {log:?}");
        if yes {
            // Seen as a child of the helper, with its exit code, and elevated.
            assert!(code == 0 && most >= 2 && log.starts_with("copy true"));
        } else {
            assert!(code == NOT_STARTED | 1223 && log.is_empty());
        }
    }
}

/// Windows drops what is behind `PackageManager` when the last thread is done with COM, while the
/// `windows` crate keeps a pointer to it.
#[test]
fn packages_can_be_asked_for_again() {
    let desk = Desk::read().unwrap();
    let mut app = app(Origin::Store, "No.Such_1.0.0.0_x64__abc", None);
    app.how = How::Package("No.Such_1.0.0.0_x64__abc".into());
    for _ in 0..5 {
        let (desk, app) = (desk.clone(), app.clone());
        let ask = move || {
            let _com = startup::Com::start();
            is_listed(&desk, &app)
        };
        assert_eq!(std::thread::spawn(ask).join().unwrap(), Ok(false));
        std::thread::sleep(Duration::from_millis(50));
    }
}
