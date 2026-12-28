use std::time::{Duration, Instant};

use super::*;
use crate::single::is_elevated;

/// As in every PC with Windows 10 or newer: 10 steps in a us.
const FREQ: i64 = 10_000_000;
const US: i64 = 10;

fn event(begin: i64, routine: u64) -> Vec<u8> {
    let mut v = begin.to_le_bytes().to_vec();
    v.extend(routine.to_le_bytes());
    v
}

/// An event of an interrupt or a DPC that ended at `end` on processor `cpu`.
fn hear(s: &etw::Shared<Dpc>, opcode: u8, cpu: u16, end: i64, data: &[u8]) {
    let mut data = data.to_vec();
    let mut rec = EVENT_RECORD::default();
    rec.EventHeader.ProviderId = PERF_INFO;
    rec.EventHeader.EventDescriptor.Opcode = opcode;
    rec.EventHeader.TimeStamp = end;
    rec.EventHeader.Flags = EVENT_HEADER_FLAG_PROCESSOR_INDEX as u16;
    rec.BufferContext.Anonymous.ProcessorIndex = cpu;
    rec.UserData = data.as_mut_ptr().cast();
    rec.UserDataLength = data.len() as u16;
    rec.UserContext = std::ptr::from_ref(s).cast_mut().cast();
    unsafe { etw::on_event::<Dpc>(&mut rec) };
}

fn heard() -> etw::Shared<Dpc> {
    let mut s = etw::Shared::<Dpc>::new();
    s.extra.freq = FREQ;
    s
}

fn load(s: &etw::Shared<Dpc>, routine: u64) -> Option<Load> {
    lock(&s.extra.turns).by_routine.get(&routine).copied()
}

#[test]
fn events_are_read() {
    let e = event(5000, 0xFFFF_F800_1234_5678);
    for opcode in 66..=69 {
        assert_eq!(
            parse(&PERF_INFO, opcode, &e),
            Some((5000, 0xFFFF_F800_1234_5678))
        );
    }
    assert_eq!(parse(&PERF_INFO, 65, &e), None);
    assert_eq!(parse(&PERF_INFO, 70, &e), None);
    assert_eq!(parse(&GUID::zeroed(), 68, &e), None);
    for len in 0..16 {
        assert_eq!(parse(&PERF_INFO, 68, &e[..len]), None, "{len}");
    }
}

#[test]
fn turns_add_up_and_wrong_times_do_not() {
    let s = heard();
    let begin = 1_000_000;
    hear(&s, 68, 0, begin + 300 * US, &event(begin, 1));
    let begin = 2_000_000;
    hear(&s, 69, 3, begin + 1000 * US, &event(begin, 1));
    let want = Load {
        long: 1,
        longest_us: 1000,
        total_us: 1300,
    };
    assert_eq!(load(&s, 1), Some(want));
    // Begun after its end, without a begin, or longer than Windows would live.
    hear(&s, 68, 0, 5_000_000, &event(5_000_001, 2));
    hear(&s, 68, 0, 5_000_000, &event(0, 2));
    hear(&s, 68, 0, 5_000_000 + 11 * FREQ, &event(5_000_000, 2));
    hear(&s, 68, 0, 5_000_000, &[1, 2, 3]);
    assert_eq!(load(&s, 2), None);
    assert_eq!(lock(&s.extra.turns).kinds, [0, 0, 4, 1]);
}

/// Else the driver of the network card would be accused of what the graphics card did.
#[test]
fn an_interrupted_driver_is_not_blamed() {
    let s = heard();
    let t = 1_000_000;
    // A DPC of 1.2 ms, in which two interrupts took 0.5 ms each, one of them with another inside.
    hear(&s, 67, 0, t + 150 * US, &event(t + 100 * US, 12));
    hear(&s, 67, 0, t + 550 * US, &event(t + 50 * US, 11));
    hear(&s, 67, 0, t + 1100 * US, &event(t + 600 * US, 11));
    // At the same time on another processor, which has nothing to do with it.
    hear(&s, 67, 1, t + 1150 * US, &event(t + 100 * US, 13));
    hear(&s, 68, 0, t + 1200 * US, &event(t, 10));
    let us = |routine| load(&s, routine).unwrap().longest_us;
    assert_eq!((us(10), us(11), us(12), us(13)), (200, 500, 50, 1050));
    assert_eq!(load(&s, 10).unwrap().long, 0);
    // What came before it is not taken off the next one.
    hear(&s, 68, 0, t + 3200 * US, &event(t + 1200 * US, 10));
    assert_eq!(us(10), 2000);
}

#[test]
fn what_is_kept_has_an_end() {
    let mut turns = Turns::default();
    for i in 1..20_000i64 {
        turns.add(2, i as u64, i * 100, i * 100 + 50, FREQ);
    }
    assert_eq!(turns.by_routine.len(), MOST_ROUTINES);
    assert_eq!(turns.cpus.len(), 3);
    assert!(turns.cpus[2].len() <= KEPT);
}

fn module(base: u64, size: u64, name: &str) -> Module {
    Module {
        base,
        size,
        path: format!(r"\SystemRoot\System32\drivers\{name}.sys"),
    }
}

#[test]
fn code_belongs_to_a_driver_only_when_that_is_sure() {
    let before = [module(1000, 100, "a"), module(2000, 100, "b")];
    let name = |after: &[Module], routine| {
        let path = owner(&before, after, routine)?;
        Some(path.rsplit('\\').next().unwrap().to_string())
    };
    let same = before.clone();
    assert_eq!(name(&same, 1000).as_deref(), Some("a.sys"));
    assert_eq!(name(&same, 1099).as_deref(), Some("a.sys"));
    // Below the first one, between two and above the last one there is nobody to blame.
    for routine in [0, 999, 1100, 1999, 2100, u64::MAX] {
        assert_eq!(name(&same, routine), None, "{routine}");
    }
    // One that came or went during the check is known, unless another took its place.
    assert_eq!(name(&[], 1050).as_deref(), Some("a.sys"));
    assert_eq!(
        name(&[module(3000, 10, "c")], 3001).as_deref(),
        Some("c.sys")
    );
    assert_eq!(name(&[module(1040, 100, "c")], 1050), None);
}

#[test]
fn the_list_of_windows_is_read() {
    let mut data = vec![0u8; 8 + 3 * MODULE];
    data[0] = 3;
    let mut put = |i: usize, base: u64, size: u32, path: &str| {
        let m = &mut data[8 + i * MODULE..][..MODULE];
        m[16..24].copy_from_slice(&base.to_le_bytes());
        m[24..28].copy_from_slice(&size.to_le_bytes());
        m[40..40 + path.len()].copy_from_slice(path.as_bytes());
    };
    put(0, 1000, 100, r"\SystemRoot\System32\drivers\a.sys");
    put(1, 0, 100, "hidden"); // no rights
    put(2, 2000, 100, r"\SystemRoot\System32\drivers\b.sys");
    let want = [module(1000, 100, "a"), module(2000, 100, "b")];
    assert_eq!(parse_modules(&data), want);
    // Cut off, or with a count that is wrong.
    assert_eq!(parse_modules(&data[..8 + MODULE]), want[..1]);
    data[0] = 200;
    assert_eq!(parse_modules(&data), want);
    assert_eq!(parse_modules(&[]), []);
    // The real one: addresses only for administrators.
    if !is_elevated() {
        assert_eq!(modules(), []);
    }
}

fn facts_of(path: &str) -> Facts {
    let (sign, company, signer) = match path.rsplit('\\').next().unwrap() {
        "nvlddmkm.sys" => (
            Sign::Valid,
            "NVIDIA Corporation",
            "Microsoft Windows Hardware Compatibility Publisher",
        ),
        "odd.sys" => (Sign::Bad, "Microsoft Corporation", ""),
        _ => (Sign::Valid, "", "Somebody"),
    };
    Facts {
        sign,
        company: company.into(),
        signer: signer.into(),
        ..Facts::default()
    }
}

/// The result of a check in which these drivers had turns of these lengths in us.
fn result(all: &[(&str, u64, &[i64])], lost: u32) -> Found {
    let mut turns = Turns::default();
    let mut t = 1_000_000;
    let mut modules = Vec::new();
    for (name, base, lengths) in all {
        if !name.is_empty() {
            modules.push(module(*base, 100, name));
        }
        for (i, us) in lengths.iter().enumerate() {
            // Two routines of each driver.
            turns.add(0, base + i as u64 % 2, t, t + us * US, FREQ);
            t += us * US + 10;
        }
    }
    found(
        1_800_000_000,
        30,
        &by_driver(&turns, &modules, &modules),
        lost,
        facts_of,
    )
}

#[test]
fn only_a_driver_that_took_long_is_named() {
    let f = result(
        &[("ndis", 1000, &[40, 60]), ("nvlddmkm", 2000, &[999, 300])],
        0,
    );
    assert_eq!(f.drivers, []);
    assert_eq!(f.longest_us, 999);
    assert_eq!(f.title(), "No driver held up the PC in these 30 seconds.");
    // With gaps nobody can say that there was none.
    let f = result(&[("ndis", 1000, &[40])], 12);
    assert!(
        f.title().contains("some moments are missing"),
        "{}",
        f.title()
    );

    let f = result(
        &[
            ("ndis", 1000, &[1000]),
            ("nvlddmkm", 2000, &[1200, 3200, 1500, 20]),
            ("odd", 3000, &[2000, 2000]),
            ("", 9000, &[1100]),
            ("short", 5000, &[900]),
        ],
        0,
    );
    let names: Vec<_> = f.drivers.iter().map(Driver::name).collect();
    // A signature that does not hold proves no maker.
    let want = [
        "nvlddmkm.sys (NVIDIA Corporation)",
        "odd.sys",
        "A driver that could not be named",
    ];
    assert_eq!(names, want);
    assert_eq!(
        f.title(),
        "nvlddmkm.sys (NVIDIA Corporation) held up a processor 3 times, for up to 3.2 ms."
    );
    assert_eq!(f.drivers[0].total_us, 5920);
    assert!(f.drivers[0]
        .path
        .ends_with(r"\System32\drivers\nvlddmkm.sys"));
    assert!(!f.drivers[0].path.contains("SystemRoot"));
    assert!(f.more()[0].starts_with("odd.sys: 2 times, up to 2.0 ms"));
    let one = result(&[("ndis", 1000, &[1000])], 0).drivers.remove(0);
    assert_eq!(
        one.words(),
        "ndis.sys (Somebody) held up a processor once, for 1.0 ms"
    );
    assert!(one.note().contains("network adapter"));
    assert_eq!(f.drivers[0].note(), "");
}

#[test]
fn once_is_no_proof() {
    let f = result(&[("nvlddmkm", 2000, &[1200])], 0);
    assert!(
        f.more().iter().any(|l| l.contains("rare")),
        "{:?}",
        f.more()
    );
    let f = result(&[("nvlddmkm", 2000, &[1200; 20])], 0);
    assert_eq!(f.more(), Vec::<String>::new());
    let f = result(&[("wdf01000", 2000, &[1200; 20])], 3);
    let more = f.more();
    assert!(
        more[0].contains("one of them") && more[1].contains("missing"),
        "{more:?}"
    );
}

#[test]
fn the_result_is_kept_as_an_event() {
    let many = [
        ("nvlddmkm", 2000, &[3200i64; 4][..]),
        ("a", 3000, &[2000]),
        ("b", 4000, &[1500]),
        ("c", 5000, &[1400]),
    ];
    let e = result(&many, 0).event();
    assert_eq!((e.kind, e.n, e.until - e.t), (Kind::Stutter, 1, 30));
    assert!(
        e.subject
            .starts_with("nvlddmkm.sys (NVIDIA Corporation) held up"),
        "{}",
        e.subject
    );
    assert!(
        e.detail.contains("b.sys") && !e.detail.contains("c.sys"),
        "{}",
        e.detail
    );
    assert!(e.detail.lines().all(|l| l.contains(": ")), "{}", e.detail);
    let none = result(&[("a", 3000, &[20])], 0).event();
    assert_eq!(none.subject, "No driver held up the PC in these 30 seconds");
}

#[test]
fn the_event_is_the_same_in_every_language() {
    let named = result(&[("a", 2000, &[3200i64; 4][..]), ("b", 3000, &[1500])], 0);
    let mut unnamed = named.clone();
    for d in &mut unnamed.drivers {
        (d.file, d.path) = Default::default();
    }
    let none = result(&[("a", 3000, &[20])], 0);
    let missing = result(&[("a", 3000, &[20])], 5);
    for f in [named, unnamed, none, missing] {
        events::stored_lines(|| {
            let e = f.event();
            format!("{}\n{}", e.subject, e.detail)
        });
    }
}

#[test]
fn why_it_did_not_start() {
    let e = |code: windows::Win32::Foundation::WIN32_ERROR| windows::core::Error::from(code);
    assert_eq!(why_not(e(ERROR_ACCESS_DENIED), &[]), NO_RIGHTS);
    let running = [
        "TaskControl-Kernel".to_string(),
        "NT Kernel Logger".into(),
        "Tool".into(),
    ];
    let why = why_not(e(ERROR_NO_SYSTEM_RESOURCES), &running);
    assert!(
        why.ends_with("These run now: NT Kernel Logger, Tool."),
        "{why}"
    );
    // Windows gives this list to everybody or not at all; it must not fail.
    let _ = etw::system_loggers();
}

fn until(what: &str, limit: Duration, done: impl Fn() -> bool) {
    let begin = Instant::now();
    while !done() {
        assert!(begin.elapsed() < limit, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Without rights the check says so. It starts no session and needs no writer.
#[test]
fn without_rights_it_says_so() {
    if is_elevated() {
        return;
    }
    let s = Shared::new(None);
    assert!(start(&s));
    let over = || !matches!(*lock(&s.stutter), State::Running { .. });
    until("the end of the check", Duration::from_secs(5), over);
    assert_eq!(*lock(&s.stutter), State::Failed(NO_RIGHTS.into()));
    cancel(&s); // nothing to stop
    assert_eq!(*lock(&s.stutter), State::Failed(NO_RIGHTS.into()));
    stop(&s);
}

// ----- With administrator rights: cargo test --lib admin_ -- --ignored --test-threads=1 -----

#[test]
#[ignore = "needs admin"]
fn admin_drivers_have_addresses() {
    let _ = crate::single::enable_debug_privilege();
    let all = modules();
    println!("{} drivers, first {:?}", all.len(), all.first());
    assert!(all.len() > 20);
    assert!(all
        .iter()
        .any(|m| m.path.to_lowercase().ends_with("ntoskrnl.exe")));
    // In the upper half, where the kernel is, and no two in the same place.
    assert!(all.iter().all(|m| m.base >> 47 != 0 && m.size > 0));
    for m in &all {
        assert_eq!(
            owner(&all, &all, m.base + m.size - 1),
            Some(m.path.as_str())
        );
    }
}

#[test]
#[ignore = "needs admin"]
fn admin_stutter_finds_dpcs() {
    let _ = crate::single::enable_debug_privilege();
    let before = modules();
    let trace = Trace::<Dpc>::start().unwrap();
    std::thread::sleep(Duration::from_secs(5));
    let lost = trace.lost();
    let turns = std::mem::take(&mut *lock(&trace.extra().turns));
    drop(trace);
    let all = by_driver(&turns, &before, &modules());
    println!("{:?}, lost {lost:?}", turns.kinds);
    all.iter().take(10).for_each(|d| println!("{d:?}"));
    // A PC with nothing to do has had as few as 77.
    assert!(turns.kinds.iter().sum::<u32>() > 20, "{:?}", turns.kinds);
    assert_eq!(lost, Some(0));
    // The clock of the begin is that of the end, or nothing would be left or all would take long.
    assert!(all
        .iter()
        .any(|d| d.1.total_us > 0 && d.1.longest_us < 100_000));
    // Nearly all code has an owner.
    let count =
        |all: &mut dyn Iterator<Item = &(String, Load)>| all.map(|d| d.1.total_us).sum::<u64>();
    let unknown = count(&mut all.iter().filter(|d| d.0.is_empty()));
    assert!(unknown * 10 <= count(&mut all.iter()), "{unknown}");
}

/// The end of the program ends the session, wherever the check is.
#[test]
#[ignore = "needs admin"]
fn admin_the_end_of_the_program_ends_the_check() {
    let _ = crate::single::enable_debug_privilege();
    let runs = || {
        etw::system_loggers()
            .iter()
            .any(|n| n == "TaskControl-Test-Stutter")
    };
    let s = Shared::new(None);
    assert!(start(&s));
    assert!(!start(&s), "a second one at the same time");
    until("the session", Duration::from_secs(10), runs);
    // Stopped and at once started again: the new one waits for the old session to be gone.
    cancel(&s);
    assert_eq!(*lock(&s.stutter), State::Idle);
    assert!(start(&s));
    std::thread::sleep(Duration::from_secs(2));
    assert!(runs() && matches!(*lock(&s.stutter), State::Running { .. }));
    s.end();
    stop(&s);
    assert!(!runs());
    assert_eq!(*lock(&s.stutter), State::Idle);
}
