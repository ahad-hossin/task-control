//! Efficiency mode and automatic rules, on programs that the tests have started.

use std::sync::atomic::Ordering::Relaxed;

use super::auto::{Auto, Held, Of, Then};
use super::*;
use crate::events::{self, store};
use crate::lang::{self, Lang};

const LOWER: Auto = Auto {
    of: Of::Cpu,
    limit: 2500,
    minutes: 10,
    then: Then::Lower,
};
/// What a process has: class and throttling.
type Has = (Option<Prio>, Option<bool>);
const USUAL: Has = (Some(Prio::Normal), None);
const SAVES: Has = (Some(Prio::Low), Some(true));

fn target(p: &Program, key: ProcKey) -> Target {
    Target::open(key, &app(&p.path), true, PROCESS_SET_INFORMATION).unwrap()
}

/// With the values a program usually has: it gets a low class from the test, as on GitHub.
fn start(p: &mut Program) -> ProcKey {
    let key = p.start();
    give(p, key, USUAL);
    key
}

fn give(p: &Program, key: ProcKey, (prio, slow): Has) {
    let t = target(p, key);
    t.set_class(prio.unwrap()).unwrap();
    t.set_throttle(slow).unwrap();
}

fn has(p: &Program, key: ProcKey) -> Has {
    let t = target(p, key);
    (t.class(), t.throttle())
}

/// The table `held`: process ID, class and throttling.
fn rows(w: &Worker) -> Vec<(u32, i64, i64)> {
    let read = |c: &mut Connection| {
        let mut stmt = c.prepare("SELECT pid,prio,slow FROM held").unwrap();
        let all = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)));
        all.unwrap().collect::<rusqlite::Result<_>>().unwrap()
    };
    events::on_db(&w.shared, read).unwrap()
}

/// Number and lines of each event of a rule.
fn told(w: &Worker) -> Vec<(u32, String)> {
    let read = |c: &mut Connection| store::page(c, &store::Filter::default(), None, 9).unwrap();
    let all = events::on_db(&w.shared, read).unwrap().into_iter();
    all.map(|s| (s.ev.n, s.ev.detail)).collect()
}

fn act(w: &mut Worker, app: u32, on: bool) {
    let value = 3100;
    w.take(Job::AutoAct { app, on, value });
}

/// A worker with a history file in the folder of `p`, whose rules have been read.
fn begin(p: &Program) -> (Worker, impl FnOnce()) {
    let fake = Fake::default();
    *lock(&fake.found) = Some(Found::default());
    let (mut w, jobs, stop) = with_history(&p.dir, fake.api());
    until_loaded(&mut w, &jobs);
    (w, stop)
}

#[test]
fn throttling_is_read_set_and_taken_back() {
    let mut p = Program::new("throttle");
    let key = start(&mut p);
    let t = target(&p, key);
    assert_eq!(t.throttle(), None);
    for on in [Some(true), Some(false), Some(true), None] {
        t.set_throttle(on).unwrap();
        assert_eq!(t.throttle(), on);
        assert_eq!(glance(key, false).unwrap().slow, Some(on == Some(true)));
    }
}

#[test]
fn a_child_gets_the_low_class_but_not_the_throttling() {
    let mut p = Program::new("inherit");
    let exe = p.path.clone();
    let key = p.run(&exe, "tree 1");
    let below = |of: u32| {
        let mut snap = Snapshot::default();
        let procs = snap.take().unwrap();
        procs.iter().find(|p| p.parent == of).map(|p| p.key)
    };
    let first = has(&p, key).0;
    give(&p, key, SAVES);
    let begun = Instant::now();
    let child = loop {
        if let Some(child) = below(key.pid) {
            break child;
        }
        assert!(begun.elapsed() < Duration::from_secs(20));
        sleep(Duration::from_millis(5));
    };
    let got = has(&p, child);
    let last = Target::open(child, &app(&p.path), true, PROCESS_TERMINATE).unwrap();
    last.end().unwrap();
    println!("{got:?}");
    // It may have been started a moment before.
    assert!([SAVES.0, first].contains(&got.0), "{got:?}");
    assert_eq!(got.1, None);
}

#[test]
fn efficiency_on_and_off() {
    let mut p = Program::new("efficiency");
    let keys = [start(&mut p), start(&mut p), start(&mut p)];
    let [a, b, c] = keys;
    // Each has something else, and gets back just that.
    give(&p, b, (Some(Prio::BelowNormal), Some(false)));
    give(&p, c, SAVES);
    let before = keys.map(|k| has(&p, k));
    let (mut w, stop) = begin(&p);
    let app = see(&w.shared, &p.path, &keys);

    let r = do_job(&mut w, Job::Efficiency(app, true));
    assert_eq!((r.done, r.failed.len(), r.note), (2, 0, None));
    assert_eq!(keys.map(|k| has(&p, k)), [SAVES; 3]);
    assert!(state(&w.shared, app).efficiency);
    let mut held = rows(&w);
    held.sort_unstable();
    let mut want = vec![(a.pid, 2, 0), (b.pid, 1, 2)];
    want.sort_unstable();
    assert_eq!(held, want, "what had it already is not held");

    // A new process that got the low class from the one that started it.
    let new = start(&mut p);
    target(&p, new).set_class(Prio::Low).unwrap();
    w.take(Job::Started(vec![(new, app)]));
    see(&w.shared, &p.path, &[new]);
    assert_eq!(has(&p, new), SAVES);

    // A priority waits, also when it is taken away again.
    let r = do_job(&mut w, Job::Priority(app, Some(Prio::High)));
    assert!(r.note.unwrap().starts_with("This waits"));
    assert_eq!(has(&p, a), SAVES);
    assert_eq!(state(&w.shared, app).prio, Some(Prio::High));
    w.take(Job::Drifted(vec![(a, app)]));
    assert_eq!(has(&p, a), SAVES);
    do_job(&mut w, Job::Priority(app, None));
    assert_eq!(has(&p, a), SAVES);

    let r = do_job(&mut w, Job::Efficiency(app, false));
    assert_eq!((r.done, r.failed.len()), (3, 0));
    assert_eq!(keys.map(|k| has(&p, k)), before);
    assert_eq!(has(&p, new), USUAL);
    assert_eq!(rows(&w), []);
    assert_eq!(state(&w.shared, app), State::default());
    assert!(do_job(&mut w, Job::Efficiency(app, false)).note.is_some());
    stop();
}

#[test]
fn a_priority_of_the_user_comes_back_after_efficiency_mode() {
    let mut p = Program::new("both");
    let key = start(&mut p);
    let (mut w, stop) = begin(&p);
    let app = see(&w.shared, &p.path, &[key]);
    do_job(&mut w, Job::Priority(app, Some(Prio::AboveNormal)));
    do_job(&mut w, Job::Efficiency(app, true));
    assert_eq!(has(&p, key), SAVES);
    do_job(&mut w, Job::Efficiency(app, false));
    assert_eq!(has(&p, key), (Some(Prio::AboveNormal), None));
    // Taken away meanwhile: what it had before that rule.
    do_job(&mut w, Job::Efficiency(app, true));
    do_job(&mut w, Job::Priority(app, None));
    do_job(&mut w, Job::Efficiency(app, false));
    assert_eq!(has(&p, key), USUAL);
    stop();
}

#[test]
fn a_rule_stores_the_same_in_every_language() {
    let mut p = Program::new("speaks");
    let key = start(&mut p);
    let (mut w, stop) = begin(&p);
    let app = see(&w.shared, &p.path, &[key]);
    let mut all = Vec::new();
    for lang in [Lang::English, Lang::German, Lang::Spanish, Lang::Long] {
        lang::within(lang, || {
            do_job(&mut w, Job::Auto(app, Some(LOWER)));
            act(&mut w, app, true);
            act(&mut w, app, false);
        });
        all.push(told(&w).remove(0).1);
        store::clear(&w.shared);
    }
    assert!(all.iter().all(|a| *a == all[0]), "{all:?}");
    assert_eq!(all[0], events::stored_lines(|| all[0].clone()));
    assert_eq!(all[0].lines().count(), 5, "{}", all[0]);
    stop();
}

#[test]
fn a_rule_lowers_and_undoes() {
    let mut p = Program::new("lowers");
    let keys = [start(&mut p), start(&mut p)];
    target(&p, keys[1]).set_class(Prio::AboveNormal).unwrap();
    let before = keys.map(|k| has(&p, k));
    let lower = (Some(Prio::BelowNormal), None);
    let (mut w, stop) = begin(&p);
    let app = see(&w.shared, &p.path, &keys);
    act(&mut w, app, true);
    assert_eq!(keys.map(|k| has(&p, k)), before, "without a rule");

    let r = do_job(&mut w, Job::Auto(app, Some(LOWER)));
    assert!(r.failed.is_empty() && r.note.is_none());
    assert_eq!(state(&w.shared, app).auto, Some(LOWER));
    assert_eq!(keys.map(|k| has(&p, k)), before, "nothing before it acts");
    act(&mut w, app, true);
    act(&mut w, app, true);
    assert_eq!(keys.map(|k| has(&p, k)), [lower; 2]);
    assert_eq!(state(&w.shared, app).acting.unwrap().value, 3100);
    assert_eq!(rows(&w).len(), 2);
    // One that starts meanwhile, with the class of the one that has started it.
    let new = start(&mut p);
    target(&p, new).set_class(Prio::BelowNormal).unwrap();
    w.take(Job::Started(vec![(new, app)]));
    // It lowers itself further: that is within the rule.
    target(&p, keys[0]).set_class(Prio::Low).unwrap();
    assert!(state(&w.shared, app).want().fits(4));
    act(&mut w, app, false);
    assert_eq!(keys.map(|k| has(&p, k)), before);
    assert_eq!(has(&p, new), USUAL);
    assert_eq!((rows(&w), state(&w.shared, app).acting), (vec![], None));
    let told_now = told(&w);
    let text = "Rule: When CPU is over 25% for 10 minutes, lower its priority\nMeasured: 31%\n\
                Did: Lowered the priority of 2 processes\nEnded: It was back under the limit\n\
                Undone: 3 processes as before";
    assert_eq!(told_now, [(1, text.into())]);

    // Efficiency mode by hand outlasts the rule.
    act(&mut w, app, true);
    do_job(&mut w, Job::Efficiency(app, true));
    act(&mut w, app, false);
    assert_eq!(has(&p, keys[1]), SAVES);
    act(&mut w, app, true);
    do_job(&mut w, Job::Efficiency(app, false));
    assert_eq!(has(&p, keys[1]), lower);
    // Taken away while it acts.
    let r = do_job(&mut w, Job::Auto(app, None));
    assert!(r.failed.is_empty());
    assert_eq!(keys.map(|k| has(&p, k)), before);
    assert_eq!(state(&w.shared, app), State::default());

    // Paused, and at the end of the program.
    do_job(&mut w, Job::Auto(app, Some(LOWER)));
    act(&mut w, app, true);
    w.shared.paused.store(true, Relaxed);
    w.idle();
    assert_eq!(has(&p, keys[1]), before[1]);
    act(&mut w, app, true);
    assert_eq!(has(&p, keys[1]), before[1], "not while paused");
    w.shared.paused.store(false, Relaxed);
    act(&mut w, app, true);
    assert_eq!(has(&p, keys[1]), lower);
    let shared = w.shared.clone();
    let (tx, rx) = channel();
    tx.send(Job::Stop).unwrap();
    // `run` reads the rules again.
    let begun = Instant::now();
    w.run(&rx);
    println!("undone at the end in {:?}", begun.elapsed());
    assert_eq!(has(&p, keys[1]), before[1]);
    let left = events::on_db(&shared, |c| {
        c.query_row("SELECT count(*) FROM held", [], |r| r.get::<_, i64>(0))
            .unwrap()
    });
    assert_eq!(left, Some(0));
    stop();
}

#[test]
fn what_is_held_is_undone_after_a_crash() {
    let mut p = Program::new("crash");
    let keys = [start(&mut p), start(&mut p), start(&mut p)];
    let before = keys.map(|k| has(&p, k));
    let app = {
        let (mut w, stop) = begin(&p);
        let app = see(&w.shared, &p.path, &keys[..2]);
        do_job(&mut w, Job::Auto(app, Some(LOWER)));
        act(&mut w, app, true);
        // A process whose ID another one has by now, and rows that cannot be right.
        let other = ProcKey {
            start: keys[2].start - 1,
            ..keys[2]
        };
        let had = Held {
            app,
            prio: Prio::High,
            slow: Some(true),
        };
        assert!(w
            .db(move |db| {
                let sql = "INSERT INTO held VALUES(?1,?2,?3,?4,?5)";
                let c = db.conn();
                c.execute(sql, (other.pid, other.start, app, had.prio as i64, 1))?;
                c.execute(sql, (1, 1, app, 77, 0))?;
                c.execute(sql, (2, 1, 9999, 1, 0))
            })
            .is_some());
        stop(); // and the control thread never gets to its end
        app
    };
    assert_eq!(has(&p, keys[0]).0, Some(Prio::BelowNormal));
    for round in 0..2 {
        let (w, stop) = begin(&p);
        assert_eq!(keys.map(|k| has(&p, k)), before, "{round}");
        assert_eq!(rows(&w), []);
        let state = state(&w.shared, app);
        assert_eq!((state.auto, state.acting), (Some(LOWER), None));
        if round == 0 {
            // Ended after it was stored and before it was changed: the same again.
            let k = keys[0];
            let sql = "INSERT INTO held VALUES(?1,?2,?3,2,0)";
            w.db(move |db| db.conn().execute(sql, (k.pid, k.start, app)))
                .unwrap();
        }
        stop();
    }

    // Efficiency mode stays over a restart, and what they had before is not forgotten.
    let (mut w, stop) = begin(&p);
    see(&w.shared, &p.path, &keys);
    do_job(&mut w, Job::Efficiency(app, true));
    stop();
    drop(w);
    let (mut w, stop) = begin(&p);
    see(&w.shared, &p.path, &keys);
    w.take(Job::Started(keys.map(|k| (k, app)).to_vec()));
    assert_eq!(keys.map(|k| has(&p, k)), [SAVES; 3]);
    do_job(&mut w, Job::Efficiency(app, false));
    assert_eq!(keys.map(|k| has(&p, k)), before);
    stop();
}

#[test]
fn processes_that_have_ended_are_forgotten() {
    let mut p = Program::new("ended");
    let keys = [start(&mut p), start(&mut p)];
    let (mut w, stop) = begin(&p);
    let app = see(&w.shared, &p.path, &keys);
    do_job(&mut w, Job::Efficiency(app, true));
    let kid = p.kid(keys[0]);
    kid.kill().unwrap();
    kid.wait().unwrap();
    lock(&w.shared.live).procs.remove(&keys[0]);
    w.tidy();
    assert_eq!(rows(&w), [(keys[1].pid, 2, 0)]);
    stop();
}

#[test]
fn a_rule_that_cannot_store_what_was_does_nothing_and_says_so_once() {
    let mut p = Program::new("unstored");
    let key = start(&mut p);
    let mut w = worker(&Fake::default());
    let app = see(&w.shared, &p.path, &[key]);
    let r = do_job(&mut w, Job::Auto(app, Some(LOWER)));
    assert!(r.note.unwrap().contains("could not be saved"));
    act(&mut w, app, true);
    act(&mut w, app, true);
    assert_eq!(has(&p, key), USUAL);
    assert_eq!(state(&w.shared, app).acting, None);
    let said = std::mem::take(&mut *lock(&w.shared.notices));
    assert!(
        matches!(&said[..], [Notice::Say { title, warning: true, .. }] if title.ends_with("did not act")),
        "{said:?}"
    );
    // By hand it works for this run.
    let r = do_job(&mut w, Job::Efficiency(app, true));
    assert_eq!((r.done, r.note.is_some()), (1, true));
    assert_eq!(has(&p, key), SAVES);
    do_job(&mut w, Job::Efficiency(app, false));
    assert_eq!(has(&p, key), USUAL);
}

#[test]
fn telling_changes_nothing() {
    let mut p = Program::new("tells");
    let key = start(&mut p);
    let mut w = worker(&Fake::default());
    let app = see(&w.shared, &p.path, &[key]);
    let then = Then::Tell;
    do_job(&mut w, Job::Auto(app, Some(Auto { then, ..LOWER })));
    act(&mut w, app, true);
    assert_eq!(has(&p, key), USUAL);
    assert!(state(&w.shared, app).acting.is_some());
    let said = lock(&w.shared.notices).pop();
    let Some(Notice::Say { text, .. }) = said else {
        panic!("{said:?}");
    };
    assert_eq!(text, "Its CPU is over 25% for 10 minutes. It is 31% now.");
}

#[test]
fn guarded_apps_get_no_rule() {
    let mut w = worker(&Fake::default());
    let win = windows_dir();
    for path in [
        format!(r"{win}\explorer.exe"),
        format!(r"{win}\System32\cmd.exe"),
        own_path().into(),
        "Registry".into(),
    ] {
        let app = see(&w.shared, &path, &[]);
        for job in [Job::Efficiency(app, true), Job::Auto(app, Some(LOWER))] {
            let r = do_job(&mut w, job);
            assert_eq!((r.done, r.failed.len()), (0, 1), "{path}");
        }
        assert_eq!(state(&w.shared, app), State::default());
    }
}

#[test]
fn rules_follow_an_update_and_are_taken_away_with_it() {
    let mut p = Program::new("moves");
    let old = p.copy(r"1.0\tool.exe");
    let new = p.copy(r"1.1\tool.exe");
    p.path = new.clone();
    let mut w = worker(&Fake::default());
    let [a, b] = [&old, &new].map(|path| {
        let app = see(&w.shared, path, &[]);
        let facts = facts::Facts {
            sign: Sign::Valid,
            signer: "Maker".into(),
            ..Default::default()
        };
        lock(&w.shared.apps).set_facts(app, &facts);
        app
    });
    do_job(&mut w, Job::Efficiency(a, true));
    do_job(&mut w, Job::Auto(a, Some(LOWER)));
    let key = start(&mut p);
    see(&w.shared, &new, &[key]);
    w.take(Job::Known(b));
    assert_eq!(has(&p, key), SAVES);
    let s = state(&w.shared, b);
    assert_eq!((s.efficiency, s.auto), (true, Some(LOWER)));
    assert!(lock(&w.shared.notices).is_empty());
    do_job(&mut w, Job::Efficiency(b, false));
    do_job(&mut w, Job::Auto(b, None));
    w.take(Job::Known(b));
    assert_eq!(has(&p, key), USUAL);
    for app in [a, b] {
        assert_eq!(state(&w.shared, app), State::default());
    }
}

#[test]
fn watch_holds_what_the_rules_want() {
    let shared = Shared::new(None);
    let (tx, rx) = channel();
    shared.control.set(tx).unwrap();
    let mut watch = Watch::default();
    let mut procs = vec![proc(1, 4)];
    let apps: HashMap<_, _> = [(procs[0].key, 10)].into();
    let mut drifts = |state: State, base: i32| {
        lock(&shared.rules).apps.insert(10, state);
        shared.rules_gen.fetch_add(1, Release);
        procs[0].base_priority = base;
        watch.tick(&shared, &procs, &apps, &[], &[]);
        rx.try_recv().is_ok()
    };
    let both = State {
        prio: Some(Prio::High),
        efficiency: true,
        ..State::default()
    };
    assert!(!drifts(both.clone(), 4), "the priority rule waits");
    assert!(drifts(both, 13));
    let lower = State {
        prio: Some(Prio::High),
        auto: Some(LOWER),
        acting: Some(auto::Acting { since: 1, value: 1 }),
        ..State::default()
    };
    assert!(!drifts(lower.clone(), 6) && !drifts(lower.clone(), 4));
    assert!(drifts(lower.clone(), 8));
    let rest = State {
        acting: None,
        ..lower
    };
    assert!(drifts(rest.clone(), 6) && !drifts(rest, 13));
}
