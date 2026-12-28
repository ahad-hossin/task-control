//! The one thread that waits for every notification of Windows. E2.
//!
//! The thread asks `consent`, `system`, `browsers` and `winlog` once for their `sources`, and
//! sleeps until one of their handles is signalled. Nothing is polled; the only timer runs once an
//! hour.
//!
//! No change is lost or told twice, wherever the program ends: a source is armed before it is
//! scanned, and the events of a scan are stored in one transaction with what the scan has seen
//! (the table `baseline`). Until that is committed the scan counts as not done.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rusqlite::Connection;
use windows::core::{Owned, Result, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HANDLE, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Registry::{
    RegNotifyChangeKeyValue, RegOpenKeyExW, HKEY, KEY_NOTIFY, REG_NOTIFY_FILTER,
    REG_NOTIFY_THREAD_AGNOSTIC,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, ResetEvent, SetEvent, SetThreadPriority,
    WaitForMultipleObjects, WaitForSingleObject, THREAD_MODE_BACKGROUND_BEGIN,
    THREAD_MODE_BACKGROUND_END,
};

use super::{browsers, consent, store, system, winlog, Event, Kind, Who};
use crate::alerts;
use crate::lang;
use crate::recorder::{join_within, Reply, Shared};

/// Everything is armed and scanned again this often: new browser profiles, and what failed.
const HOUR: Duration = Duration::from_secs(3600);
/// What is missing in a scan is gone if it is still missing after this.
const GONE: Duration = Duration::from_secs(10);
/// A source that never rests is scanned after this many settle times.
const RESTLESS: u32 = 5;
/// Scans that fail in a row before the source has to wait for a signal or the hour.
const TRIES: u32 = 3;
/// shortcut: up to this long after a pause until what happened in it is looked at; let whoever
/// ends the pause wake the thread if that is too slow.
const PAUSED: Duration = Duration::from_secs(60);
/// Windows waits for 64 handles at most, and one is ours.
const MAX_HANDLES: usize = 63;

/// Something that can change, and what its changes mean.
///
/// What it saw last belongs into `Ctx` and not into the source: when a scan fails, or its events
/// cannot be stored, `Ctx` is as it was before and the scan is done again.
pub trait Source {
    /// Quiet time to wait after a signal.
    const SETTLE: Duration;
    /// Asks Windows to signal these at the next change. Called before the first scan, after each
    /// signal and once an hour. Returns all handles of the source each time, also those that are
    /// still waiting, and they stay open until the next call.
    fn arm(&mut self) -> Vec<HANDLE>;
    /// Some time after a signal, once at the start and once an hour. On an error, and whatever
    /// cannot be read completely is one, nothing has changed and it is tried again.
    fn scan(&mut self, ctx: &mut Ctx) -> Result<Vec<Event>>;
}

/// A `Source` as one of a list: a trait with a constant cannot be behind a pointer. Every
/// `Source` is one.
pub trait AnySource {
    fn settle(&self) -> Duration;
    fn arm(&mut self) -> Vec<HANDLE>;
    fn scan(&mut self, ctx: &mut Ctx) -> Result<Vec<Event>>;
}

impl<S: Source> AnySource for S {
    fn settle(&self) -> Duration {
        S::SETTLE
    }

    fn arm(&mut self) -> Vec<HANDLE> {
        Source::arm(self)
    }

    fn scan(&mut self, ctx: &mut Ctx) -> Result<Vec<Event>> {
        Source::scan(self, ctx)
    }
}

/// What each detector file gives the thread. Called on the thread, so nothing has to be `Send`.
pub type Sources = Vec<Box<dyn AnySource>>;

/// Keys and values that differ from the scan before.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Diff {
    pub added: Vec<(String, String)>,
    /// Key, value before, value now.
    pub changed: Vec<(String, String, String)>,
    /// What two scans, at least 10 seconds apart, did not find.
    pub removed: Vec<(String, String)>,
}

/// What the detectors saw last: the table `baseline`. Changes count once the scan is stored.
#[derive(Default)]
pub struct Ctx {
    /// Time since the thread began, set before each scan. Tests of `Diff::removed` move it on.
    pub now: Duration,
    seen: HashMap<String, BTreeMap<String, String>>,
    /// The value each entry had before this scan touched it.
    before: BTreeMap<(String, String), Option<String>>,
    /// Entries that were not found, and since when.
    missing: HashMap<(String, String), Duration>,
    again: Option<Duration>,
}

impl Ctx {
    /// Compares with the scan before and remembers this one. Empty on the first run of `src`.
    /// No key may be empty. An entry that is missing is kept, and the source is scanned again
    /// after 10 seconds: only then is it in `removed`.
    pub fn diff(&mut self, src: &str, now: Vec<(String, String)>) -> Diff {
        let first = self.get(src, "").is_none();
        let now: BTreeMap<_, _> = now.into_iter().filter(|(k, _)| !k.is_empty()).collect();
        let old = self.seen.get(src).cloned().unwrap_or_default();
        let mut d = Diff::default();
        for (key, value) in &old {
            if key.is_empty() || now.contains_key(key) {
                continue;
            }
            let at = (src.to_owned(), key.clone());
            let gone = self.now - *self.missing.entry(at).or_insert(self.now);
            if first || gone >= GONE {
                self.put(src, key, None);
                d.removed.push((key.clone(), value.clone()));
            } else {
                self.again(GONE - gone);
            }
        }
        for (key, value) in now {
            self.missing.remove(&(src.to_owned(), key.clone()));
            match old.get(&key) {
                Some(was) if *was == value => continue,
                Some(was) => d.changed.push((key.clone(), was.clone(), value.clone())),
                None => d.added.push((key.clone(), value.clone())),
            }
            self.put(src, &key, Some(value));
        }
        if first {
            self.put(src, "", Some(String::new()));
            return Diff::default();
        }
        d
    }

    pub fn get(&self, src: &str, key: &str) -> Option<&str> {
        self.seen.get(src)?.get(key).map(String::as_str)
    }

    pub fn set(&mut self, src: &str, key: &str, value: String) {
        self.put(src, key, Some(value));
    }

    /// Removes all of `src`, so that its next `diff` is a first one.
    pub fn forget(&mut self, src: &str) {
        let keys: Vec<_> = self
            .seen
            .get(src)
            .into_iter()
            .flat_map(|s| s.keys())
            .cloned()
            .collect();
        for key in keys {
            self.put(src, &key, None);
        }
    }

    /// Asks for one more scan of this source, this long after the present one at the latest.
    pub fn again(&mut self, after: Duration) {
        self.again = Some(self.again.map_or(after, |a| a.min(after)));
    }

    fn put(&mut self, src: &str, key: &str, value: Option<String>) {
        let all = self.seen.entry(src.to_owned()).or_default();
        let old = match value {
            Some(v) => all.insert(key.to_owned(), v),
            None => all.remove(key),
        };
        let at = (src.to_owned(), key.to_owned());
        self.before.entry(at).or_insert(old);
    }

    /// What this scan has to write. `None`: the row goes.
    fn changes(&self) -> Vec<(String, String, Option<String>)> {
        let all = self.before.iter().map(|((src, key), was)| {
            let is = self.get(src, key);
            (is != was.as_deref()).then(|| (src.clone(), key.clone(), is.map(str::to_owned)))
        });
        all.flatten().collect()
    }

    /// The scan is stored.
    fn keep(&mut self) {
        self.before.clear();
        let seen = &self.seen;
        let known =
            |(src, key): &(String, String)| seen.get(src).is_some_and(|s| s.contains_key(key));
        self.missing.retain(|at, _| known(at));
    }

    /// The scan never was.
    fn take_back(&mut self) {
        for ((src, key), was) in std::mem::take(&mut self.before) {
            let all = self.seen.entry(src).or_default();
            match was {
                Some(v) => all.insert(key, v),
                None => all.remove(&key),
            };
        }
    }
}

/// More than 5 events of one scan become one, which lists up to 50. Each kind counts for itself,
/// so that no event says "added" for something removed. `title` is the subject of the one event,
/// as in "7 services". Events with `n` 0 stay as they are.
pub fn few(evs: Vec<Event>, title: &str) -> Vec<Event> {
    let new = |kind: Kind| evs.iter().filter(move |e| e.kind == kind && e.n > 0);
    let mut out: Vec<Event> = Vec::new();
    for ev in &evs {
        let (kind, count) = (ev.kind, new(ev.kind).count());
        if ev.n == 0 || count <= 5 {
            out.push(ev.clone());
        } else if !out.iter().any(|e| e.kind == kind && e.n > 0) {
            let mut lines: Vec<_> = new(kind).take(50).map(|e| e.subject.clone()).collect();
            if count > 50 {
                lines.push(format!("And {} more", count - 50)); // lang: no
            }
            out.push(Event {
                t: new(kind).map(|e| e.t).min().unwrap_or(ev.t),
                until: new(kind).map(|e| e.until).max().unwrap_or(ev.until),
                kind,
                who: Who::Nobody,
                key: title.to_owned(),
                subject: title.to_owned(),
                detail: lines.join("\n"),
                n: new(kind).fold(0, |n, e| n.saturating_add(e.n)),
            });
        }
    }
    out
}

/// Runs `f` at the priority threads normally have. The events thread gives way to everything, so
/// it must not hold a lock of `Shared` outside of this: under full load whoever waits for the
/// lock, such as the sampler, would wait for seconds.
pub fn at_normal<T>(f: impl FnOnce() -> T) -> T {
    // SAFETY: plain calls on the current thread. The first fails where the thread has the normal
    // priority already.
    let low = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END) }.is_ok();
    let out = f();
    if low {
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
    }
    out
}

/// A Windows event that stays signalled until it is reset.
struct Signal(Owned<HANDLE>);

// SAFETY: an event handle is a number valid in every thread of the process.
unsafe impl Send for Signal {}
unsafe impl Sync for Signal {}

impl Signal {
    fn new() -> Signal {
        // SAFETY: the new handle is owned here and nowhere else.
        let event =
            unsafe { CreateEventW(None, true, false, PCWSTR::null()).map(|h| Owned::new(h)) };
        Signal(event.expect("no event could be made"))
    }

    fn set(&self) {
        // SAFETY: the handle is open as long as `self`.
        let _ = unsafe { SetEvent(*self.0) };
    }

    fn reset(&self) {
        // SAFETY: as in `set`.
        let _ = unsafe { ResetEvent(*self.0) };
    }
}

pub(super) fn signalled(h: HANDLE) -> bool {
    // SAFETY: a wait of no time. A handle that is not one makes it fail.
    unsafe { WaitForSingleObject(h, 0) == WAIT_OBJECT_0 }
}

/// A registry key to watch, for `Source::arm`.
pub struct KeyWatch {
    root: HKEY,
    path: HSTRING,
    tree: bool,
    what: REG_NOTIFY_FILTER,
    key: Option<Owned<HKEY>>,
    event: Signal,
}

impl KeyWatch {
    /// `tree`: with all keys below it.
    pub fn new(root: HKEY, path: &str, tree: bool, what: REG_NOTIFY_FILTER) -> KeyWatch {
        KeyWatch {
            root,
            path: path.into(),
            tree,
            what: what | REG_NOTIFY_THREAD_AGNOSTIC,
            key: None,
            event: Signal::new(),
        }
    }

    /// The handle that is signalled at the next change, and at a change since the last signal.
    /// `None` while the key is not there or may not be read.
    pub fn arm(&mut self) -> Option<HANDLE> {
        if self.key.is_some() && !signalled(*self.event.0) {
            return Some(*self.event.0); // still waiting
        }
        self.event.reset();
        // The key may have been deleted and made again: then the open one is of no use.
        for _ in 0..2 {
            if self.key.is_none() {
                let mut key = HKEY::default();
                // SAFETY: `key` is owned here if and only if the call works.
                let opened = unsafe {
                    RegOpenKeyExW(self.root, &self.path, None, KEY_NOTIFY, &mut key)
                        .ok()
                        .map(|()| Owned::new(key))
                };
                self.key = Some(opened.ok()?);
            }
            let key = **self.key.as_ref()?;
            // SAFETY: both handles are open, and stay so while Windows holds the event.
            let res = unsafe {
                RegNotifyChangeKeyValue(key, self.tree, self.what, Some(*self.event.0), true)
            };
            if res.is_ok() {
                return Some(*self.event.0);
            }
            self.key = None;
            // Closing a key signals what still waits for it.
            self.event.reset();
        }
        None
    }
}

/// The running thread.
pub struct Watcher {
    stop: Arc<Signal>,
    thread: Option<JoinHandle<()>>,
}

impl Watcher {
    /// Ends the thread and waits for it, at most 500 ms.
    pub fn stop(self) {
        self.stop.set();
        // One that hangs in Windows is left behind: what it has seen is not lost, as the next run
        // sees it again.
        if let Some(thread) = self.thread {
            join_within(thread, Duration::from_millis(500));
        }
    }
}

pub fn start(shared: &Arc<Shared>) -> Watcher {
    start_with(shared, |shared| {
        let mut all = consent::sources(shared);
        all.extend(system::sources(shared));
        all.extend(browsers::sources(shared));
        all.extend(winlog::sources(shared));
        all
    })
}

pub(super) fn start_with(
    shared: &Arc<Shared>,
    sources: impl FnOnce(&Arc<Shared>) -> Sources + Send + 'static,
) -> Watcher {
    let stop = Arc::new(Signal::new());
    let mut run = Run {
        shared: shared.clone(),
        stop: stop.clone(),
        answered: Arc::new(Signal::new()),
        begun: Instant::now(),
        ctx: Ctx::default(),
        wakes: 0,
    };
    let thread = std::thread::Builder::new()
        .name("events".into())
        .spawn(move || {
            // SAFETY: plain call on the current thread. Failing leaves the priority as it is.
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
            // What it finds is stored.
            let _ = lang::english(|| run.all(sources));
            #[cfg(test)]
            run.shared.hooks.report("events", run.wakes);
        });
    Watcher {
        stop,
        thread: thread.ok(),
    }
}

/// The thread has to end: it was told to, or nothing is stored.
struct End;

/// The other end of a question to the writer thread. Dropped with or without an answer it wakes
/// the thread that asked; the sender goes first, so by then the answer is there or never comes.
struct Asked<T> {
    tx: Sender<T>,
    _bell: Bell,
}

struct Bell(Arc<Signal>);

impl Drop for Bell {
    fn drop(&mut self) {
        self.0.set();
    }
}

impl<T> Asked<T> {
    fn answer(self, value: T) {
        let _ = self.tx.send(value);
    }
}

/// A source and what is planned for it.
struct Watched {
    source: Box<dyn AnySource>,
    handles: Vec<HANDLE>,
    /// The signal it is settling after. Until the scan nobody waits for its handles.
    signal: Option<Instant>,
    /// Time of the next scan.
    due: Option<Instant>,
    fails: u32,
}

struct Run {
    shared: Arc<Shared>,
    stop: Arc<Signal>,
    answered: Arc<Signal>,
    begun: Instant,
    ctx: Ctx,
    /// How often the thread was woken.
    wakes: u64,
}

impl Run {
    fn all(
        &mut self,
        sources: impl FnOnce(&Arc<Shared>) -> Sources,
    ) -> std::result::Result<(), End> {
        self.load()?;
        let mut all: Vec<_> = sources(&self.shared)
            .into_iter()
            .map(|source| Watched {
                source,
                handles: Vec::new(),
                signal: None,
                due: None,
                fails: 0,
            })
            .collect();
        let mut hour = Instant::now();
        loop {
            let now = Instant::now();
            if now >= hour {
                hour = now + HOUR;
                for w in all.iter_mut().filter(|w| w.signal.is_none()) {
                    w.handles = w.source.arm();
                    w.due = Some(now);
                    w.fails = 0;
                }
            }
            let paused = self.shared.paused.load(Relaxed);
            if !paused {
                for w in &mut all {
                    if w.due.is_some_and(|due| due <= Instant::now()) {
                        self.look(w)?;
                    }
                }
            }
            let next = all.iter().filter_map(|w| w.due).min();
            let next = match next {
                Some(_) if paused => hour.min(Instant::now() + PAUSED),
                Some(due) => hour.min(due),
                None => hour,
            };
            self.wait(&mut all, next)?;
        }
    }

    /// Waits for a signal, until `next`.
    fn wait(&mut self, all: &mut [Watched], next: Instant) -> std::result::Result<(), End> {
        let (mut handles, mut of) = (vec![*self.stop.0], vec![0]);
        for (i, w) in all.iter().enumerate().filter(|(_, w)| w.signal.is_none()) {
            handles.extend(&w.handles);
            of.resize(handles.len(), i);
        }
        // shortcut: handles past the 63rd are only looked at once an hour. The detectors have
        // about 40; a second thread is needed if they ever have more.
        handles.truncate(1 + MAX_HANDLES);
        let left = next.saturating_duration_since(Instant::now());
        // Rounded up, or the last part of a millisecond would be spent in circles.
        let ms = left
            .as_micros()
            .div_ceil(1000)
            .min(u128::from(u32::MAX - 1)) as u32;
        // SAFETY: between 1 and 64 handles.
        let woken = unsafe { WaitForMultipleObjects(&handles, false, ms) };
        self.wakes += 1;
        if woken == WAIT_FAILED {
            // One is not a handle any more. Its source is left to the hour; if it cannot be found
            // all are, rather than going round without a rest.
            // SAFETY: a wait of no time.
            let bad = |h: &HANDLE| unsafe { WaitForSingleObject(*h, 0) } == WAIT_FAILED;
            let found = all.iter().any(|w| w.handles.iter().any(bad));
            for w in all.iter_mut() {
                if !found || w.handles.iter().any(bad) {
                    w.handles.clear();
                }
            }
        } else if woken != WAIT_TIMEOUT {
            let i = (woken.0 - WAIT_OBJECT_0.0) as usize;
            if i == 0 {
                return Err(End);
            }
            let Some(w) = of.get(i).and_then(|&i| all.get_mut(i)) else {
                return Ok(());
            };
            let now = Instant::now();
            // At once, so that what comes while it settles is noticed.
            w.handles = w.source.arm();
            w.signal = Some(now);
            w.due = Some(now + w.source.settle());
        }
        Ok(())
    }

    /// Scans a source, unless it has not settled yet.
    fn look(&mut self, w: &mut Watched) -> std::result::Result<(), End> {
        if signalled(*self.stop.0) {
            return Err(End);
        }
        let settle = w.source.settle();
        if let Some(first) = w.signal {
            if w.handles.iter().any(|&h| signalled(h)) {
                w.handles = w.source.arm();
                let now = Instant::now();
                if now < first + settle * RESTLESS {
                    w.due = Some(now + settle);
                    return Ok(());
                }
            }
        }
        w.signal = None;
        w.due = None;
        self.ctx.now = self.begun.elapsed();
        self.ctx.again = None;
        let stored = match w.source.scan(&mut self.ctx) {
            Ok(evs) => self.store(evs),
            Err(_) => Ok(false),
        };
        if matches!(stored, Ok(true)) {
            self.ctx.keep();
            w.fails = 0;
            w.due = self.ctx.again.map(|after| Instant::now() + after);
        } else {
            self.ctx.take_back();
            w.fails = w.fails.saturating_add(1);
            w.due = (w.fails < TRIES).then(|| Instant::now() + settle);
        }
        stored.map(|_| ())
    }

    /// Stores events and what the scan has seen, all or nothing. False if that did not work.
    fn store(&mut self, evs: Vec<Event>) -> std::result::Result<bool, End> {
        let changes = self.ctx.changes();
        if evs.is_empty() && changes.is_empty() {
            return Ok(true);
        }
        let shared = self.shared.clone();
        self.ask(move |conn| {
            let tx = conn.unchecked_transaction()?;
            store::put(&tx, &evs)?;
            for (src, key, value) in &changes {
                match value {
                    Some(v) => tx
                        .prepare_cached("INSERT OR REPLACE INTO baseline VALUES(?1,?2,?3)")?
                        .execute((src, key, v))?,
                    None => tx
                        .prepare_cached("DELETE FROM baseline WHERE src=?1 AND key=?2")?
                        .execute((src, key))?,
                };
            }
            tx.commit()?;
            if !evs.is_empty() {
                // It is stored, whether or not it can be counted.
                let _ = store::refresh(&shared, conn);
                alerts::on_events(&shared, conn, &evs);
            }
            Ok(())
        })
        .map(|res| res.is_ok())
    }

    /// Reads what earlier runs have seen. Without it nothing can be compared, so nothing is.
    fn load(&mut self) -> std::result::Result<(), End> {
        for _ in 0..TRIES {
            let rows = self.ask(|conn| {
                let mut stmt = conn.prepare("SELECT src,key,value FROM baseline")?;
                let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                rows.collect::<rusqlite::Result<Vec<(String, String, String)>>>()
            })?;
            if let Ok(rows) = rows {
                for (src, key, value) in rows {
                    self.ctx.seen.entry(src).or_default().insert(key, value);
                }
                return Ok(());
            }
        }
        Err(End)
    }

    /// Runs `job` on the writer thread and waits for its result, which can take until the file is
    /// open. The end of the program is not held up: a job that is still waiting is done or
    /// dropped as a whole.
    fn ask<T: Send + 'static>(
        &mut self,
        job: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> std::result::Result<rusqlite::Result<T>, End> {
        self.answered.reset();
        let (tx, rx) = channel();
        let asked = Asked {
            tx,
            _bell: Bell(self.answered.clone()),
        };
        self.shared.write_db(Box::new(move |db| {
            let res = job(db.conn());
            // The writer sets a damaged file aside, and only an error tells it.
            let end = match &res {
                Err(rusqlite::Error::SqliteFailure(e, _)) => {
                    Err(rusqlite::Error::SqliteFailure(*e, None))
                }
                _ => Ok(Reply::Done),
            };
            asked.answer(res);
            end
        }));
        // SAFETY: two open handles.
        let woken =
            unsafe { WaitForMultipleObjects(&[*self.stop.0, *self.answered.0], false, u32::MAX) };
        if woken == WAIT_OBJECT_0 {
            return Err(End);
        }
        // No answer: the job was dropped, so nothing is stored in this run.
        rx.try_recv().map_err(|_| End)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::events::store::{page, Filter};
    use crate::events::{on_db, record, test_writer, unread};
    use crate::recorder::{in_child, lock, WriterMsg};
    use std::sync::atomic::{AtomicBool, AtomicU32};
    use std::sync::Mutex;
    use std::thread::sleep;
    use windows::Win32::System::Registry::{
        RegDeleteTreeW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_NOTIFY_CHANGE_LAST_SET,
        REG_NOTIFY_CHANGE_NAME, REG_QWORD,
    };

    const MS: Duration = Duration::from_millis(1);

    pub fn until(done: impl Fn() -> bool) {
        let begun = Instant::now();
        while !done() {
            assert!(begun.elapsed() < 30_000 * MS, "it does not happen");
            sleep(5 * MS);
        }
    }

    /// A key of our own under `HKCU\Software\TaskControlTest`, deleted at the end.
    pub struct TestKey {
        pub path: String,
    }

    impl TestKey {
        pub fn new(name: &str) -> TestKey {
            let path = format!(r"Software\TaskControlTest\{}-{name}", std::process::id());
            let key = TestKey { path };
            key.set("", "made", 1);
            key
        }

        pub fn set(&self, below: &str, name: &str, value: u64) {
            let path = HSTRING::from(format!("{}\\{below}", self.path).trim_end_matches('\\'));
            let from = Some((&raw const value).cast());
            let name = HSTRING::from(name);
            unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &path, &name, REG_QWORD.0, from, 8) }
                .ok()
                .unwrap();
        }

        pub fn delete(&self) {
            let path = HSTRING::from(&self.path);
            let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &path) };
        }
    }

    impl Drop for TestKey {
        fn drop(&mut self) {
            self.delete();
            // Goes only when no other test has a key in it.
            use windows::Win32::System::Registry::RegDeleteKeyW;
            let parent = HSTRING::from(r"Software\TaskControlTest");
            let _ = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, &parent) };
        }
    }

    /// What a test does with a source that runs on the thread.
    struct Knobs {
        event: Signal,
        /// What there is to see.
        list: Mutex<Vec<String>>,
        scans: AtomicU32,
        arms: AtomicU32,
        fail: AtomicBool,
    }

    impl Knobs {
        fn new() -> Arc<Knobs> {
            Arc::new(Knobs {
                event: Signal::new(),
                list: Mutex::default(),
                scans: AtomicU32::new(0),
                arms: AtomicU32::new(0),
                fail: AtomicBool::new(false),
            })
        }

        fn scans(&self) -> u32 {
            self.scans.load(Relaxed)
        }

        fn add(&self, key: &str) {
            lock(&self.list).push(key.into());
            self.event.set();
        }
    }

    struct Test<const SETTLE_MS: u64>(&'static str, Arc<Knobs>);

    impl<const SETTLE_MS: u64> Source for Test<SETTLE_MS> {
        const SETTLE: Duration = Duration::from_millis(SETTLE_MS);

        fn arm(&mut self) -> Vec<HANDLE> {
            self.1.arms.fetch_add(1, Relaxed);
            self.1.event.reset();
            vec![*self.1.event.0]
        }

        fn scan(&mut self, ctx: &mut Ctx) -> Result<Vec<Event>> {
            let list = lock(&self.1.list)
                .iter()
                .map(|k| (k.clone(), "1".into()))
                .collect();
            let fail = self.1.fail.load(Relaxed);
            // Counted last: a test that waits for the count changes the list and `fail` after it.
            self.1.scans.fetch_add(1, Relaxed);
            let d = ctx.diff(self.0, list);
            // Half way: `ctx` has been changed already.
            if fail {
                return Err(windows::Win32::Foundation::E_FAIL.into());
            }
            Ok(d.added.iter().map(|(key, _)| event(key)).collect())
        }
    }

    fn event(key: &str) -> Event {
        Event {
            t: 1000,
            until: 1000,
            kind: Kind::StartupAdded,
            who: Who::Nobody,
            key: key.into(),
            subject: key.into(),
            detail: String::new(),
            n: 1,
        }
    }

    /// Key and count of every stored event, oldest first.
    fn stored(shared: &Arc<Shared>) -> Vec<(String, u32)> {
        let all = on_db(shared, |c| {
            page(c, &Filter::default(), None, 100_000).unwrap()
        })
        .unwrap();
        all.into_iter().rev().map(|s| (s.ev.key, s.ev.n)).collect()
    }

    fn sql(shared: &Arc<Shared>, sql: &'static str) {
        on_db(shared, move |c| c.execute_batch(sql).unwrap()).unwrap();
    }

    fn close(shared: Arc<Shared>, dir: std::path::PathBuf, writer: JoinHandle<()>) {
        shared.writer.get().unwrap().send(WriterMsg::Stop).unwrap();
        writer.join().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn diff_is_silent_first_and_sure_of_what_is_gone() {
        let mut ctx = Ctx::default();
        assert_eq!(
            ctx.diff("a", pairs(&[("x", "1"), ("y", "1")])),
            Diff::default()
        );
        // A source of its own is silent as well, also when it has nothing at first.
        assert_eq!(ctx.diff("b", Vec::new()), Diff::default());
        assert_eq!(
            ctx.diff("b", pairs(&[("x", "1")])).added,
            pairs(&[("x", "1")])
        );

        let d = ctx.diff("a", pairs(&[("x", "2"), ("z", "1")]));
        assert_eq!(d.added, pairs(&[("z", "1")]));
        assert_eq!(d.changed, [("x".into(), "1".into(), "2".into())]);
        assert!(d.removed.is_empty());
        assert_eq!(ctx.again, Some(GONE));
        // Too early, and then not missing any more.
        ctx.now += GONE - MS;
        assert_eq!(
            ctx.diff("a", pairs(&[("x", "2"), ("z", "1")])),
            Diff::default()
        );
        assert_eq!(ctx.again, Some(MS));
        let all = pairs(&[("x", "2"), ("y", "1"), ("z", "1")]);
        assert_eq!(ctx.diff("a", all.clone()), Diff::default());
        ctx.now += GONE;
        assert_eq!(ctx.diff("a", all[..1].to_vec()), Diff::default());
        ctx.keep();
        ctx.now += GONE;
        // Told again if it could not be stored, and not if it was.
        for _ in 0..2 {
            ctx.take_back();
            assert_eq!(ctx.diff("a", all[..1].to_vec()).removed, all[1..]);
        }
        ctx.keep();
        assert_eq!(ctx.diff("a", all[..1].to_vec()), Diff::default());
        assert_eq!(ctx.diff("a", all.clone()).added, all[1..]);
    }

    #[test]
    fn a_scan_that_is_taken_back_leaves_nothing() {
        let mut ctx = Ctx::default();
        ctx.diff("a", pairs(&[("x", "1")]));
        ctx.set("log", "mark", "5".into());
        let row = |s: &str, k: &str, v: Option<&str>| (s.into(), k.into(), v.map(str::to_owned));
        let want = [
            row("a", "", Some("")),
            row("a", "x", Some("1")),
            row("log", "mark", Some("5")),
        ];
        assert_eq!(ctx.changes(), want);
        ctx.take_back();
        assert!(ctx.changes().is_empty());
        assert_eq!((ctx.get("a", ""), ctx.get("log", "mark")), (None, None));
        ctx.diff("a", pairs(&[("x", "1")]));
        ctx.keep();
        ctx.set("a", "x", "2".into());
        ctx.set("a", "x", "1".into());
        assert!(ctx.changes().is_empty());
    }

    #[test]
    fn many_become_one() {
        let evs = |n: usize| -> Vec<_> {
            let one = |i: usize| Event {
                t: 1000 + i as i64,
                until: 1000 + i as i64,
                ..event(&format!("e{i}"))
            };
            (0..n).map(one).collect()
        };
        assert_eq!(few(evs(5), "x"), evs(5));
        let one = few(evs(6), "6 items");
        assert_eq!(
            (one.len(), one[0].n, one[0].subject.as_str()),
            (1, 6, "6 items")
        );
        assert_eq!((one[0].t, one[0].until), (1000, 1005));
        let one = few(evs(300), "300 items").remove(0);
        assert_eq!((one.n, one.detail.lines().count()), (300, 51));
        assert!(one.detail.ends_with("e49\nAnd 250 more"));
        // Another kind is not mixed in, and neither is what only goes on.
        let mut mixed = evs(7);
        mixed[2].kind = Kind::ServiceRemoved;
        mixed.push(Event {
            n: 0,
            ..event("end")
        });
        let got = few(mixed, "x");
        let kinds: Vec<_> = got.iter().map(|e| (e.kind, e.n)).collect();
        let added = Kind::StartupAdded;
        assert_eq!(kinds, [(added, 6), (Kind::ServiceRemoved, 1), (added, 0)]);
    }

    #[test]
    fn many_signals_make_one_scan() {
        let (shared, dir, writer) = test_writer("signals");
        let (a, b) = (Knobs::new(), Knobs::new());
        let (a2, b2) = (a.clone(), b.clone());
        let watcher = start_with(&shared, move |_| {
            vec![
                Box::new(Test::<400>("a", a2)),
                Box::new(Test::<50>("b", b2)),
            ]
        });
        until(|| a.scans() == 1 && b.scans() == 1);
        for i in 0..100 {
            a.add(&format!("k{i}"));
            sleep(10 * MS);
        }
        until(|| stored(&shared).len() == 100);
        assert_eq!(a.scans(), 2);
        assert_eq!(b.scans(), 1);
        assert_eq!(unread(&shared), 100);

        // One that never rests is looked at all the same.
        let begun = Instant::now();
        while b.scans() < 3 {
            assert!(begun.elapsed() < 20_000 * MS);
            b.event.set();
            sleep(5 * MS);
        }
        assert!(begun.elapsed() >= 400 * MS, "{:?}", begun.elapsed());

        // Nothing is looked at in a pause, and all of it afterwards.
        sleep(500 * MS);
        shared.paused.store(true, Relaxed);
        let before = b.scans();
        b.add("in the pause");
        sleep(300 * MS);
        assert_eq!(b.scans(), before);
        shared.paused.store(false, Relaxed);
        a.event.set(); // the thread would wake by itself within a minute
        until(|| stored(&shared).len() == 101);

        let begun = Instant::now();
        watcher.stop();
        assert!(begun.elapsed() < 100 * MS, "{:?}", begun.elapsed());
        close(shared, dir, writer);
    }

    #[test]
    fn a_failure_loses_nothing_and_stays_alone() {
        let (shared, dir, writer) = test_writer("failure");
        let (a, b) = (Knobs::new(), Knobs::new());
        let (a2, b2) = (a.clone(), b.clone());
        a.fail.store(true, Relaxed);
        let watcher = start_with(&shared, move |_| {
            vec![Box::new(Test::<20>("a", a2)), Box::new(Test::<20>("b", b2))]
        });
        // Three times, and then not before something happens.
        until(|| a.scans() == TRIES && b.scans() == 1);
        b.add("b1");
        until(|| stored(&shared) == [("b1".into(), 1)]);
        sleep(200 * MS);
        assert_eq!(a.scans(), TRIES);
        // The first scan that works is the silent one.
        lock(&a.list).push("a0".into());
        a.fail.store(false, Relaxed);
        a.event.set();
        until(|| a.scans() == TRIES + 1);
        a.fail.store(true, Relaxed);
        a.add("a1");
        until(|| a.scans() == TRIES + 1 + TRIES);
        assert_eq!(stored(&shared).len(), 1);
        a.fail.store(false, Relaxed);
        a.event.set();
        until(|| stored(&shared).len() == 2);

        // The events could be stored, but what was seen could not: neither is.
        sql(
            &shared,
            "CREATE TRIGGER no BEFORE INSERT ON baseline BEGIN SELECT raise(ABORT,'no'); END",
        );
        let before = a.scans();
        a.add("a2");
        until(|| a.scans() == before + TRIES);
        sleep(100 * MS);
        assert_eq!(stored(&shared).len(), 2);
        sql(&shared, "DROP TRIGGER no");
        a.event.set();
        until(|| stored(&shared).len() == 3);
        a.event.set();
        b.event.set();
        sleep(200 * MS);
        let want = ["b1", "a1", "a2"].map(|k| (k.to_owned(), 1));
        assert_eq!(stored(&shared), want);
        watcher.stop();
        close(shared, dir, writer);
    }

    #[test]
    fn ends_when_nothing_is_stored() {
        let shared = Shared::new(None);
        let (_, writer) = crate::recorder::spawn_writer(shared.clone());
        let watcher = start_with(&shared, |_| panic!("nobody asks for sources"));
        until(|| watcher.thread.as_ref().unwrap().is_finished());
        watcher.stop();
        // Also while the file is still being opened: nobody answers.
        let shared2 = Shared::new(None);
        let (tx, _rx) = channel();
        let _ = shared2.writer.set(tx);
        let watcher = start_with(&shared2, |_| Vec::new());
        sleep(50 * MS);
        let begun = Instant::now();
        watcher.stop();
        assert!(begun.elapsed() < 100 * MS);
        shared.writer.get().unwrap().send(WriterMsg::Stop).unwrap();
        writer.join().unwrap();
    }

    #[test]
    fn a_key_signals_each_change() {
        let key = TestKey::new("watch");
        let what = REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET;
        let mut watch = KeyWatch::new(HKEY_CURRENT_USER, &key.path, true, what);
        key.set(r"sub\deep", "v", 9);
        let soon = |h| unsafe { WaitForSingleObject(h, 5000) } == WAIT_OBJECT_0;
        for i in 0..3 {
            let h = watch.arm().unwrap();
            assert!(!signalled(h));
            key.set(r"sub\deep", "v", i);
            assert!(soon(h));
        }
        // A change between the signal and the next call is not lost.
        key.set(r"sub\deep", "v", 10);
        let h = watch.arm().unwrap();
        assert!(soon(h));
        // Deleted: a signal, then nothing to watch until it is there again.
        watch.arm().unwrap();
        key.delete();
        assert!(soon(h));
        assert!(watch.arm().is_none());
        key.set("", "v", 1);
        let h = watch.arm().unwrap();
        key.set("", "v", 2);
        assert!(soon(h));
    }

    #[test]
    fn arming_leaves_no_handles() {
        in_child("events::watch::tests::handles_after_100_rounds");
    }

    #[test]
    #[ignore] // run by the test above, alone in its process
    fn handles_after_100_rounds() {
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
        let count = || {
            let mut n = 0;
            unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut n) }.unwrap();
            n
        };
        let key = TestKey::new("handles");
        let what = REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET;
        let mut watch = KeyWatch::new(HKEY_CURRENT_USER, &key.path, true, what);
        let mut before = 0;
        for i in 0..110 {
            watch.arm().unwrap();
            if i == 9 {
                before = count();
            }
            match i % 3 {
                0 => key.set("", "v", i),
                1 => key.delete(),
                _ => {}
            }
            if i % 3 == 1 {
                key.set("", "v", i);
            }
        }
        assert_eq!(count(), before);
    }

    /// The program is killed 10 times at any point while things are added all the time. Then
    /// everything that was added has exactly one event.
    #[test]
    fn killed_at_any_point() {
        let dir = crate::recorder::test_dir("killed");
        let list = dir.join("list");
        std::fs::write(&list, "first\n").unwrap();
        let exe = std::env::current_exe().unwrap();
        let mut added = 0;
        for round in 0..10 {
            let mut child = std::process::Command::new(&exe)
                .args([
                    "--exact",
                    "events::watch::tests::runs_until_killed",
                    "--ignored",
                ])
                .env("TASKCONTROL_TEST_DIR", &dir)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            // The silent first run must have been stored before anything counts as new.
            let ready = dir.join(format!("ready{}", child.id()));
            let begun = Instant::now();
            while !ready.exists() && begun.elapsed() < 20_000 * MS {
                sleep(MS);
            }
            for _ in 0..30 + round * 7 {
                added += 1;
                use std::io::Write;
                let mut f = std::fs::OpenOptions::new()
                    .append(true)
                    .open(&list)
                    .unwrap();
                f.write_all(format!("k{added}\n").as_bytes()).unwrap();
                sleep(MS);
            }
            child.kill().unwrap();
            child.wait().unwrap();
        }
        let shared = Shared::new(Some(dir.clone()));
        let (_, writer) = crate::recorder::spawn_writer(shared.clone());
        let before = stored(&shared).len();
        assert!(
            before > 100,
            "the children stored next to nothing: {before}"
        );
        let path = list.clone();
        let watcher = start_with(&shared, move |_| vec![Box::new(Lines(path, Signal::new()))]);
        until(|| stored(&shared).len() >= added);
        let mut got = stored(&shared);
        got.sort();
        let mut want: Vec<_> = (1..=added).map(|i| (format!("k{i}"), 1)).collect();
        want.sort();
        assert!(got == want, "{} of {added}", got.len());
        watcher.stop();
        close(shared, dir, writer);
    }

    /// The lines of a file, looked at all the time.
    struct Lines(std::path::PathBuf, Signal);

    impl Source for Lines {
        const SETTLE: Duration = Duration::from_millis(1);

        fn arm(&mut self) -> Vec<HANDLE> {
            self.1.set();
            vec![*self.1 .0]
        }

        fn scan(&mut self, ctx: &mut Ctx) -> Result<Vec<Event>> {
            let text = std::fs::read_to_string(&self.0).unwrap();
            // The last line may be half written.
            let whole = &text[..text.rfind('\n').map_or(0, |i| i + 1)];
            let list = whole.lines().map(|l| (l.to_owned(), String::new()));
            let d = ctx.diff("lines", list.collect());
            Ok(d.added.iter().map(|(key, _)| event(key)).collect())
        }
    }

    #[test]
    #[ignore] // run and killed by the test above
    fn runs_until_killed() {
        let Some(dir) = std::env::var_os("TASKCONTROL_TEST_DIR").map(std::path::PathBuf::from)
        else {
            return;
        };
        let shared = Shared::new(Some(dir.clone()));
        let (_, _writer) = crate::recorder::spawn_writer(shared.clone());
        let list = dir.join("list");
        let _watcher = start_with(&shared, move |_| vec![Box::new(Lines(list, Signal::new()))]);
        let first = "SELECT count(*) FROM baseline WHERE key=''";
        until(|| {
            on_db(&shared, move |c| {
                c.query_row(first, [], |r| r.get::<_, i64>(0)).unwrap()
            })
            .unwrap()
                == 1
        });
        std::fs::write(dir.join(format!("ready{}", std::process::id())), "").unwrap();
        sleep(60_000 * MS); // killed long before; if not, it ends by itself
    }

    /// CPU time, wake-ups and memory of the thread with the real sources over a minute of rest.
    /// `cargo test --release --lib events_at_rest -- --ignored --nocapture --test-threads=1`
    #[test]
    #[ignore]
    fn events_at_rest() {
        use windows::Win32::System::ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
        };
        use windows::Win32::System::Threading::GetCurrentProcess;
        let private = || {
            let mut m = PROCESS_MEMORY_COUNTERS_EX::default();
            let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
            let to = (&raw mut m).cast::<PROCESS_MEMORY_COUNTERS>();
            unsafe { GetProcessMemoryInfo(GetCurrentProcess(), to, size) }.unwrap();
            m.PrivateUsage / 1024
        };
        for secs in [5, 65] {
            let (shared, dir, writer) = test_writer("rest");
            let before = private();
            let watcher = start(&shared);
            sleep(secs * 1000 * MS);
            let after = private();
            watcher.stop();
            for (thread, cpu, wakes) in lock(&shared.hooks.cpu).iter() {
                println!("{secs} s: {thread}: {cpu:?} of CPU time, woken {wakes} times");
            }
            println!(
                "{secs} s: {} KB more private memory",
                after as i64 - before as i64
            );
            close(shared, dir, writer);
        }
    }

    #[test]
    fn what_is_recorded_meanwhile_is_kept() {
        let (shared, dir, writer) = test_writer("meanwhile");
        let knobs = Knobs::new();
        let mine = knobs.clone();
        let watcher = start_with(&shared, move |_| vec![Box::new(Test::<1>("a", mine))]);
        until(|| knobs.scans() == 1);
        for i in 0..50 {
            knobs.add(&format!("a{i}"));
            record(&shared, event(&format!("b{i}")));
        }
        until(|| stored(&shared).len() == 100);
        watcher.stop();
        close(shared, dir, writer);
    }
}
