//! What happened on the PC: the event type, and the start and stop of the detectors. E1.

pub mod apps;
pub mod browsers;
pub mod consent;
pub mod slow;
pub mod store;
pub mod system;
pub mod watch;
pub mod winlog;

use std::borrow::Cow;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;

use crate::alerts;
use crate::lang;
use crate::recorder::{Reply, Shared};

pub use store::{Mark, Stored};
pub use watch::Watcher;

/// The numbers are stored and never change. 42 and up are free.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
    NewApp = 1,
    AppUpdated = 2,
    Camera = 3,
    Mic = 4,
    Location = 5,
    StartupAdded = 6,
    StartupChanged = 7,
    ServiceAdded = 8,
    ServiceRemoved = 9,
    DriverAdded = 10,
    DriverRemoved = 11,
    Hosts = 12,
    ExtAdded = 13,
    ExtPermissions = 14,
    TempHigh = 15,
    TempOk = 16,
    Slow = 17,
    Crash = 18,
    Hang = 19,
    Start = 20,
    Shutdown = 21,
    Sleep = 22,
    Wake = 23,
    Unexpected = 24,
    DiskHealth = 25,
    AppRemoved = 26,
    RuleActed = 40,
    Stutter = 41,
}

impl Kind {
    /// In the order of their numbers, which can have gaps.
    pub const ALL: [Kind; 28] = [
        Kind::NewApp,
        Kind::AppUpdated,
        Kind::Camera,
        Kind::Mic,
        Kind::Location,
        Kind::StartupAdded,
        Kind::StartupChanged,
        Kind::ServiceAdded,
        Kind::ServiceRemoved,
        Kind::DriverAdded,
        Kind::DriverRemoved,
        Kind::Hosts,
        Kind::ExtAdded,
        Kind::ExtPermissions,
        Kind::TempHigh,
        Kind::TempOk,
        Kind::Slow,
        Kind::Crash,
        Kind::Hang,
        Kind::Start,
        Kind::Shutdown,
        Kind::Sleep,
        Kind::Wake,
        Kind::Unexpected,
        Kind::DiskHealth,
        Kind::AppRemoved,
        Kind::RuleActed,
        Kind::Stutter,
    ];

    /// `None` for a number of a later version.
    pub fn from_u8(n: u8) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| *k as u8 == n)
    }

    /// In the language of the thread: see `lang::english`.
    pub fn title(self) -> &'static str {
        match self {
            Kind::NewApp => t!("New app"),
            Kind::AppUpdated => t!("App updated"),
            Kind::Camera => t!("Camera used"),
            Kind::Mic => t!("Microphone used"),
            Kind::Location => t!("Location used"),
            Kind::StartupAdded => t!("Startup item added"),
            Kind::StartupChanged => t!("Startup item changed"),
            Kind::ServiceAdded => t!("Service added"),
            Kind::ServiceRemoved => t!("Service removed"),
            Kind::DriverAdded => t!("Driver added"),
            Kind::DriverRemoved => t!("Driver removed"),
            Kind::Hosts => t!("Hosts file changed"),
            Kind::ExtAdded => t!("Browser extension added"),
            Kind::ExtPermissions => t!("Extension wants more permissions"),
            Kind::TempHigh => t!("Critical temperature"),
            Kind::TempOk => t!("Temperature back to normal"),
            Kind::Slow => t!("Slowdown"),
            Kind::Crash => t!("App crashed"),
            Kind::Hang => t!("App stopped responding"),
            Kind::Start => t!("Windows started"),
            Kind::Shutdown => t!("Windows shut down"),
            Kind::Sleep => t!("PC went to sleep"),
            Kind::Wake => t!("PC woke up"),
            Kind::Unexpected => t!("Unexpected shutdown"),
            Kind::DiskHealth => t!("Disk health warning"),
            Kind::AppRemoved => t!("App uninstalled"),
            Kind::RuleActed => t!("A rule acted"),
            Kind::Stutter => t!("Stutter check"),
        }
    }

    /// One or two sentences for the event panel.
    pub fn about(self) -> &'static str {
        match self {
            Kind::NewApp => t!(
                "This app ran for the first time since Task Control is on this PC. If you do not \
                 know it, look at who made it and where its file is."
            ),
            Kind::AppUpdated => t!(
                "The file of this app is not the same as before. This is normal after an update."
            ),
            Kind::Camera => t!(
                "Windows noted that this app used the camera. You can choose which apps may do \
                 that in Windows Settings, under Privacy & security."
            ),
            Kind::Mic => t!(
                "Windows noted that this app used the microphone. You can choose which apps may do \
                 that in Windows Settings, under Privacy & security."
            ),
            Kind::Location => t!(
                "Windows noted that this app asked where the PC is. You can choose which apps may \
                 do that in Windows Settings, under Privacy & security."
            ),
            Kind::StartupAdded => t!(
                "This now starts by itself when you sign in. You can switch it off on the System \
                 page."
            ),
            Kind::StartupChanged => t!(
                "What starts here when you sign in is not the same as before, or it was switched \
                 on again."
            ),
            Kind::ServiceAdded => t!(
                "A service runs in the background, also when nobody is signed in. Programs add \
                 them when they are installed."
            ),
            Kind::ServiceRemoved => {
                t!("This service is gone. That is normal after a program was removed or updated.")
            }
            Kind::DriverAdded => t!(
                "A driver lets Windows use a device and runs deep inside Windows. Drivers come \
                 with Windows updates, new devices and some programs."
            ),
            Kind::DriverRemoved => {
                t!("This driver is gone. That is normal after a program or a device was removed.")
            }
            Kind::Hosts => t!(
                "This file decides where some web addresses lead. Ad blockers and some programs \
                 change it, and so can harmful ones."
            ),
            Kind::ExtAdded => t!(
                "An extension can read and change the pages you visit, as far as its permissions \
                 go. Extensions a developer loads from a folder, and switching one on or off, are \
                 not seen here."
            ),
            Kind::ExtPermissions => t!(
                "A new version of this extension may do more than the one before. Remove it in the \
                 browser if you do not want that."
            ),
            Kind::TempHigh => t!(
                "This part was close to the highest temperature it should have for a minute. Check \
                 the fans, and whether dust blocks the air."
            ),
            Kind::TempOk => t!("This part has cooled down again."),
            Kind::Slow => t!(
                "The PC was almost fully busy, so everything may have felt slow. The app named \
                 here used the most."
            ),
            Kind::Crash => t!(
                "This app ended because of an error. If it happens often, update the app or \
                 install it again."
            ),
            Kind::Hang => t!(
                "This app did not react for a while and was closed. If it happens often, update \
                 the app or install it again."
            ),
            Kind::Start => t!("Windows was started."),
            Kind::Shutdown => t!("Windows was shut down or restarted."),
            Kind::Sleep => t!("Nothing is recorded while the PC sleeps."),
            Kind::Wake => t!("The PC runs again after it was asleep."),
            Kind::Unexpected => t!(
                "Windows ended without shutting down first. The reason can be a power cut, a crash \
                 of Windows, or the power button."
            ),
            Kind::DiskHealth => t!(
                "This drive reports a problem, or its errors have gone up. Make a copy of your \
                 important files now."
            ),
            Kind::AppRemoved => t!(
                "You uninstalled this app with Task Control. What was moved to the Recycle Bin can \
                 be restored there."
            ),
            Kind::RuleActed => {
                t!("An app used more than your automatic rule allows, or is back under its limit.")
            }
            Kind::Stutter => t!(
                "You had Task Control look for a driver that makes the PC stutter. This is what \
                 it found."
            ),
        }
    }

    /// Name in `ui::icons::ICONS`.
    pub fn icon(self) -> &'static str {
        match self {
            Kind::NewApp | Kind::AppUpdated => "widget_2",
            Kind::Camera => "camera",
            Kind::Mic => "microphone",
            Kind::Location => "map_point",
            Kind::StartupAdded | Kind::StartupChanged => "play",
            Kind::ServiceAdded | Kind::ServiceRemoved => "settings",
            Kind::DriverAdded | Kind::DriverRemoved => "cpu",
            Kind::Hosts => "global",
            Kind::ExtAdded | Kind::ExtPermissions => "blocks",
            Kind::TempHigh | Kind::TempOk => "temperature",
            Kind::Slow => "speedometer_middle",
            Kind::Crash => "close_circle",
            Kind::Hang => "pause",
            Kind::Start | Kind::Shutdown => "power",
            Kind::Sleep => "moon_sleep",
            Kind::Wake => "sun",
            Kind::Unexpected => "danger_triangle",
            Kind::DiskHealth => "ssd_round",
            Kind::AppRemoved => "widget_2",
            Kind::RuleActed => "speedometer_middle",
            Kind::Stutter => "cpu",
        }
    }

    /// Two of the same become one when no more than this many seconds are between them.
    pub fn gap(self) -> i64 {
        match self {
            Kind::Crash | Kind::Hang => 86_400,
            Kind::AppUpdated | Kind::Location | Kind::RuleActed => 3600,
            Kind::NewApp | Kind::Camera | Kind::Mic | Kind::Hosts => 600,
            Kind::Slow | Kind::TempHigh | Kind::TempOk => 300,
            _ => 0,
        }
    }

    /// Stored as read: never counts as news.
    pub fn quiet(self) -> bool {
        matches!(
            self,
            Kind::Start | Kind::Shutdown | Kind::Sleep | Kind::Wake
        )
    }

    pub fn group(self) -> Group {
        match self {
            Kind::NewApp | Kind::AppUpdated | Kind::AppRemoved => Group::Apps,
            Kind::Camera | Kind::Mic | Kind::Location => Group::Privacy,
            Kind::StartupAdded
            | Kind::StartupChanged
            | Kind::ServiceAdded
            | Kind::ServiceRemoved
            | Kind::DriverAdded
            | Kind::DriverRemoved
            | Kind::Hosts => Group::Startup,
            Kind::ExtAdded | Kind::ExtPermissions => Group::Browser,
            Kind::Slow | Kind::RuleActed | Kind::Stutter => Group::Slow,
            Kind::Crash
            | Kind::Hang
            | Kind::Start
            | Kind::Shutdown
            | Kind::Sleep
            | Kind::Wake
            | Kind::Unexpected => Group::Crashes,
            Kind::TempHigh | Kind::TempOk | Kind::DiskHealth => Group::Hardware,
        }
    }
}

/// `Event::key` of the files of Windows, which are one event a day for all of them: with this
/// key the gap is a day, whatever the kind.
pub const WINDOWS_FILES: &str = "windows";

/// The filters of the Events page.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Group {
    Apps,
    Privacy,
    Startup,
    Browser,
    Slow,
    Crashes,
    Hardware,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Who {
    Nobody,
    App(u32),
    /// Looked up in the table `app` when the event is stored.
    Path(String),
}

#[derive(Clone, PartialEq, Debug)]
pub struct Event {
    /// When it began, in Unix seconds. `until` is the end, or the same as `t`.
    pub t: i64,
    pub until: i64,
    pub kind: Kind,
    pub who: Who,
    /// What makes two events of one kind the same thing.
    pub key: String,
    pub subject: String,
    /// Lines `Label: value` in English: see `line`.
    pub detail: String,
    /// How many this stands for. 0: the one before goes on or has ended, so `until` and `detail`
    /// change and it does not become unread. Without one before, nothing is stored.
    pub n: u32,
}

/// What `Kind::Slow` calls the measures when no app is to blame.
const CPU: &str = n!("Processor");
const MEMORY: &str = n!("Memory");
const DISK: &str = n!("Disk");

/// What `watch::few` counts in its titles.
// lang: no
const LISTS: [&str; 4] = ["extensions", "startup items", "services", "drivers"];

/// `Event::subject` as it is shown. An app can have a name like one of our words, so only what kind and
/// key say is ours is translated.
pub fn subject(s: &Stored) -> Cow<'_, str> {
    let (key, subject) = (&*s.ev.key, &*s.ev.subject);
    let ours = match (s.ev.kind, key, subject) {
        (Kind::NewApp | Kind::AppUpdated, WINDOWS_FILES, _) => t!("Files of Windows"),
        (Kind::TempHigh | Kind::TempOk, "cpu", _) => t!("Processor"),
        (Kind::Slow, "cpu", CPU) if s.app.is_none() => lang::get(CPU),
        (Kind::Slow, "mem", MEMORY) if s.app.is_none() => lang::get(MEMORY),
        (Kind::Slow, "disk", DISK) if s.app.is_none() => lang::get(DISK),
        (Kind::Stutter, ..) => return lang::stored(subject),
        _ if is_list(&s.ev) => {
            let (n, what) = subject.split_once(' ').unwrap_or_default();
            return match LISTS.iter().position(|w| *w == what) {
                Some(0) => tf!("{n} extensions", n = n).into(),
                Some(1) => tf!("{n} startup items", n = n).into(),
                Some(2) => tf!("{n} services", n = n).into(),
                Some(3) => tf!("{n} drivers", n = n).into(),
                _ => t!("Many apps").into(),
            };
        }
        _ => subject,
    };
    ours.into()
}

/// A line of `Event::detail` as it is shown.
pub fn line<'a>(ev: &Event, line: &'a str) -> Cow<'a, str> {
    if !is_list(ev) {
        return lang::stored(line);
    }
    // Only names, whatever they look like, and how many are left out.
    let left = line.strip_prefix("And "); // lang: no
    let left = left.and_then(|l| l.strip_suffix(" more")); // lang: no
    match left.filter(|n| n.bytes().all(|b| b.is_ascii_digit())) {
        Some(n) => tf!("And {n} more", n = n).into(),
        None => line.into(),
    }
}

/// `watch::few` has made it of many. A service can have its name as key too, so the title counts.
fn is_list(ev: &Event) -> bool {
    let (n, what) = ev.subject.split_once(' ').unwrap_or_default();
    let numbered = !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
    let title = match ev.kind.group() {
        Group::Privacy => ev.subject == consent::MANY_APPS,
        Group::Startup => numbered && LISTS[1..].contains(&what),
        Group::Browser => numbered && what == LISTS[0],
        _ => false,
    };
    title && ev.key == ev.subject
}

/// Stores an event. From any thread; never blocks. While nothing can be stored it is dropped.
pub fn record(shared: &Arc<Shared>, ev: Event) {
    send(shared, ev, true);
}

fn send(shared: &Arc<Shared>, ev: Event, again: bool) {
    let to = shared.clone();
    shared.write_db(Box::new(move |db| {
        let conn = db.conn();
        let res = store::put(conn, std::slice::from_ref(&ev));
        if res.is_ok() {
            store::refresh(&to, conn)?;
            alerts::on_events(&to, conn, std::slice::from_ref(&ev));
        } else if again {
            // A damaged file is replaced after this job, and a busy one may be free by then.
            send(&to, ev, false);
        }
        res.map(|()| Reply::Done)
    }));
}

/// Events the user has not looked at.
pub fn unread(shared: &Shared) -> u32 {
    shared.unread.load(Relaxed)
}

/// Starts the thread that waits for changes.
pub fn start(shared: &Arc<Shared>) -> Watcher {
    let to = shared.clone();
    shared.write_db(Box::new(move |db| {
        store::refresh(&to, db.conn()).map(|()| Reply::Done)
    }));
    watch::start(shared)
}

/// A writer thread whose file, in a new folder, is open. End it with `WriterMsg::Stop`.
#[cfg(test)]
pub(crate) fn test_writer(
    name: &str,
) -> (Arc<Shared>, std::path::PathBuf, std::thread::JoinHandle<()>) {
    let dir = crate::recorder::test_dir(name);
    let shared = Shared::new(Some(dir.clone()));
    let (_, thread) = crate::recorder::spawn_writer(shared.clone());
    assert!(on_db(&shared, |_| ()).is_some());
    (shared, dir, thread)
}

/// Runs `f` on the writer thread after everything sent before. `None`: nothing is stored.
#[cfg(test)]
pub(crate) fn on_db<T: Send + 'static>(
    shared: &Arc<Shared>,
    f: impl FnOnce(&mut rusqlite::Connection) -> T + Send + 'static,
) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    shared.write_db(Box::new(move |db| {
        let _ = tx.send(f(db.conn()));
        Ok(Reply::Done)
    }));
    rx.recv_timeout(std::time::Duration::from_secs(20)).ok()
}

/// What `write` stores: the same in every language, and `lang::stored` knows each line.
#[cfg(test)]
pub(crate) fn stored_lines(write: impl Fn() -> String) -> String {
    use crate::lang::{within, Lang};
    let english = within(Lang::English, &write);
    for lang in [Lang::German, Lang::Spanish, Lang::Long] {
        assert_eq!(within(lang, &write), english, "{lang:?}");
    }
    within(Lang::Long, || {
        for line in english.lines() {
            assert_ne!(lang::stored(line), line, "not in lang/stored.rs");
        }
    });
    english
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recorder::{lock, WriterMsg};

    #[test]
    fn kinds_are_complete() {
        let mut last = 0;
        for k in Kind::ALL {
            assert!(k as u8 > last, "{k:?}");
            last = k as u8;
            assert_eq!(Kind::from_u8(k as u8), Some(k));
            assert!(!k.title().is_empty() && k.about().ends_with('.'), "{k:?}");
            let icons = crate::ui::icons::ICONS;
            assert!(icons.iter().any(|(name, _)| *name == k.icon()), "{k:?}");
        }
        for n in [0, 27, 39, 42, 255] {
            assert_eq!(Kind::from_u8(n), None);
        }
    }

    fn hang(t: i64) -> Event {
        Event {
            t,
            until: t,
            kind: Kind::Hang,
            who: Who::Nobody,
            key: format!("k{t}"),
            subject: "a.exe".into(),
            detail: String::new(),
            n: 1,
        }
    }

    /// Whether each is translated: the subject, and then each line of the detail.
    fn translated(
        kind: Kind,
        app: Option<u32>,
        key: &str,
        subject: &str,
        detail: &str,
    ) -> Vec<bool> {
        let s = Stored {
            id: 1,
            ev: Event {
                kind,
                key: key.into(),
                subject: subject.into(),
                detail: detail.into(),
                ..hang(0)
            },
            app,
            read: false,
        };
        lang::within(lang::Lang::Long, || {
            let lines = detail.lines().map(|l| line(&s.ev, l) != l);
            std::iter::once(super::subject(&s) != subject)
                .chain(lines)
                .collect()
        })
    }

    #[test]
    fn only_words_of_ours_are_translated() {
        let all = |kind, key, subject, detail| translated(kind, None, key, subject, detail);
        // Lists of `watch::few`: the names in them stay, whatever they look like.
        let names = "File: a\nMemory\nAnd x more\nAnd 12 more";
        let list = [true, false, false, false, true];
        for (kind, title) in [
            (Kind::Camera, consent::MANY_APPS),
            (Kind::ExtAdded, "7 extensions"),
            (Kind::StartupAdded, "7 startup items"),
            (Kind::ServiceAdded, "7 services"),
            (Kind::DriverRemoved, "7 drivers"),
        ] {
            assert_eq!(all(kind, title, title, names), list, "{title}");
        }
        // A service whose name is its key, and things that are called like a title of ours.
        let lines = "Name: a\nFile: b";
        for (kind, key, subject) in [
            (Kind::ServiceAdded, "Memory", "Memory"),
            (Kind::ServiceAdded, "x", "7 services"),
            (Kind::NewApp, "7 drivers", "7 drivers"),
            (Kind::Camera, r"c:\many.exe", "Many apps"),
        ] {
            assert_eq!(all(kind, key, subject, lines), [false, true, true]);
        }
        assert_eq!(all(Kind::Slow, "cpu", "Processor", ""), [true]);
        assert_eq!(
            translated(Kind::Slow, Some(1), "cpu", "Processor", ""),
            [false]
        );
        assert_eq!(all(Kind::TempHigh, "cpu", "Processor", ""), [true]);
        assert_eq!(all(Kind::TempHigh, "gpu 1", "Processor", ""), [false]);
        assert_eq!(
            all(Kind::NewApp, WINDOWS_FILES, "Files of Windows", ""),
            [true]
        );
        let held = "a.sys held up a processor once, for 2.0 ms";
        assert_eq!(all(Kind::Stutter, "1", held, ""), [true]);
        assert_eq!(all(Kind::Crash, "a", held, ""), [false]);
    }

    #[test]
    fn recorded_events_are_counted_read_and_cleared() {
        let (shared, dir, thread) = test_writer("record");
        for i in 0..3 {
            record(&shared, hang(i * 1000));
        }
        let ids = on_db(&shared, |c| {
            c.execute("INSERT INTO baseline VALUES('s','','')", [])
                .unwrap();
            let all = store::page(c, &store::Filter::default(), None, 10).unwrap();
            all.iter().map(|s| s.id).collect::<Vec<_>>()
        })
        .unwrap();
        assert_eq!((unread(&shared), ids.len()), (3, 3));
        let gen = shared.events_gen.load(Relaxed);
        store::mark_read(&shared, Some(ids[1]));
        on_db(&shared, |_| ());
        assert_eq!(unread(&shared), 2);
        assert_ne!(shared.events_gen.load(Relaxed), gen);
        store::mark_read(&shared, None);
        on_db(&shared, |_| ());
        assert_eq!(unread(&shared), 0);
        // What was read stays read, and what is unread is counted when the detectors start.
        record(&shared, hang(5000));
        store::clear(&shared);
        let left = "SELECT (SELECT count(*) FROM event), (SELECT count(*) FROM baseline)";
        let left = on_db(&shared, move |c| {
            c.query_row(left, [], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
        });
        assert_eq!(left.unwrap().unwrap(), (0, 1));
        assert_eq!(unread(&shared), 0);
        shared.writer.get().unwrap().send(WriterMsg::Stop).unwrap();
        thread.join().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn nothing_stored_is_no_error() {
        let shared = Shared::new(None);
        record(&shared, hang(1)); // no writer
        let (tx, thread) = crate::recorder::spawn_writer(shared.clone());
        record(&shared, hang(1));
        store::mark_read(&shared, None);
        store::clear(&shared);
        assert!(on_db(&shared, |_| ()).is_none());
        assert_eq!(unread(&shared), 0);
        assert!(lock(&shared.notices).is_empty());
        tx.send(WriterMsg::Stop).unwrap();
        thread.join().unwrap();
    }
}
