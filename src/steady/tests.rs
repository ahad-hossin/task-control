use windows::Win32::System::Threading::NORMAL_PRIORITY_CLASS;

use super::*;

fn calm() -> Seen {
    Seen {
        cpu: 0.2,
        ready: 0.0,
        late: false,
        memory: Memory {
            total: 32 << 30,
            free: 8 << 30,
            commit: 9 << 30,
        },
        disk_us: 0,
    }
}

#[test]
fn busy_is_not_overloaded() {
    let game = Seen {
        cpu: 1.0,
        ready: 1.5,
        ..calm()
    };
    assert_eq!(game.trouble(false), None);
    let choked = Seen { ready: 6.0, ..game };
    assert_eq!(choked.trouble(false), Some(Cause::Cpu));
    // A program that is ahead of everybody leaves no long queue, but ours are late.
    let ahead = Seen { late: true, ..game };
    assert_eq!(ahead.trouble(false), Some(Cause::Cpu));
    // Late without a load is our own fault.
    let slow = Seen {
        late: true,
        ..calm()
    };
    assert_eq!(slow.trouble(false), None);
    let disk = Seen {
        disk_us: 700_000,
        ..calm()
    };
    assert_eq!(disk.trouble(false), Some(Cause::Disk));
    let mut full = Seen {
        disk_us: 700_000,
        ..choked
    };
    full.memory.free = 300 * MB;
    assert_eq!(full.trouble(false), Some(Cause::Memory));
    // Promises run out before the memory does.
    let mut promised = calm();
    promised.memory.commit = 100 * MB;
    assert_eq!(promised.trouble(false), Some(Cause::Memory));
}

#[test]
fn the_mode_comes_after_five_seconds_and_goes_after_fifteen() {
    let bad = Seen {
        cpu: 1.0,
        ready: 9.0,
        ..calm()
    };
    let between = Seen {
        cpu: 0.92,
        ready: 3.0,
        ..calm()
    };
    let mut g = Gauge::default();
    let mut run = |seen: &Seen, n: usize| (0..n).map(|_| g.step(seen)).last().unwrap();
    assert_eq!(run(&bad, 4), None);
    assert_eq!(run(&calm(), 1), None);
    assert_eq!(run(&bad, 4), None, "counted from the start");
    assert_eq!(run(&bad, 1), Some(Cause::Cpu));
    // Neither good nor bad changes nothing, whatever is on.
    assert_eq!(run(&between, 60), Some(Cause::Cpu));
    assert_eq!(run(&calm(), 14), Some(Cause::Cpu));
    assert_eq!(run(&bad, 1), Some(Cause::Cpu));
    assert_eq!(run(&calm(), 15), None);
    assert_eq!(run(&between, 60), None);
}

/// Keeps this process, and what it starts from now on, on two processors.
pub fn two_processors() {
    use windows::Win32::System::Threading::{GetProcessAffinityMask, SetProcessAffinityMask};
    let (mut own, mut all) = (0, 0);
    unsafe {
        GetProcessAffinityMask(GetCurrentProcess(), &mut own, &mut all).unwrap();
        let top = 63 - all.leading_zeros();
        SetProcessAffinityMask(GetCurrentProcess(), all & (3 << (top - 1))).unwrap();
    }
}

/// A program that uses up the processors it may run on, until this is dropped or for 40 s.
pub struct Load(std::process::Child);

impl Load {
    pub fn start(high: bool) -> Load {
        use std::os::windows::process::CommandExt;
        // Not ours: GitHub starts everything below normal, and such programs do not count.
        let class = match high {
            true => HIGH_PRIORITY_CLASS,
            false => NORMAL_PRIORITY_CLASS,
        };
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "steady::tests::burn", "--ignored"])
            .env("TC_BURN", "8")
            .creation_flags(class.0)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(500));
        Load(child)
    }
}

impl Drop for Load {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "only as the child of another test"]
fn burn() {
    let Some(n) = std::env::var("TC_BURN").ok().and_then(|n| n.parse().ok()) else {
        return;
    };
    let until = std::time::Instant::now() + Duration::from_secs(40);
    let spin = move || while std::time::Instant::now() < until {};
    let all: Vec<_> = (0..n).map(|_: u32| std::thread::spawn(spin)).collect();
    all.into_iter().for_each(|t| t.join().unwrap());
}

fn round() -> Round {
    Round {
        shared: Shared::new(None),
        gauge: Gauge::default(),
        hang: hang::Pulse::new(Owned::default()),
        times: None,
        ticks: (0, 0),
        spare: 0,
        ahead: 0,
        class: None,
    }
}

#[test]
fn a_calm_round_changes_nothing_and_a_lifted_class_comes_back() {
    let class = || unsafe { GetPriorityClass(GetCurrentProcess()) };
    let before = class();
    let mut r = round();
    r.go_ahead(true);
    r.go_ahead(true);
    assert_eq!(class(), HIGH_PRIORITY_CLASS.0);
    r.go_ahead(false);
    assert_eq!(class(), before);
    let begun = std::time::Instant::now();
    (0..100).for_each(|_| r.once());
    println!("a round takes {:?}", begun.elapsed() / 100);
    assert!((0.0..=1.0).contains(&r.cpu()));
}

/// The whole way on a machine that is really overloaded. Only GitHub's: here somebody works.
#[test]
#[ignore = "loads the whole PC, so it runs on GitHub only"]
fn admin_pressure_mode_comes_and_goes() {
    if std::env::var_os("GITHUB_ACTIONS").is_none() {
        println!("skipped");
        return;
    }
    let shared = Shared::new(None);
    let (tx, jobs) = channel();
    shared.sampler.set(tx).unwrap();
    let ctx = crate::sample::Ctx {
        shared: shared.clone(),
        cmds: jobs,
    };
    let sampler = crate::sample::spawn(ctx);
    let watch = watch(&shared).unwrap();
    let begun = std::time::Instant::now();
    let load: Vec<_> = (0..4).map(|_| Load::start(false)).collect();
    let mut own = round();
    let mut wait = |on: bool, most: u64| {
        let begun = std::time::Instant::now();
        while shared.steady.overloaded() != on {
            if own.times.is_none() || begun.elapsed().as_secs() > u64::from(own.spare) {
                own.spare = begun.elapsed().as_secs() as u32;
                let s = &shared.steady;
                let (ready, ticks) = (s.ready.load(Relaxed), s.ticks.load(Relaxed));
                let (at, cpu) = (own.spare, own.cpu());
                println!("{at} s: cpu {cpu:.2}, ready {ready}, ticks {ticks}");
            }
            assert!(
                begun.elapsed().as_secs() < most,
                "{on}: {:?}",
                shared.steady.cause()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    wait(true, 25);
    println!("on after {:?}", begun.elapsed());
    assert_eq!(shared.steady.cause(), Some(Cause::Cpu));
    let class = || unsafe { GetPriorityClass(GetCurrentProcess()) };
    assert_eq!(class(), HIGH_PRIORITY_CLASS.0);
    drop(load);
    let begun = std::time::Instant::now();
    wait(false, 60);
    println!("off after {:?}", begun.elapsed());
    drop(watch);
    let _ = shared
        .sampler
        .get()
        .unwrap()
        .send(crate::sample::SamplerCmd::Stop);
    sampler.join().unwrap();
}

/// Run it by its name: it says for the whole process where the log is.
#[test]
#[ignore = "takes 6 s"]
fn a_window_thread_that_hangs_leaves_a_line() {
    use windows::Win32::UI::WindowsAndMessaging::*;
    let dir = crate::recorder::test_dir("hang");
    crate::app::log_crashes(&dir);
    let shared = Shared::new(None);
    let theirs = shared.clone();
    let ui = std::thread::spawn(move || unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_NOACTIVATE,
            w!("STATIC"),
            None,
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        );
        theirs.ui_hwnd.store(hwnd.unwrap().0 as isize, Relaxed);
        let watch = watch(&theirs).unwrap();
        std::thread::sleep(Duration::from_secs(5));
        drop(watch);
    });
    ui.join().unwrap();
    let log = std::fs::read_to_string(dir.join("crash.log")).unwrap();
    println!("{log}");
    assert!(log.starts_with("hang ") && log.contains("no answer for 3 s"));
    assert!(log.contains("ntdll.dll+") && log.contains("taskcontrol"));
    let _ = std::fs::remove_dir_all(dir);
}
