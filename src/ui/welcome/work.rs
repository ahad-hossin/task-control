//! What the setup does after "Start". Each part is what Settings does for the same choice.

use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};

use super::OWNER;
use crate::db;
use crate::lang;
use crate::recorder::{lock, Reply, Shared, WriterMsg};
use crate::ui::notifications::NOTIFY;
use crate::update;

#[derive(Clone, PartialEq, Debug)]
pub(super) enum Task {
    /// Windows notifications for alerts.
    Notify(bool),
    /// How long history is kept, as in `db::KEEP`.
    Keep(String),
    /// Look for new versions.
    Updates(bool),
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
        use crate::sensors;
        use crate::setup::{self, taskmgr};
        match task {
            Task::Temp(on) => sensors::set_cpu_temp(shared, *on),
            Task::Replace(on) if installed => taskmgr::set(*on),
            Task::Replace(on) => taskmgr::after_install(*on),
            Task::Install => setup::install_here(),
            _ => store(shared, task),
        }
    }
}

/// Stores what is only a setting, and waits until it is in the file.
pub(super) fn store(shared: &Shared, task: &Task) -> Result<(), String> {
    let (key, value) = match task {
        Task::Notify(on) => (NOTIFY, if *on { "1" } else { "0" }.into()),
        // What is older then goes day by day while recording.
        Task::Keep(long) => (db::KEEP, long.clone()),
        Task::Updates(on) => {
            update::switch(shared, *on); // as in Settings, with all that belongs to it
            (update::ON, if *on { "1" } else { "0" }.into())
        }
        _ => return Ok(()),
    };
    const FAILED: &str = n!("This could not be stored, so it holds only until Task Control ends.");
    let writer = shared.writer.get().ok_or(lang::get(FAILED))?;
    let msg = WriterMsg::Setting(key.into(), value.clone());
    writer.send(msg).map_err(|_| lang::get(FAILED))?;
    let (say, said) = channel();
    shared.write_db(Box::new(move |db| {
        let _ = say.send(db.get_setting(key)? == Some(value));
        Ok(Reply::Done)
    }));
    // Without a history file the job is dropped, and this ends.
    match said.recv() {
        Ok(true) => Ok(()),
        _ => Err(lang::get(FAILED).into()),
    }
}

/// The list of the last step.
pub(super) struct Run {
    lines: Mutex<Vec<(Task, State)>>,
    working: AtomicBool,
}

pub(super) const NOT_INSTALLED: &str = n!("This needs Task Control to be installed.");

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
            matches!(l.0, Task::Notify(_) | Task::Keep(_) | Task::Updates(_)) && l.1 == State::Done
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

    /// Does what waits, one after the other. What fails stops nothing else.
    pub fn work(&self, shared: &Arc<Shared>, jobs: &dyn Jobs, installed: bool) {
        let tell = || shared.reply(Shared::new_id(OWNER), Reply::Done);
        let all = self.lines();
        for (i, (task, _)) in all.iter().enumerate().filter(|l| l.1 .1 == State::Waiting) {
            self.set(i, State::Working);
            tell();
            let done = jobs.run(shared, task, installed);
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
        self.working.store(false, SeqCst);
    }
}
