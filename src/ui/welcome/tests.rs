//! Tests without a window. Those that click through it are in `window/layers/setup.rs`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::work::{hand_over, store, Jobs, Run, State, Task};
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

    fn hand_over(&self, _: &Shared, _: &Path, done: &[Task]) -> Result<(), String> {
        lock(&self.log).push(format!("hand over {}", done.len()));
        Ok(())
    }

    fn begin_again(&self, _: &Shared) {
        lock(&self.log).push("begin again".into());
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

pub(in crate::ui) fn plan(there: bool) -> Plan {
    Plan {
        from: r"C:\ProgramData\Task Control".into(),
        to: r"D:\Data\Task Control".into(),
        bytes: 1 << 30,
        dumps: false,
        there,
        begin: false,
    }
}

impl Welcome {
    pub(in crate::ui) fn choose_folder(&mut self, plan: Option<Plan>) {
        self.want.folder = plan;
    }

    pub(in crate::ui) fn answer_folder(&mut self, folder: Result<Option<Plan>, String>) {
        let id = self.choosing.expect("nobody asked");
        self.plans.0.send(folder).unwrap();
        self.on_reply(id, Reply::Done);
    }

    pub(in crate::ui) fn answer_redirect(&mut self, state: Redirect) {
        self.states.0.send(state).unwrap();
        self.on_reply(self.reading.unwrap(), Reply::Done);
    }

    /// Of the tests, so that they are the same on every processor and on an installed copy.
    pub(in crate::ui) fn pretend(&mut self, readable: bool, installed: bool) {
        (self.readable, self.installed) = (readable, installed);
        self.was.install = installed;
        self.want.install |= installed;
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
        let price = Task::Price("0.3".into(), "\u{20ac}".into());
        // It waits until the file is open, and until it is stored.
        assert_eq!(store(&shared, &price), Ok(()));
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
    super::store(&shared, SETUP, DONE);
    end();
    let (all, _shared, end) = open();
    assert_eq!(all.get(SETUP).map(String::as_str), Some(DONE));
    assert_eq!(all.get("price_kwh").map(String::as_str), Some("0.3"));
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
        price: "0.3".into(),
        currency: String::new(),
        folder: Some(plan(false)),
        keep: "30d".into(),
    };
    let tasks = it.tasks();
    let names: Vec<String> = tasks.iter().map(|t| format!("{t:?}")).collect();
    let begins = [
        "Price", "Notify", "Keep", "Updates", "Folder", "Temp", "Replace", "Install",
    ];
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
    it.on_event(&Event::Action(TRY));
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
fn how_long_history_is_kept_is_asked_and_checked() {
    let shared = shared(Some(DONE));
    lock(&shared.settings).insert(db::KEEP.into(), "6m".into());
    let mut it = again(&shared);
    it.pretend(true, true);
    assert_eq!((it.keep.text.as_str(), it.unit), ("6", 'm'));
    let go = |it: &mut Welcome, id| _ = it.on_event(&Event::Action(id));
    let enter = |it: &mut Welcome, text: &str| {
        it.step = WAY;
        it.keep.text = text.into();
        go(it, NEXT);
        (it.step, it.tasks())
    };
    assert_eq!(enter(&mut it, "6"), (WATCH, vec![]));
    // What cannot be used stays there, and is said.
    assert_eq!(enter(&mut it, "0"), (WAY, vec![]));
    assert!(it.note.is_some());
    // On the way back it holds nobody up.
    go(&mut it, BACK);
    assert_eq!((it.step, it.keep.text.as_str()), (LOOK, "6"));
    go(&mut it, SPAN);
    assert_eq!(enter(&mut it, "30").1, [Task::Keep("30d".into())]);
    assert_eq!(enter(&mut it, "").1, [Task::Keep(String::new())]);
}

#[test]
fn a_failure_stops_nothing_else_and_can_be_tried_again() {
    let (shared, fake) = (shared(None), fake());
    *lock(&fake.fails) = vec![("Temp", "No driver."), ("Install", "No room.")];
    let run = Run::new(vec![
        Task::Notify(true),
        Task::Folder(plan(false)),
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
    // What waited for the installed copy is taken back, and the history goes on in its new place.
    assert_eq!(
        log[4..],
        ["Install", "Replace(false)", "begin again"],
        "{log:?}"
    );

    lock(&fake.fails).clear();
    run.later(2);
    assert!(!run.again(2) && !run.again(0) && !run.again(99));
    assert!(run.again(4));
    let states = go(&run);
    assert_eq!(states[2..], [State::Later, State::Done, State::Done]);
    assert_eq!(fake.done(), ["Replace(true)", "Install"]);
}

#[test]
fn a_history_that_was_there_gets_what_was_chosen() {
    let run = Run::new(vec![
        Task::Notify(true),
        Task::Folder(plan(true)),
        Task::Temp(true),
        Task::Install,
    ]);
    run.begin();
    run.work(&shared(None), &*fake(), false);
    let log = fake().done();
    assert_eq!(log[2..], ["Temp(true)", "hand over 3", "Install"]);

    let dir = std::env::temp_dir().join(format!("taskcontrol-there-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let open = || crate::db::open(&dir).unwrap().0.unwrap();
    let db = open();
    db.set_setting("price_kwh", "0.2").unwrap();
    db.set_setting(NOTIFY, "0").unwrap();
    db.close_clean();
    let now = shared(Some(DONE));
    for (key, value) in [("price_kwh", "0.5"), (NOTIFY, "1"), ("theme", "dark")] {
        lock(&now.settings).insert(key.into(), value.into());
    }
    // The price was not touched here, so that of the history stays.
    assert_eq!(hand_over(&now, &dir, &[Task::Notify(true)]), Ok(()));
    let all = open().all_settings().unwrap();
    let of = |key: &str| all[key].as_str();
    assert_eq!((of("price_kwh"), of(NOTIFY)), ("0.2", "1"));
    assert_eq!((of("theme"), of(SETUP)), ("dark", DONE));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn from_about_it_changes_only_what_was_changed() {
    let shared = shared(Some(DONE));
    let set = |k: &str, v: &str| lock(&shared.settings).insert(k.into(), v.into());
    set("cpu_temp", "1");
    set(NOTIFY, "0");
    set("price_kwh", "0.3");
    let mut it = again(&shared);
    it.pretend(true, true);
    it.answer_redirect(Redirect::On);
    assert!(it.want.temp && !it.want.notify && it.want.replace);
    assert_eq!((it.price.text.as_str(), it.tasks()), ("0.3", vec![]));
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
