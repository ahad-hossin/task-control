//! Uninstalls an app and finds what it leaves behind.
//!
//! Nothing that an uninstall entry names ever runs or deletes with our rights: whoever may write an
//! entry could otherwise do anything. Our own copy, started as the desktop user without
//! administrator rights, does it, and Windows asks the user if the uninstaller wants more.
//!
//! Every function here blocks: run it on the thread "uninstall" or through `Shared::work`.

mod command;
pub mod find;
pub mod guard;
mod keys;
pub mod list;
pub mod remove;
pub mod run;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::events::{self, Event, Kind, Who};
use crate::lang;
use crate::recorder::{lock, Notice, Shared};
use crate::reg::{self, Root};
use crate::ui::{fmt, WM_QUERY_DONE};
use crate::update;

use find::Traces;
use guard::World;
use run::{Desk, Ended, Listed, Verdict};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Origin {
    /// `HKEY_LOCAL_MACHINE`, 64-bit.
    Machine,
    /// `HKEY_LOCAL_MACHINE` under `WOW6432Node`.
    Machine32,
    /// The hive of the desktop user.
    User,
    Store,
}

#[derive(Clone, PartialEq, Debug)]
pub struct App {
    /// Made by `id`. Never shown.
    pub id: String,
    pub origin: Origin,
    pub name: String,
    pub publisher: String,
    pub version: String,
    pub size: Option<u64>,
    pub date: Option<i64>,
    pub last_used: Option<i64>,
    pub icon: Option<PathBuf>,
    pub folder: Option<PathBuf>,
    /// The entry names that folder. Else it is only where the icon or the uninstaller is.
    pub named: bool,
    pub how: How,
}

#[derive(Clone, PartialEq, Debug)]
pub enum How {
    /// The product code, with its braces.
    Msi(String),
    /// The command line as the entry has it.
    Command(String),
    /// The full name of a package.
    Package(String),
    /// Its uninstaller is gone.
    Missing,
    /// It cannot be uninstalled, and why, in English: `lang::get` shows it.
    Refused(&'static str),
}

/// Something an app left. Keys are below the root of their hive, without a `\` at either end.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum What {
    Folder(PathBuf),
    File(PathBuf),
    Key(Hive, String),
    /// Key and name of the value.
    Value(Hive, String, String),
    /// The ID of the service.
    Service(String),
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Hive {
    Machine,
    /// The SID of the user.
    User(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Class {
    Sure,
    Probably,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Find {
    pub what: What,
    pub why: String,
    pub class: Class,
    pub size: Option<u64>,
    pub ticked: bool,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Step {
    Preparing,
    Running {
        since: i64,
    },
    /// The reason.
    StillInstalled(String),
    Searching,
    Finds(Vec<Find>, Notes),
    Removing {
        done: u32,
        of: u32,
    },
    Done(Outcome),
    Failed(String),
}

#[derive(Clone, Default, PartialEq, Debug)]
pub struct Notes {
    pub restart: bool,
    /// Places that could not be read.
    pub not_searched: Vec<String>,
}

#[derive(Clone, Default, PartialEq, Debug)]
pub struct Outcome {
    pub files: u32,
    pub bytes: u64,
    /// Keys, values and services.
    pub entries: u32,
    /// What is still there, and why.
    pub kept: Vec<(What, String)>,
    /// Name of the file with the registry entries, as `remove::Backup::file`.
    pub backup: Option<String>,
}

/// The one app that is being uninstalled, in `Shared::uninstall`. `WM_QUERY_DONE` is posted after
/// each change.
#[derive(Clone, PartialEq, Debug)]
pub struct Flow {
    pub app: App,
    pub step: Step,
}

/// Where the entries of apps are, below a hive.
pub const ENTRIES: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
pub const ENTRIES_32: &str = r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall";

/// The ID of an app: where it comes from, and the name of its key or package.
pub fn id(origin: Origin, name: &str) -> String {
    let from = match origin {
        Origin::Machine => 'm',
        Origin::Machine32 => 'w',
        Origin::User => 'u',
        Origin::Store => 's',
    };
    format!("{from}:{name}")
}

impl App {
    /// Its own entry, as `What::Key` names it. `None` for a Store app. `sid`: the desktop user.
    pub fn entry(&self, sid: &str) -> Option<(Hive, String)> {
        let (_, name) = self.id.split_once(':')?;
        match self.origin {
            Origin::Machine => Some((Hive::Machine, format!(r"{ENTRIES}\{name}"))),
            Origin::Machine32 => Some((Hive::Machine, format!(r"{ENTRIES_32}\{name}"))),
            Origin::User => Some((Hive::User(sid.into()), format!(r"{ENTRIES}\{name}"))),
            Origin::Store => None,
        }
    }
}

/// How the thread "uninstall" is told to stop, and what it has to remember.
#[derive(Default)]
pub(crate) struct Ctl {
    stop: AtomicBool,
    /// Grows with each flow and each `close`: a thread of an old one changes nothing any more.
    flow: AtomicU64,
    /// The uninstaller was cancelled, or may still run: the app is not removed without it.
    pub(crate) no_force: AtomicBool,
    /// IDs of the apps whose uninstallers were started and not seen to end, one for each start.
    ///
    /// shortcut: one that nobody waits for stays here until the program ends. Watch it further if
    /// people miss removing such an app without its uninstaller.
    running: Mutex<Vec<String>>,
    /// What the list of apps had of the app when it was last seen to be gone, or to have stayed.
    left: Mutex<Option<Listed>>,
    forced: AtomicBool,
    /// When the app was gone, so that both writes of its event are one.
    gone: AtomicI64,
}

/// What the flow does to the PC, so that tests can make it up.
trait Hands: Send + 'static {
    fn desk(&self) -> Result<Desk, String>;
    fn world(&self, desk: &Desk, app: &App) -> World;
    fn note(&self, app: &App, world: &World) -> Traces;
    fn uninstall(&self, desk: &Desk, app: &App, stop: &AtomicBool) -> Result<Ended, String>;
    fn verdict(&self, desk: &Desk, app: &App, ended: Ended) -> Result<Verdict, String>;
    fn listed(&self, desk: &Desk, app: &App) -> Result<Listed, String>;
    fn search(&self, traces: &Traces, world: &World) -> (Vec<Find>, Notes);
    /// Paths that Windows removes or moves at the next restart.
    fn pending(&self) -> Vec<PathBuf>;
    fn remove(
        &self,
        desk: &Desk,
        app: &App,
        ticked: &[What],
        again: &dyn Fn() -> Result<(), String>,
        progress: &mut dyn FnMut(u32, u32) -> bool,
    ) -> Outcome;
}

struct Real;

impl Hands for Real {
    fn desk(&self) -> Result<Desk, String> {
        Desk::read()
    }

    fn world(&self, desk: &Desk, app: &App) -> World {
        World::read(desk, app)
    }

    fn note(&self, app: &App, world: &World) -> Traces {
        find::note(app, world)
    }

    fn uninstall(&self, desk: &Desk, app: &App, stop: &AtomicBool) -> Result<Ended, String> {
        run::uninstall(desk, app, stop)
    }

    fn verdict(&self, desk: &Desk, app: &App, ended: Ended) -> Result<Verdict, String> {
        run::verdict(desk, app, ended)
    }

    fn listed(&self, desk: &Desk, app: &App) -> Result<Listed, String> {
        run::listed(desk, app)
    }

    fn search(&self, traces: &Traces, world: &World) -> (Vec<Find>, Notes) {
        find::search(traces, world)
    }

    fn pending(&self) -> Vec<PathBuf> {
        const KEY: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager";
        let list = reg::texts(Root::Machine, KEY, "PendingFileRenameOperations");
        let paths = list.unwrap_or_default();
        let paths = paths.iter().filter_map(|l| l.split_once(r"\??\"));
        paths.map(|(_, path)| PathBuf::from(path)).collect()
    }

    fn remove(
        &self,
        desk: &Desk,
        app: &App,
        ticked: &[What],
        again: &dyn Fn() -> Result<(), String>,
        progress: &mut dyn FnMut(u32, u32) -> bool,
    ) -> Outcome {
        remove::remove(desk, app, ticked, again, progress)
    }
}

const BUSY: &str = n!("Another app is being uninstalled");
const RUNS: &str =
    n!("Its uninstaller may still be running. When it is not, restart Task Control and try again.");

/// Starts the flow for `app`. `forced`: without its uninstaller. Refused while there is another.
pub fn begin(s: &Arc<Shared>, app: App, forced: bool) -> Result<(), String> {
    begin_with(s, app, forced, Real)
}

fn begin_with(s: &Arc<Shared>, app: App, forced: bool, hands: impl Hands) -> Result<(), String> {
    if let How::Refused(why) = app.how {
        return Err(lang::get(why).into());
    }
    let ctl = &s.uninstall_ctl;
    let number;
    {
        let mut flow = lock(&s.uninstall);
        // Under this lock, by which `update` looks here after it has said so.
        if update::installing(s) {
            return Err(lang::get(update::INSTALLING).into());
        }
        let failed = match flow.as_ref() {
            None => false,
            Some(f) if matches!(f.step, Step::Done(_) | Step::Failed(_)) => false,
            // Its uninstaller failed, and the user now wants it gone without it.
            Some(f) if forced && f.app.id == app.id => match f.step {
                Step::StillInstalled(_) => !ctl.no_force.load(SeqCst),
                _ => return Err(lang::get(BUSY).into()),
            },
            Some(_) => return Err(lang::get(BUSY).into()),
        };
        // Windows Installer and the Store keep lists of their own, which would be left wrong.
        let may = app.how == How::Missing || failed && matches!(app.how, How::Command(_));
        if forced && !may {
            return Err(t!("This app can only be removed by its uninstaller").into());
        }
        if forced && lock(&ctl.running).contains(&app.id) {
            return Err(lang::get(RUNS).into());
        }
        ctl.stop.store(false, SeqCst);
        ctl.no_force.store(false, SeqCst);
        ctl.forced.store(forced, SeqCst);
        ctl.gone.store(0, SeqCst);
        if !failed {
            *lock(&ctl.left) = None;
        }
        number = ctl.flow.fetch_add(1, SeqCst) + 1;
        *flow = Some(Flow {
            app: app.clone(),
            step: Step::Preparing,
        });
    }
    s.post(WM_QUERY_DONE);
    spawn(s, number, move |s| {
        uninstall_flow(s, number, &app, forced, &hands)
    });
    Ok(())
}

fn spawn(
    s: &Arc<Shared>,
    number: u64,
    job: impl FnOnce(&Arc<Shared>) -> Result<(), String> + Send + 'static,
) {
    let shared = s.clone();
    let run = move || {
        if let Err(why) = job(&shared) {
            set(&shared, number, Step::Failed(why));
        }
    };
    if std::thread::Builder::new()
        .name("uninstall".into())
        .spawn(run)
        .is_err()
    {
        set(
            s,
            number,
            Step::Failed(t!("Windows could not start it").into()),
        );
    }
}

fn set(s: &Shared, number: u64, step: Step) {
    {
        let mut flow = lock(&s.uninstall);
        match flow.as_mut() {
            Some(f) if s.uninstall_ctl.flow.load(SeqCst) == number => f.step = step,
            _ => return,
        }
    }
    s.post(WM_QUERY_DONE);
}

fn keep(s: &Shared, number: u64, left: Option<Listed>) {
    let _flow = lock(&s.uninstall); // no other begins meanwhile
    if s.uninstall_ctl.flow.load(SeqCst) == number {
        *lock(&s.uninstall_ctl.left) = left;
    }
}

fn installed_again(app: &App) -> String {
    tf!("{app} is installed again.", app = app.name)
}

/// False once the flow was dropped or the program ends.
fn wanted(s: &Shared, number: u64) -> bool {
    s.uninstall_ctl.flow.load(SeqCst) == number && !s.wait_stop(Duration::ZERO)
}

fn uninstall_flow(
    s: &Arc<Shared>,
    number: u64,
    app: &App,
    forced: bool,
    hands: &impl Hands,
) -> Result<(), String> {
    let ctl = &s.uninstall_ctl;
    let desk = hands.desk()?;
    let mut left = Listed::default();
    if forced {
        // The user saw the app before this, in the list or when its uninstaller had failed.
        left = hands.listed(&desk, app)?;
        let before = lock(&ctl.left).clone();
        if !before.map_or(left.is_left(), |b| b.is_still(&left)) {
            return Err(installed_again(app));
        }
    }
    let traces = hands.note(app, &hands.world(&desk, app));
    if !wanted(s, number) {
        return Ok(());
    }
    let mut restart = false;
    if !forced {
        set(s, number, Step::Running { since: unix_now() });
        lock(&ctl.running).push(app.id.clone());
        let ended = hands.uninstall(&desk, app, &ctl.stop);
        if !ended.as_ref().is_ok_and(|e| e.stopped) {
            let mut running = lock(&ctl.running);
            if let Some(at) = running.iter().position(|id| *id == app.id) {
                running.swap_remove(at);
            }
        }
        match hands.verdict(&desk, app, ended?)? {
            Verdict::Gone { restart: r } => restart = r,
            Verdict::Still { why, cancelled } => {
                if !wanted(s, number) {
                    return Ok(());
                }
                let runs = lock(&ctl.running).contains(&app.id);
                ctl.no_force.store(cancelled || runs, SeqCst);
                keep(s, number, hands.listed(&desk, app).ok());
                set(s, number, Step::StillInstalled(why));
                return Ok(());
            }
        }
        // It is gone, whether or not anybody still looks.
        let t = unix_now();
        record(s, app, t, None, 1);
        if wanted(s, number) {
            ctl.gone.store(t, SeqCst);
        }
        left = hands.listed(&desk, app)?;
        if !left.is_left() {
            return Err(installed_again(app));
        }
    }
    keep(s, number, Some(left));
    if !wanted(s, number) {
        return Ok(());
    }
    set(s, number, Step::Searching);
    let (mut finds, mut notes) = hands.search(&traces, &hands.world(&desk, app));
    let pending = hands.pending();
    finds.retain(|f| match &f.what {
        What::File(p) | What::Folder(p) => !pending.iter().any(|q| within(q, p)),
        _ => true,
    });
    let in_folder = |q: &PathBuf| app.folder.as_deref().is_some_and(|f| within(q, f));
    notes.restart |= restart || pending.iter().any(in_folder);
    // Without its uninstaller the entry is still there, and goes last.
    if let Some((hive, key)) = app.entry(&desk.sid).filter(|_| forced) {
        let what = What::Key(hive, key);
        if !finds.iter().any(|f| f.what == what) {
            finds.push(Find {
                what,
                why: tf!("{app}'s entry in the list of apps", app = app.name),
                class: Class::Sure,
                size: None,
                ticked: true,
            });
        }
    }
    set(s, number, Step::Finds(finds, notes));
    Ok(())
}

/// Whether `begin` may take the app of the flow away without its uninstaller, which has failed.
pub fn may_force(s: &Shared) -> bool {
    let flow = lock(&s.uninstall);
    let failed = |f: &Flow| {
        matches!(f.step, Step::StillInstalled(_)) && matches!(f.app.how, How::Command(_))
    };
    flow.as_ref().is_some_and(failed) && !s.uninstall_ctl.no_force.load(SeqCst)
}

/// Does not wait for the uninstaller any longer. That goes on by itself. While removing: stops
/// after the present item.
pub fn stop_waiting(s: &Shared) {
    s.uninstall_ctl.stop.store(true, SeqCst);
}

/// Back to the list: drops the flow, unless something is being removed.
pub fn close(s: &Shared) {
    {
        let mut flow = lock(&s.uninstall);
        if matches!(flow.as_ref().map(|f| &f.step), Some(Step::Removing { .. })) {
            return;
        }
        s.uninstall_ctl.stop.store(true, SeqCst);
        s.uninstall_ctl.flow.fetch_add(1, SeqCst);
        *flow = None;
    }
    s.post(WM_QUERY_DONE);
}

/// Removes these of the finds.
pub fn remove(s: &Arc<Shared>, ticked: Vec<What>) {
    remove_with(s, ticked, Real)
}

fn remove_with(s: &Arc<Shared>, mut ticked: Vec<What>, hands: impl Hands) {
    let ctl = &s.uninstall_ctl;
    let (app, number) = {
        let mut flow = lock(&s.uninstall);
        let Some(flow) = flow.as_mut() else {
            return;
        };
        // Only what was found, or what was kept the last time.
        match &flow.step {
            Step::Finds(finds, _) => ticked.retain(|w| finds.iter().any(|f| f.what == *w)),
            Step::Done(done) => ticked.retain(|w| done.kept.iter().any(|k| k.0 == *w)),
            _ => return,
        }
        if ticked.is_empty() {
            return;
        }
        if update::installing(s) {
            return s.notify(Notice::Say {
                title: t!("Nothing was removed").into(), // lang: max 63
                text: lang::get(update::INSTALLING).into(),
                warning: true,
            });
        }
        ctl.stop.store(false, SeqCst);
        flow.step = Step::Removing {
            done: 0,
            of: ticked.len() as u32,
        };
        (flow.app.clone(), ctl.flow.load(SeqCst))
    };
    s.post(WM_QUERY_DONE);
    spawn(s, number, move |s| {
        let desk = hands.desk()?;
        let ctl = &s.uninstall_ctl;
        let again = || {
            let now = hands.listed(&desk, &app).map_err(|why| {
                let name = &app.name;
                let text = tf!(
                    "It could not be checked whether {app} is installed again.",
                    app = name
                );
                format!("{text} {why}")
            })?;
            let mut left = lock(&ctl.left);
            if !left.as_ref().is_some_and(|l| l.is_still(&now)) {
                return Err(installed_again(&app));
            }
            if now.entry.is_empty() {
                *left = Some(now);
            }
            Ok(())
        };
        again()?;
        let outcome = hands.remove(&desk, &app, &ticked, &again, &mut |done, of| {
            set(s, number, Step::Removing { done, of });
            !ctl.stop.load(SeqCst) && wanted(s, number)
        });
        if entry_went(&app, &ticked, &outcome) {
            *lock(&ctl.left) = Some(Listed::default());
        }
        after(s, &app, &ticked, &outcome);
        set(s, number, Step::Done(outcome));
        Ok(())
    });
}

/// Writes the event once more, or for the first time if only this took the app away.
fn after(s: &Arc<Shared>, app: &App, ticked: &[What], outcome: &Outcome) {
    let ctl = &s.uninstall_ctl;
    if ctl.gone.load(SeqCst) != 0 {
        record(s, app, ctl.gone.load(SeqCst), Some(outcome), 0);
    } else if ctl.forced.load(SeqCst) && entry_went(app, ticked, outcome) {
        // The app is gone when its own entry is.
        ctl.gone.store(unix_now(), SeqCst);
        record(s, app, ctl.gone.load(SeqCst), Some(outcome), 1);
    }
}

fn entry_went(app: &App, ticked: &[What], outcome: &Outcome) -> bool {
    let entry = ticked.iter().find(|w| match w {
        What::Key(_, k) => app.entry("").is_some_and(|e| e.1 == *k),
        _ => false,
    });
    entry.is_some_and(|e| !outcome.kept.iter().any(|k| k.0 == *e))
}

fn record(s: &Arc<Shared>, app: &App, t: i64, outcome: Option<&Outcome>, n: u32) {
    // It is stored, so all of it is English. `lang::stored` shows it.
    // lang: no
    let mut detail = Vec::new();
    for (label, value) in [("Publisher", &app.publisher), ("Version", &app.version)] {
        if !value.is_empty() {
            detail.push(format!("{label}: {value}"));
        }
    }
    if let Some(o) = outcome {
        detail.push(format!(
            "Moved to the Recycle Bin: {} ({})",
            o.files,
            lang::english(|| fmt::bytes(o.bytes))
        ));
        detail.push(format!("Registry entries removed: {}", o.entries));
        detail.extend(o.backup.iter().map(|b| format!("Backup: {b}")));
        if !o.kept.is_empty() {
            detail.push(format!("Not removed: {}", o.kept.len()));
        }
    }
    events::record(
        s,
        Event {
            t,
            until: t,
            kind: Kind::AppRemoved,
            who: Who::Nobody,
            key: app.id.clone(),
            subject: app.name.clone(),
            detail: detail.join("\n"),
            n,
        },
    );
}

fn unix_now() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |d| d.as_secs() as i64)
}

/// `path` is `folder` or in it, whatever the case of the letters.
fn within(path: &Path, folder: &Path) -> bool {
    let low = |p: &Path| {
        let text = p.to_string_lossy().to_lowercase();
        text.trim_end_matches('\\').to_string()
    };
    low(path)
        .strip_prefix(&low(folder))
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
}

pub use remove::{backups, put_back, Backup};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{on_db, test_writer};
    use crate::recorder::WriterMsg;
    use std::sync::Mutex;
    use std::thread::sleep;

    /// Made-up hands. Nothing on the PC is read or changed.
    #[derive(Clone)]
    struct Fake {
        verdict: Verdict,
        /// The uninstaller goes on until somebody stops waiting.
        hangs: bool,
        /// Nothing could be started.
        fails: bool,
        listed: Arc<Mutex<Result<Listed, String>>>,
        removed: Arc<Mutex<Vec<What>>>,
    }

    fn fake(verdict: Verdict) -> Fake {
        Fake {
            verdict,
            hangs: false,
            fails: false,
            listed: Arc::new(Mutex::new(Ok(Listed::default()))),
            removed: Default::default(),
        }
    }

    fn gone() -> Verdict {
        Verdict::Gone { restart: false }
    }

    fn still(cancelled: bool) -> Verdict {
        let why = "why".into();
        Verdict::Still { why, cancelled }
    }

    fn folder(at: &str) -> Find {
        Find {
            what: What::Folder(at.into()),
            why: "why".into(),
            class: Class::Sure,
            size: Some(1),
            ticked: true,
        }
    }

    impl Hands for Fake {
        fn desk(&self) -> Result<Desk, String> {
            Ok(Desk {
                sid: "S-1".into(),
                donors: Vec::new(),
            })
        }

        fn world(&self, _: &Desk, _: &App) -> World {
            World::default()
        }

        fn note(&self, _: &App, _: &World) -> Traces {
            Traces::default()
        }

        fn uninstall(&self, _: &Desk, _: &App, stop: &AtomicBool) -> Result<Ended, String> {
            if self.fails {
                return Err("no helper".into());
            }
            while self.hangs && !stop.load(SeqCst) {
                sleep(Duration::from_millis(5));
            }
            Ok(Ended {
                code: Some(0),
                stopped: stop.load(SeqCst),
            })
        }

        fn verdict(&self, _: &Desk, _: &App, _: Ended) -> Result<Verdict, String> {
            Ok(self.verdict.clone())
        }

        fn listed(&self, _: &Desk, _: &App) -> Result<Listed, String> {
            lock(&self.listed).clone()
        }

        fn search(&self, _: &Traces, _: &World) -> (Vec<Find>, Notes) {
            let finds = [r"C:\a\Foo", r"C:\a\Later", r"C:\a\Kept"].map(folder);
            (finds.into(), Notes::default())
        }

        fn pending(&self) -> Vec<PathBuf> {
            vec![r"c:\A\LATER\x.dll".into()]
        }

        fn remove(
            &self,
            _: &Desk,
            _: &App,
            ticked: &[What],
            _: &dyn Fn() -> Result<(), String>,
            progress: &mut dyn FnMut(u32, u32) -> bool,
        ) -> Outcome {
            progress(0, ticked.len() as u32);
            self.removed.lock().unwrap().extend_from_slice(ticked);
            let kept = ticked
                .iter()
                .filter(|w| matches!(w, What::Folder(p) if p.ends_with("Kept")));
            let kept: Vec<_> = kept.map(|w| (w.clone(), "locked".into())).collect();
            Outcome {
                files: (ticked.len() - kept.len()) as u32,
                kept,
                ..Outcome::default()
            }
        }
    }

    fn app(how: How) -> App {
        App {
            id: "m:Foo".into(),
            origin: Origin::Machine,
            name: "Foo".into(),
            publisher: "Acme".into(),
            version: "1".into(),
            size: None,
            date: None,
            last_used: None,
            icon: None,
            folder: Some(r"C:\a\Later".into()),
            named: true,
            how,
        }
    }

    fn command() -> App {
        app(How::Command("x".into()))
    }

    fn step(s: &Shared) -> Option<Step> {
        lock(&s.uninstall).as_ref().map(|f| f.step.clone())
    }

    fn wait(s: &Shared, is: impl Fn(&Step) -> bool) -> Step {
        for _ in 0..2000 {
            if let Some(now) = step(s).filter(|st| is(st)) {
                return now;
            }
            sleep(Duration::from_millis(5));
        }
        panic!("still {:?}", step(s));
    }

    fn events(s: &Arc<Shared>) -> Vec<(u32, String)> {
        on_db(s, |db| {
            let mut all = db
                .prepare("SELECT n,detail FROM event WHERE kind=26")
                .unwrap();
            let rows = all.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
            rows.map(Result::unwrap).collect()
        })
        .unwrap()
    }

    /// Uninstalled, or with only its entry left, and then installed again while the page was open.
    #[test]
    fn an_app_that_is_installed_again_is_left_alone() {
        const AGAIN: &str = "Foo is installed again.";
        let (s, dir, thread) = test_writer("uninstall-again");
        let has = |entry: &str, gone| {
            let entry = entry.into();
            Ok(Listed { entry, gone })
        };
        let none = || Ok(Listed::default());
        let finds = |how, forced, hands: &Fake| {
            begin_with(&s, app(how), forced, hands.clone()).unwrap();
            let end = wait(&s, |s| {
                matches!(
                    s,
                    Step::Finds(..) | Step::Failed(_) | Step::StillInstalled(_)
                )
            });
            match end {
                Step::Finds(all, _) => Ok(all.into_iter().map(|f| f.what).collect::<Vec<_>>()),
                Step::Failed(why) => Err(why),
                _ => Ok(Vec::new()),
            }
        };
        // How many went, or why none was tried.
        let remove = |what: &[What], hands: &Fake| {
            let before = lock(&hands.removed).len();
            remove_with(&s, what.to_vec(), hands.clone());
            match wait(&s, |s| matches!(s, Step::Done(_) | Step::Failed(_))) {
                Step::Failed(why) => {
                    assert_eq!(lock(&hands.removed).len(), before);
                    Err(why)
                }
                _ => Ok(lock(&hands.removed).len() - before),
            }
        };
        let x = || How::Command("x".into());

        // (at the end of the uninstaller, when Remove is pressed, what that does)
        let unknown = "It could not be checked whether Foo is installed again. No.";
        for (first, then, want) in [
            (none(), none(), Ok(2)),
            (none(), has("e", false), Err(AGAIN)),
            (none(), has("e", true), Err(AGAIN)),
            (none(), Err("No.".into()), Err(unknown)),
            // The entry stayed.
            (has("e", true), has("e", true), Ok(2)),
            (has("e", true), none(), Ok(2)),
            (has("e", true), has("e", false), Err(AGAIN)),
            (has("e", true), has("e2", true), Err(AGAIN)),
        ] {
            let hands = fake(gone());
            *lock(&hands.listed) = first;
            let found = finds(x(), false, &hands).unwrap();
            *lock(&hands.listed) = then;
            assert_eq!(remove(&found, &hands), want.map_err(String::from));
            close(&s);
        }
        // Again there before anything was looked for, or not to be told.
        let hands = fake(gone());
        *lock(&hands.listed) = has("e", false);
        assert_eq!(finds(x(), false, &hands), Err(AGAIN.into()));
        *lock(&hands.listed) = Err("No.".into());
        assert_eq!(finds(x(), false, &hands), Err("No.".into()));

        // "Try the rest again".
        let hands = fake(gone());
        let found = finds(x(), false, &hands).unwrap();
        assert_eq!(remove(&found, &hands), Ok(2));
        *lock(&hands.listed) = has("e", false);
        assert_eq!(remove(&found, &hands), Err(AGAIN.into()));

        // Without its uninstaller, which was gone in the list and is there by now.
        let hands = fake(gone());
        *lock(&hands.listed) = has("e", false);
        assert_eq!(finds(How::Missing, true, &hands), Err(AGAIN.into()));
        // Once the entry went, the same one is a new one.
        *lock(&hands.listed) = has("e", true);
        let found = finds(How::Missing, true, &hands).unwrap();
        assert_eq!(remove(&found, &hands), Ok(3));
        assert_eq!(remove(&found, &hands), Err(AGAIN.into()));

        // Its uninstaller is there and failed.
        for (then, last, want) in [
            (has("e", false), has("e", false), Ok(3)),
            (has("e", false), has("e", true), Ok(3)),
            (has("e", false), has("e2", false), Err(AGAIN)),
            (has("e2", false), none(), Err(AGAIN)),
        ] {
            let hands = fake(still(false));
            *lock(&hands.listed) = has("e", false);
            assert_eq!(finds(x(), false, &hands), Ok(Vec::new()));
            *lock(&hands.listed) = then;
            let found = finds(x(), true, &hands);
            *lock(&hands.listed) = last;
            let end = found.and_then(|f| remove(&f, &hands));
            assert_eq!(end, want.map_err(String::from));
            close(&s);
        }

        s.writer.get().unwrap().send(WriterMsg::Stop).unwrap();
        thread.join().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn nothing_goes_while_an_update_is_installed() {
        let s = Shared::new(None);
        update::load::tests::pretend_installing(&s);
        assert_eq!(
            begin_with(&s, command(), false, fake(gone())),
            Err(update::INSTALLING.into())
        );
        assert_eq!(step(&s), None);
        // Also what was found or kept before.
        let what = What::Folder(r"C:\x".into());
        *lock(&s.uninstall) = Some(Flow {
            app: command(),
            step: Step::Done(Outcome {
                kept: vec![(what.clone(), "why".into())],
                ..Outcome::default()
            }),
        });
        remove_with(&s, vec![what], fake(gone()));
        assert!(matches!(step(&s), Some(Step::Done(_))));
        assert!(matches!(&lock(&s.notices)[..], [Notice::Say { .. }]));
    }

    #[test]
    fn every_step_and_way_out() {
        let (s, dir, thread) = test_writer("uninstall-flow");
        let refused = app(How::Refused("no"));
        assert_eq!(
            begin_with(&s, refused, false, fake(gone())),
            Err("no".into())
        );
        assert!(begin_with(&s, command(), true, fake(gone())).is_err());

        // Waiting is given up: still there, and not to be removed without its uninstaller.
        let slow = Fake {
            hangs: true,
            ..fake(still(false))
        };
        let hangs = |id: &str, how| App {
            id: id.into(),
            ..app(how)
        };
        let x = || How::Command("x".into());
        begin_with(&s, hangs("m:1", x()), false, slow.clone()).unwrap();
        wait(&s, |s| matches!(s, Step::Running { .. }));
        assert_eq!(
            begin_with(&s, command(), false, fake(gone())),
            Err(BUSY.into())
        );
        stop_waiting(&s);
        wait(&s, |s| matches!(s, Step::StillInstalled(_)));
        assert!(begin_with(&s, hangs("m:1", x()), true, fake(gone())).is_err());
        close(&s);
        assert_eq!(step(&s), None);
        // The page is closed while it runs.
        begin_with(&s, hangs("m:2", x()), false, slow).unwrap();
        wait(&s, |s| matches!(s, Step::Running { .. }));
        close(&s);
        sleep(Duration::from_millis(100)); // or the next one takes its "stop" away
                                           // Neither way does another try that fails lead around it.
        for id in ["m:1", "m:2"] {
            begin_with(&s, hangs(id, x()), false, fake(still(false))).unwrap();
            wait(&s, |s| matches!(s, Step::StillInstalled(_)));
            assert!(!may_force(&s), "{id}");
            assert!(begin_with(&s, hangs(id, x()), true, fake(gone())).is_err());
            close(&s);
            let gone_now = hangs(id, How::Missing);
            assert!(begin_with(&s, gone_now, true, fake(gone())).is_err());
        }

        // One that never started does not count as running.
        let fails = Fake {
            fails: true,
            ..fake(gone())
        };
        begin_with(&s, command(), false, fails).unwrap();
        wait(&s, |s| matches!(s, Step::Failed(_)));
        close(&s);

        // It failed, so it may be forced; its entry is then a find.
        begin_with(&s, command(), false, fake(still(false))).unwrap();
        wait(&s, |s| matches!(s, Step::StillInstalled(_)));
        begin_with(&s, command(), true, fake(gone())).unwrap();
        let Step::Finds(finds, notes) = wait(&s, |s| matches!(s, Step::Finds(..))) else {
            unreachable!()
        };
        // What goes at the next restart is not offered.
        assert_eq!((finds.len(), notes.restart), (3, true));
        assert!(matches!(finds[2].what, What::Key(..)));
        assert!(events(&s).is_empty());
        close(&s);
        // Cancelled by the user: no.
        begin_with(&s, command(), false, fake(still(true))).unwrap();
        wait(&s, |s| matches!(s, Step::StillInstalled(_)));
        assert!(begin_with(&s, command(), true, fake(gone())).is_err());
        close(&s);

        let hands = fake(gone());
        begin_with(&s, command(), false, hands.clone()).unwrap();
        let Step::Finds(finds, _) = wait(&s, |s| matches!(s, Step::Finds(..))) else {
            unreachable!()
        };
        assert_eq!(events(&s).len(), 1);
        // Only what was found goes.
        let mut ticked: Vec<What> = finds.iter().map(|f| f.what.clone()).collect();
        ticked.push(What::Folder(r"C:\Windows".into()));
        remove_with(&s, ticked.clone(), hands.clone());
        let Step::Done(done) = wait(&s, |s| matches!(s, Step::Done(_))) else {
            unreachable!()
        };
        assert_eq!((done.files, done.kept.len()), (1, 1));
        assert_eq!(hands.removed.lock().unwrap().len(), 2);
        // Still one event, now with what was removed.
        let all = events(&s);
        assert_eq!((all.len(), all[0].0), (1, 1));
        assert!(all[0].1.contains("Publisher: Acme") && all[0].1.contains("Not removed: 1"));
        // "Try again" takes only what was kept.
        remove_with(&s, ticked, hands.clone());
        wait(&s, |s| matches!(s, Step::Done(d) if d.files == 0));
        assert_eq!(hands.removed.lock().unwrap().len(), 3);
        // A finished one does not stand in the way of the next.
        begin_with(&s, app(How::Missing), true, fake(gone())).unwrap();
        wait(&s, |s| matches!(s, Step::Finds(..)));
        close(&s);
        remove_with(&s, Vec::new(), hands);
        assert_eq!(step(&s), None);

        s.writer.get().unwrap().send(WriterMsg::Stop).unwrap();
        thread.join().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }
}
