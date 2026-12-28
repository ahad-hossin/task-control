//! Tests without a window. Those that click through it are in `window/layers/setup.rs`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::work::{store, Jobs, Run, State, Task};
use super::*;

/// Stands in for everything that changes the PC, and notes what it is told to do.
#[derive(Default)]
pub(in crate::ui) struct Fake {
    pub log: Mutex<Vec<String>>,
    /// What begins like this fails with these words.
    pub fails: Mutex<Vec<(&'static str, &'static str)>>,
    /// What begins like this does not end until this is taken away.
    pub holds: Mutex<Option<&'static str>>,
}

impl Jobs for Fake {
    fn run(&self, _: &Arc<Shared>, task: &Task, _: bool) -> Result<(), String> {
        let name = format!("{task:?}");
        while lock(&self.holds).is_some_and(|h| name.starts_with(h)) {
            std::thread::sleep(Duration::from_millis(2));
        }
        let bad = lock(&self.fails)
            .iter()
            .find(|f| name.starts_with(f.0))
            .copied();
        lock(&self.log).push(name);
        bad.map_or(Ok(()), |f| Err(f.1.into()))
    }
}

impl Fake {
    pub fn done(&self) -> Vec<String> {
        lock(&self.log).drain(..).collect()
    }
}

thread_local! {
    static FAKE: Arc<Fake> = Arc::default();
}

pub(in crate::ui) fn fake() -> Arc<Fake> {
    FAKE.with(Arc::clone)
}

pub(super) fn jobs() -> Arc<dyn Jobs> {
    fake()
}

/// As when the program has just been started.
pub(in crate::ui) fn restart() {
    SEEN.set(false);
    LAST.set(None);
}

impl Welcome {
    pub(in crate::ui) fn answer_redirect(&mut self, state: Redirect) {
        self.states.0.send(state).unwrap();
        self.on_reply(self.reading.unwrap(), Reply::Done);
    }

    /// Of the tests, so that they are the same on every processor and on an installed copy.
    pub(in crate::ui) fn pretend(&mut self, readable: bool, installed: bool) {
        (self.readable, self.installed) = (readable, installed);
        self.was.install = installed;
        self.want.install |= installed;
        self.want.temp = self.was.temp || (!self.again && readable);
    }

    pub(in crate::ui) fn is_working(&self) -> bool {
        self.working()
    }
}

fn shared(mark: Option<&str>) -> Arc<Shared> {
    let shared = Shared::new(None);
    if let Some(mark) = mark {
        lock(&shared.settings).insert(SETUP.into(), mark.into());
    }
    shared
}

fn mark(shared: &Shared) -> Option<String> {
    lock(&shared.settings).get(SETUP).cloned()
}

#[test]
fn it_comes_by_itself_twice_at_most_and_only_to_who_is_new() {
    // A history of an earlier version, or none that can be used: nothing says that it is new.
    restart();
    let old = shared(None);
    assert!(at_opening(&old).is_none());
    assert_eq!(mark(&old), None);

    let new = shared(Some(SETUP_NEW));
    assert!(at_opening(&new).is_some());
    assert_eq!(mark(&new).as_deref(), Some(ONCE));
    // The window is closed in the middle and opened again in the same run.
    assert!(at_opening(&new).is_none());
    // The next start, and the one after that.
    restart();
    assert!(at_opening(&new).is_some());
    assert_eq!(mark(&new).as_deref(), Some(DONE));
    restart();
    assert!(at_opening(&new).is_none());

    // Skipped is done.
    restart();
    let new = shared(Some(SETUP_NEW));
    let mut it = at_opening(&new).unwrap();
    it.on_event(&Event::Action(SKIP));
    assert!(it.over());
    restart();
    assert!(at_opening(&new).is_none());
    assert!(fake().done().is_empty());
}

#[test]
fn only_a_new_file_says_that_the_user_is_new() {
    let dir = std::env::temp_dir().join(format!("taskcontrol-setup-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let open = || {
        let shared = Shared::new(Some(dir.clone()));
        let (tx, thread) = crate::recorder::spawn_writer(shared.clone());
        // It waits until the file is open, and until it is stored.
        assert_eq!(store(&shared, &Task::Notify(false)), Ok(()));
        let all = lock(&shared.settings).clone();
        let end = move || {
            let _ = tx.send(WriterMsg::Stop);
            thread.join().unwrap();
        };
        (all, shared, end)
    };
    let (all, shared, end) = open();
    assert_eq!(all.get(SETUP).map(String::as_str), Some(SETUP_NEW));
    // Somebody new keeps a month, and who wants to keep all of it is not asked again.
    assert_eq!(all.get(db::KEEP).map(String::as_str), Some(db::KEEP_NEW));
    assert_eq!(store(&shared, &Task::Keep(String::new())), Ok(()));
    super::store(&shared, SETUP, DONE);
    end();
    let (all, _shared, end) = open();
    assert_eq!(all.get(SETUP).map(String::as_str), Some(DONE));
    assert_eq!(all.get(db::KEEP).map(String::as_str), Some(""));
    assert_eq!(all.get(NOTIFY).map(String::as_str), Some("0"));
    end();
    // Without a file it says so and does not wait for ever.
    let none = Shared::new(None);
    assert!(store(&none, &Task::Notify(true)).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn what_an_installed_copy_takes_over_is_there_before_it() {
    let mut it = again(&shared(None));
    it.pretend(true, false);
    it.again = false;
    it.want = Choice {
        install: true,
        replace: true,
        updates: true,
        temp: true,
        notify: true,
        keep: "30d".into(),
    };
    let tasks = it.tasks();
    let names: Vec<String> = tasks.iter().map(|t| format!("{t:?}")).collect();
    let begins = ["Keep", "Updates", "Temp", "Replace", "Install"];
    assert_eq!(names.len(), begins.len());
    for (name, begin) in names.iter().zip(begins) {
        assert!(name.starts_with(begin), "{names:?}");
    }
    // Only an installed copy can stand in for Task Manager.
    it.want.install = false;
    assert!(!it.tasks().contains(&Task::Replace(true)));
}

#[test]
fn new_versions_are_looked_for_only_after_the_last_step() {
    let updates = |shared: &Shared| lock(&shared.settings).get(update::ON).cloned();
    let yes = Task::Updates(true);
    // Recommended, and not without the installation. Skipped, nothing is stored.
    restart();
    let new = shared(Some(SETUP_NEW));
    let mut it = at_opening(&new).unwrap();
    it.pretend(true, false);
    assert!(it.tasks().contains(&yes));
    it.on_event(&Event::Action(UPDATES));
    assert!(!it.tasks().iter().any(|t| matches!(t, Task::Updates(_))));
    it.on_event(&Event::Action(UPDATES));
    it.on_event(&Event::Action(INSTALL));
    assert!(!it.tasks().contains(&yes));
    it.on_event(&Event::Action(INSTALL));
    it.on_event(&Event::Action(SKIP));
    assert!(it.over() && fake().done().is_empty());
    assert_eq!(updates(&new), None);

    // Again it begins with what is, and what was chosen before is kept.
    for (was, on) in [(None, false), (Some("0"), false), (Some("1"), true)] {
        let shared = shared(Some(DONE));
        if let Some(was) = was {
            lock(&shared.settings).insert(update::ON.into(), was.into());
        }
        let mut it = again(&shared);
        it.pretend(true, true);
        assert_eq!((it.want.updates, it.tasks()), (on, vec![]), "{was:?}");
        it.on_event(&Event::Action(UPDATES));
        assert_eq!(it.tasks(), [Task::Updates(!on)]);
        // No writer runs here, so that is said; it holds all the same, as from Settings.
        assert!(store(&shared, &Task::Updates(!on)).is_err());
        assert_eq!(
            updates(&shared).as_deref(),
            Some(["1", "0"][usize::from(on)])
        );
        let wakes = shared.wait_look(Duration::ZERO);
        assert_eq!(wakes, Some(!on), "looks at once");
    }
    // The first setup comes twice, and between them the user was in Settings.
    restart();
    let new = shared(Some(SETUP_NEW));
    lock(&new.settings).insert(update::ON.into(), "0".into());
    assert!(!at_opening(&new).unwrap().want.updates);
    restart();
}

#[test]
fn somebody_new_gets_what_we_recommend() {
    restart();
    let new = shared(Some(SETUP_NEW));
    lock(&new.settings).insert(db::KEEP.into(), db::KEEP_NEW.into());
    let mut it = at_opening(&new).unwrap();
    it.pretend(true, false);
    it.answer_redirect(Redirect::NotInstalled);
    let all = [
        Task::Updates(true),
        Task::Temp(true),
        Task::Replace(true),
        Task::Install,
    ];
    assert_eq!(it.tasks(), all);
    // A processor that cannot be read gets no driver.
    it.pretend(false, false);
    assert!(!it.tasks().contains(&Task::Temp(true)));
    // The first opening has installed it, so that is not on the list.
    it.pretend(true, true);
    assert_eq!(it.tasks(), all[..3]);
    // Each can be switched off.
    let mut it = Welcome::new(&new, false);
    it.pretend(true, false);
    for id in [INSTALL, TEMP] {
        it.on_event(&Event::Action(id));
    }
    assert_eq!(it.tasks(), []);
    restart();
}

#[test]
fn how_long_history_is_kept_is_switched() {
    let shared = shared(Some(DONE));
    lock(&shared.settings).insert(db::KEEP.into(), "6m".into());
    let mut it = again(&shared);
    it.pretend(true, true);
    assert_eq!(it.tasks(), []);
    it.on_event(&Event::Action(KEEP));
    assert_eq!(it.tasks(), [Task::Keep(String::new())]);
    // Back to what it was, not to what is new.
    it.on_event(&Event::Action(KEEP));
    assert_eq!(it.tasks(), []);
    lock(&shared.settings).insert(db::KEEP.into(), String::new());
    let mut it = again(&shared);
    it.pretend(true, true);
    it.on_event(&Event::Action(KEEP));
    assert_eq!(it.tasks(), [Task::Keep(db::KEEP_NEW.into())]);
}

#[test]
fn a_failure_stops_nothing_else_and_can_be_tried_again() {
    let (shared, fake) = (shared(None), fake());
    *lock(&fake.fails) = vec![("Temp", "No driver."), ("Install", "No room.")];
    let run = Run::new(vec![
        Task::Notify(true),
        Task::Keep(String::new()),
        Task::Temp(true),
        Task::Replace(true),
        Task::Install,
    ]);
    let go = |run: &Run| {
        run.begin();
        run.work(&shared, &*fake, false);
        assert!(!run.working());
        let states = run.lines().into_iter().map(|l| l.1);
        states.collect::<Vec<_>>()
    };
    let bad = |why: &str| State::Failed(why.into());
    let states = go(&run);
    assert_eq!(states[..3], [State::Done, State::Done, bad("No driver.")]);
    assert!(matches!(states[3], State::Failed(_)), "not without it");
    assert_eq!(states[4], bad("No room."));
    let log = fake.done();
    // What waited for the installed copy is taken back.
    assert_eq!(log[4..], ["Install", "Replace(false)"], "{log:?}");

    lock(&fake.fails).clear();
    run.later(2);
    assert!(!run.again(2) && !run.again(0) && !run.again(99));
    assert!(run.again(4));
    let states = go(&run);
    assert_eq!(states[2..], [State::Later, State::Done, State::Done]);
    assert_eq!(fake.done(), ["Replace(true)", "Install"]);
}

#[test]
fn from_about_it_changes_only_what_was_changed() {
    let shared = shared(Some(DONE));
    let set = |k: &str, v: &str| lock(&shared.settings).insert(k.into(), v.into());
    set("cpu_temp", "1");
    set(NOTIFY, "0");
    let mut it = again(&shared);
    it.pretend(true, true);
    it.answer_redirect(Redirect::On);
    assert!(it.want.temp && !it.want.notify && it.want.replace);
    assert_eq!(it.tasks(), []);
    it.on_event(&Event::Action(TEMP));
    it.on_event(&Event::Action(REPLACE));
    assert_eq!(it.tasks(), [Task::Temp(false), Task::Replace(false)]);
    it.on_event(&Event::Action(TEMP));
    it.on_event(&Event::Action(REPLACE));
    assert_eq!(it.tasks(), []);
    // "Done" with nothing to do does nothing.
    it.step = READY;
    it.on_event(&Event::Action(NEXT));
    assert!(it.over() && fake().done().is_empty());

    // What somebody else put there is not touched.
    let mut it = again(&shared);
    it.pretend(true, true);
    it.answer_redirect(Redirect::Other);
    it.want.replace = true;
    assert_eq!(it.tasks(), []);
}
