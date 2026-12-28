//! What the setup does after "Start". Each part is what Settings does for the same choice.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};

use super::OWNER;
use crate::db;
use crate::lang;
use crate::place::Plan;
use crate::recorder::{lock, Reply, Shared, WriterMsg, SETUP};
use crate::ui::notifications::NOTIFY;
use crate::ui::window::{ACCENT_KEYS, THEME_KEY};
use crate::update;

#[derive(Clone, PartialEq, Debug)]
pub(super) enum Task {
    /// Of one kWh, and the sign of the currency.
    Price(String, String),
    /// Windows notifications for alerts.
    Notify(bool),
    /// How long history is kept, as in `db::KEEP`.
    Keep(String),
    /// Look for new versions.
    Updates(bool),
    /// Where the history goes.
    Folder(Plan),
    /// Read the temperature of the CPU, for which the driver is installed.
    Temp(bool),
    /// Stand in for Task Manager.
    Replace(bool),
    Install,
}

#[derive(Clone, PartialEq, Debug)]
pub(super) enum State {
    Waiting,
    Working,
    Done,
    /// And why.
    Failed(String),
    /// It failed, and the user leaves it at that for now.
    Later,
}

/// Tests put others in their place: these change the PC.
pub(super) trait Jobs: Send + Sync {
    /// Blocks until it is done. The error says why it is not, in words.
    fn run(&self, shared: &Arc<Shared>, task: &Task, installed: bool) -> Result<(), String>;
    /// See `hand_over` below.
    fn hand_over(&self, shared: &Shared, to: &Path, done: &[Task]) -> Result<(), String>;
    /// The history is in another folder, and this copy goes on.
    fn begin_again(&self, shared: &Shared);
}

pub(super) fn jobs() -> Arc<dyn Jobs> {
    #[cfg(test)]
    return super::tests::jobs();
    #[cfg(not(test))]
    Arc::new(Real)
}

#[cfg(not(test))]
struct Real;

#[cfg(not(test))]
impl Jobs for Real {
    fn run(&self, shared: &Arc<Shared>, task: &Task, installed: bool) -> Result<(), String> {
        use crate::place;
        use crate::sensors;
        use crate::setup::{self, taskmgr};
        match task {
            Task::Folder(plan) => place::transfer(shared, plan),
            Task::Temp(on) => sensors::set_cpu_temp(shared, *on),
            Task::Replace(on) if installed => taskmgr::set(*on),
            Task::Replace(on) => taskmgr::after_install(*on),
            Task::Install => setup::install_here(),
            _ => store(shared, task),
        }
    }

    fn hand_over(&self, shared: &Shared, to: &Path, done: &[Task]) -> Result<(), String> {
        hand_over(shared, to, done)
    }

    fn begin_again(&self, shared: &Shared) {
        crate::place::begin_again(shared, None);
    }
}

/// Stores what is only a setting, and waits until it is in the file.
pub(super) fn store(shared: &Shared, task: &Task) -> Result<(), String> {
    let all = match task {
        Task::Price(price, sign) => vec![("price_kwh", price.clone()), ("currency", sign.clone())],
        Task::Notify(on) => vec![(NOTIFY, if *on { "1" } else { "0" }.into())],
        // What is older then goes day by day while recording.
        Task::Keep(long) => vec![(db::KEEP, long.clone())],
        Task::Updates(on) => {
            update::switch(shared, *on); // as in Settings, with all that belongs to it
            vec![(update::ON, if *on { "1" } else { "0" }.into())]
        }
        _ => return Ok(()),
    };
    const FAILED: &str = n!("This could not be stored, so it holds only until Task Control ends.");
    let writer = shared.writer.get().ok_or(lang::get(FAILED))?;
    for (key, value) in &all {
        let msg = WriterMsg::Setting((*key).into(), value.clone());
        writer.send(msg).map_err(|_| lang::get(FAILED))?;
    }
    let (say, said) = channel();
    shared.write_db(Box::new(move |db| {
        let mut there = true;
        for (key, value) in &all {
            there &= db.get_setting(key)?.as_ref() == Some(value);
        }
        let _ = say.send(there);
        Ok(Reply::Done)
    }));
    // Without a history file the job is dropped, and this ends.
    match said.recv() {
        Ok(true) => Ok(()),
        _ => Err(lang::get(FAILED).into()),
    }
}

/// A history that was there already has settings of its own, and they count from the next start on.
/// What was chosen in the setup goes into it, or it would be lost without a word.
pub(super) fn hand_over(shared: &Shared, to: &Path, done: &[Task]) -> Result<(), String> {
    let mut keys = vec![SETUP, THEME_KEY];
    keys.extend(ACCENT_KEYS);
    for task in done {
        keys.extend(match task {
            Task::Price(..) => &["price_kwh", "currency"][..],
            Task::Notify(_) => &[NOTIFY],
            Task::Keep(_) => &[db::KEEP],
            Task::Updates(_) => &[update::ON],
            Task::Temp(_) => &["cpu_temp"],
            _ => &[],
        });
    }
    let all = lock(&shared.settings).clone();
    let write = || -> Option<()> {
        let db = db::open(to).ok()?.0?;
        for key in keys {
            if let Some(value) = all.get(key) {
                db.set_setting(key, value).ok()?;
            }
        }
        db.close_clean();
        Some(())
    };
    write().ok_or(t!("The history that is there did not take this over.").into())
}

/// The list of the last step.
pub(super) struct Run {
    lines: Mutex<Vec<(Task, State)>>,
    working: AtomicBool,
}

const NOT_INSTALLED: &str = n!("This needs Task Control to be installed.");

impl Run {
    pub fn new(tasks: Vec<Task>) -> Arc<Run> {
        let lines = tasks.into_iter().map(|t| (t, State::Waiting));
        Arc::new(Run {
            lines: Mutex::new(lines.collect()),
            working: AtomicBool::new(false),
        })
    }

    pub fn lines(&self) -> Vec<(Task, State)> {
        lock(&self.lines).clone()
    }

    pub fn working(&self) -> bool {
        self.working.load(SeqCst)
    }

    /// Before the thread starts, so that nothing can be clicked twice.
    pub fn begin(&self) {
        self.working.store(true, SeqCst);
    }

    /// All of it is done, and it was nothing but settings.
    pub fn only_settings(&self) -> bool {
        let quick = |l: &(Task, State)| {
            matches!(
                l.0,
                Task::Price(..) | Task::Notify(_) | Task::Keep(_) | Task::Updates(_)
            ) && l.1 == State::Done
        };
        !self.working() && lock(&self.lines).iter().all(quick)
    }

    /// Leaves a failed line for later.
    pub fn later(&self, i: usize) {
        if let Some(line) = lock(&self.lines).get_mut(i) {
            if matches!(line.1, State::Failed(_)) {
                line.1 = State::Later;
            }
        }
    }

    /// Lets a failed line wait again. False: there is nothing to try.
    pub fn again(&self, i: usize) -> bool {
        let mut lines = lock(&self.lines);
        if self.working() || !matches!(lines.get(i), Some((_, State::Failed(_)))) {
            return false;
        }
        lines[i].1 = State::Waiting;
        if lines[i].0 == Task::Install {
            // It goes with the installation, and could not be without.
            for line in lines.iter_mut().filter(|l| l.0 == Task::Replace(true)) {
                line.1 = State::Waiting;
            }
        }
        true
    }

    fn set(&self, i: usize, state: State) {
        lock(&self.lines)[i].1 = state;
    }

    /// `hand_over` for all that is done. What could not be handed over can be tried again.
    fn hand_over(&self, shared: &Shared, jobs: &dyn Jobs, to: Option<PathBuf>) {
        let Some(to) = to else { return };
        let lines = self.lines().into_iter().filter(|l| l.1 == State::Done);
        let done: Vec<Task> = lines.map(|l| l.0).collect();
        if let Err(why) = jobs.hand_over(shared, &to, &done) {
            for (task, state) in lock(&self.lines).iter_mut() {
                let ours = matches!(
                    task,
                    Task::Price(..)
                        | Task::Notify(_)
                        | Task::Keep(_)
                        | Task::Updates(_)
                        | Task::Temp(_)
                );
                if ours && *state == State::Done {
                    *state = State::Failed(why.clone());
                }
            }
        }
    }

    /// Does what waits, one after the other. What fails stops nothing else.
    pub fn work(&self, shared: &Arc<Shared>, jobs: &dyn Jobs, installed: bool) {
        let tell = || shared.reply(Shared::new_id(OWNER), Reply::Done);
        let mut moved = false;
        let mut there = None;
        let all = self.lines();
        for (i, (task, _)) in all.iter().enumerate().filter(|l| l.1 .1 == State::Waiting) {
            self.set(i, State::Working);
            tell();
            if *task == Task::Install {
                self.hand_over(shared, jobs, there.take());
            }
            let done = jobs.run(shared, task, installed);
            if let (Task::Folder(plan), Ok(())) = (task, &done) {
                moved = true;
                there = plan.there.then(|| plan.to.clone());
            }
            if *task == Task::Install && done.is_err() {
                // What was left for the installed copy to do is not to happen some other day.
                for (n, (other, _)) in all.iter().enumerate() {
                    if *other == Task::Replace(true) {
                        let _ = jobs.run(shared, &Task::Replace(false), installed);
                        self.set(n, State::Failed(lang::get(NOT_INSTALLED).into()));
                    }
                }
            }
            self.set(i, done.map_or_else(State::Failed, |()| State::Done));
        }
        self.hand_over(shared, jobs, there);
        self.working.store(false, SeqCst);
        // An installed copy has taken over already.
        if moved && !self.lines().contains(&(Task::Install, State::Done)) {
            // Last, as it closes the window for a moment. The new one shows how it went.
            jobs.begin_again(shared);
        }
    }
}
