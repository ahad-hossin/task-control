//! Use of camera, microphone and location. E2.
//!
//! Windows notes for each app when it last began and stopped using them, below the key
//! `ConsentStore`. This is private: only the app and the times are kept, in our own database, and
//! nothing of it may appear in an error or in the output of a test.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::core::{Error, Owned, Result, HSTRING, PWSTR};
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, HANDLE,
};
use windows::Win32::System::Registry::{
    RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
    KEY_READ, REG_NOTIFY_CHANGE_LAST_SET, REG_NOTIFY_CHANGE_NAME, RRF_RT_REG_QWORD,
};
use windows::Win32::System::WindowsProgramming::GetUserNameW;

use super::watch::{at_normal, few, Ctx, KeyWatch, Source, Sources};
use super::{Event, Kind, Who};
use crate::control::Activity;
use crate::recorder::{lock, Reply, Shared};

const STORE: &str =
    r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore";
/// Key below `STORE`, and what its use is for us. The index is stored in `baseline`: only append.
const DEVICES: [(&str, Kind, Activity); 3] = [
    ("webcam", Kind::Camera, Activity::Camera),
    ("microphone", Kind::Mic, Activity::Mic),
    ("location", Kind::Location, Activity::Location),
];
/// Apps without a package are below this key, with `#` for `\` in their paths.
const NO_PACKAGE: &str = "NonPackaged";
/// Every program of the user can write there. More apps than this are not believed.
const MAX_APPS: u32 = 2000;
/// More new uses than this in one scan become one event.
const MANY: usize = 20;
/// When to look again for an app that was not known or not running.
const DOUBT: Duration = Duration::from_secs(5);

/// The keys where Windows notes the use.
pub fn sources(shared: &Arc<Shared>) -> Sources {
    vec![Box::new(Consent::new(shared, STORE))]
}

struct Consent {
    shared: Arc<Shared>,
    /// With the name of the user: another account has uses of its own, which are not new.
    src: String,
    path: String,
    keys: [(&'static str, HKEY, KeyWatch); 2],
    /// Uses that were looked at twice because their app was not known or not running.
    doubted: HashSet<(String, u64)>,
    /// Last use in Unix seconds by app and `Activity`, as in the table `activity`.
    last: HashMap<(u32, usize), i64>,
}

impl Consent {
    fn new(shared: &Arc<Shared>, path: &str) -> Consent {
        let what = REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET;
        let key = |name, root| (name, root, KeyWatch::new(root, path, true, what));
        Consent {
            shared: shared.clone(),
            src: format!("consent {}", user()), // lang: no
            path: path.into(),
            keys: [
                key("user", HKEY_CURRENT_USER),
                key("pc", HKEY_LOCAL_MACHINE),
            ],
            doubted: HashSet::new(),
            last: HashMap::new(),
        }
    }
}

/// Name of the account this program runs under.
pub(super) fn user() -> String {
    let mut buf = [0u16; 257];
    let mut len = buf.len() as u32;
    // SAFETY: the buffer has the length that is passed.
    let got = unsafe { GetUserNameW(Some(PWSTR(buf.as_mut_ptr())), &mut len) };
    let len = got.map_or(0, |()| (len as usize).saturating_sub(1));
    String::from_utf16_lossy(&buf[..len.min(buf.len())])
}

/// One app and device. Times are in units of 100 ns since 1601, 0 is never.
#[derive(Clone, PartialEq, Debug)]
struct Use {
    root: &'static str,
    /// Index in `DEVICES`.
    device: usize,
    package: bool,
    /// Family name of the package, or the path as Windows has it there.
    name: String,
    start: u64,
    stop: u64,
}

impl Use {
    /// Windows sets the stop time to 0 while the use goes on.
    fn open(&self) -> bool {
        self.stop < self.start
    }

    fn key(&self) -> String {
        let place = if self.package { "" } else { "\\" };
        format!("{}\\{}{place}\\{}", self.root, self.device, self.name)
    }
}

fn unix(t: u64) -> i64 {
    (t / 10_000_000) as i64 - 11_644_473_600
}

/// The app of a use, and whether it has run since before the use began.
struct Apps {
    /// Path in lower case with `#` for `\`: a `#` in a real path cannot be told from one that
    /// stands for `\`, so the paths we know are compared in the form Windows has there.
    ids: Vec<(String, u32)>,
    by_path: HashMap<String, u32>,
    /// Start of the oldest process of each running app.
    since: HashMap<u32, i64>,
}

impl Apps {
    fn new(all: Vec<(u32, String)>, since: HashMap<u32, i64>) -> Apps {
        let coded = |p: &str| p.to_lowercase().replace('\\', "#");
        let ids: Vec<_> = all.iter().map(|(id, p)| (coded(p), *id)).collect();
        Apps {
            by_path: ids.iter().cloned().collect(),
            ids,
            since,
        }
    }

    fn find(&self, u: &Use) -> Option<u32> {
        let name = u.name.to_lowercase();
        if !u.package {
            return self.by_path.get(&name).copied();
        }
        // The folder of a package is `<name>_<version>_<processor>_<resources>_<hash>`.
        let (name, hash) = name.rsplit_once('_')?;
        let (name, hash) = (format!("{name}_"), format!("_{hash}"));
        let of_package = |path: &str| {
            let folder = path.split_once("#windowsapps#")?.1.split('#').next()?;
            (folder.starts_with(&name) && folder.ends_with(&hash)).then_some(())
        };
        let found = self.ids.iter().filter(|(p, _)| of_package(p).is_some());
        // Of several programs or versions the one that runs, else the one we met last.
        let ids = found.map(|&(_, id)| (self.since.contains_key(&id), id));
        ids.max().map(|(_, id)| id)
    }

    /// Whether the use goes on. After a crash or a power cut Windows can say so for ever, so a
    /// process of the app must be there that is older than the use.
    fn goes_on(&self, u: &Use, app: u32) -> bool {
        let since = self.since.get(&app).and_then(|&t| u64::try_from(t).ok());
        u.open() && since.is_some_and(|t| t <= u.start)
    }
}

/// The start and stop times as they are kept in the table `baseline`.
fn times(value: &str) -> Option<(u64, u64)> {
    let (start, stop) = value.split_once(' ')?;
    Some((start.parse().ok()?, stop.parse().ok()?))
}

/// What to tell about a use whose times are not `was` any more. `now` is in Unix seconds.
fn event(u: &Use, was: Option<&str>, app: Option<u32>, now: i64) -> Option<Event> {
    // A clock that was ahead must not put it on top of the list for ever.
    let t = unix(u.start).min(now);
    if t <= 0 {
        return None;
    }
    let known = was
        .and_then(times)
        .is_some_and(|(start, _)| start == u.start);
    if known && u.open() {
        return None;
    }
    let path = u.name.replace('#', "\\");
    let subject = match u.package {
        true => u.name.clone(),
        false => path.rsplit('\\').next().unwrap_or(&path).to_owned(),
    };
    let who = match app {
        Some(id) => Who::App(id),
        None if u.package => Who::Nobody,
        // It may be stored by the time the event is.
        None => Who::Path(path),
    };
    Some(Event {
        t,
        until: if u.open() { t } else { unix(u.stop).min(now) },
        kind: DEVICES[u.device].1,
        who,
        key: u.name.to_lowercase(),
        subject,
        detail: String::new(),
        // The end of one that is stored already is nothing new.
        n: u32::from(!known),
    })
}

impl Source for Consent {
    const SETTLE: Duration = Duration::from_secs(1);

    fn arm(&mut self) -> Vec<HANDLE> {
        self.keys.iter_mut().filter_map(|k| k.2.arm()).collect()
    }

    fn scan(&mut self, ctx: &mut Ctx) -> Result<Vec<Event>> {
        let mut uses = Vec::new();
        for (name, root, _) in &self.keys {
            read(*root, name, &self.path, &mut uses)?;
        }
        let shared = self.shared.clone();
        let all = at_normal(|| lock(&shared.apps).all());
        let since = at_normal(|| {
            let mut since = HashMap::new();
            for (proc, app) in &lock(&shared.live).procs {
                let t = since.entry(*app).or_insert(proc.start);
                *t = proc.start.min(*t);
            }
            since
        });
        let apps = Apps::new(all, since);

        let mut last: HashMap<(u32, usize), i64> = HashMap::new();
        for u in &uses {
            let app = apps.find(u);
            let goes_on = app.is_some_and(|id| apps.goes_on(u, id));
            // An app that has just started may not be known yet, nor any while we start.
            if (app.is_none() || u.open() && !goes_on) && self.doubted.insert((u.key(), u.start)) {
                ctx.again(DOUBT);
            }
            if let Some(id) = app {
                let at = last.entry((id, DEVICES[u.device].2 as usize)).or_default();
                *at = match goes_on {
                    true => i64::MAX,
                    false => unix(u.start.max(u.stop)).max(*at),
                };
            }
        }
        self.tell(last);

        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(0, |d| d.as_secs() as i64);
        let by_key: HashMap<_, _> = uses.iter().map(|u| (u.key(), u)).collect();
        let values = by_key.iter();
        let values = values.map(|(k, u)| (k.clone(), format!("{} {}", u.start, u.stop)));
        let diff = ctx.diff(&self.src, values.collect());
        let added = diff.added.iter().map(|(key, _)| (key, None));
        let changed = diff.changed.iter();
        let changed = changed.map(|(key, was, _)| (key, Some(was.as_str())));
        let evs: Vec<_> = added
            .chain(changed)
            .filter_map(|(key, was)| {
                let u = by_key.get(key)?;
                event(u, was, apps.find(u), now)
            })
            .collect();
        Ok(match evs.iter().filter(|e| e.n > 0).count() > MANY {
            true => few(evs, MANY_APPS),
            false => evs,
        })
    }
}

impl Consent {
    /// Hands the last uses to the screens and stores those that have changed.
    fn tell(&mut self, mut last: HashMap<(u32, usize), i64>) {
        // Windows forgets what the user clears there, which must not leave a use going on.
        for (at, t) in &self.last {
            last.entry(*at).or_insert(*t);
        }
        at_normal(|| {
            let mut all = lock(&self.shared.activity);
            for (&(app, what), &t) in &last {
                all.entry(app).or_default()[what] = t;
            }
        });
        // One that goes on is stored with the time of now: if the program ends here, that is the
        // last that is known.
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(0, |d| d.as_secs() as i64);
        last.values_mut().for_each(|t| *t = (*t).min(now));
        let mut new = last.clone();
        new.retain(|at, t| self.last.get(at) != Some(t));
        self.last = last;
        if new.is_empty() {
            return;
        }
        self.shared.write_db(Box::new(move |db| {
            let tx = db.conn().unchecked_transaction()?;
            for ((app, what), t) in new {
                tx.prepare_cached(
                    "INSERT OR REPLACE INTO activity(app,kind,last) VALUES(?1,?2,?3)",
                )?
                .execute((app, what as i64, t))?;
            }
            tx.commit()?;
            Ok(Reply::Done)
        }));
    }
}

/// The subject of the one event for uses of many apps at once.
pub const MANY_APPS: &str = "Many apps"; // lang: no

/// Every use noted below `path`. A key that is not there holds none.
fn read(root: HKEY, name: &'static str, path: &str, out: &mut Vec<Use>) -> Result<()> {
    for (device, (key, ..)) in DEVICES.iter().enumerate() {
        for package in [true, false] {
            let below = if package { "" } else { "\\NonPackaged" };
            let Some(key) = open(root, &format!("{path}\\{key}{below}"))? else {
                continue;
            };
            for app in names(*key)? {
                if package && app == NO_PACKAGE {
                    continue;
                }
                let sub = HSTRING::from(&app);
                let start = time(*key, &sub, "LastUsedTimeStart")?;
                if start > 0 {
                    out.push(Use {
                        root: name,
                        device,
                        package,
                        start,
                        stop: time(*key, &sub, "LastUsedTimeStop")?,
                        name: app,
                    });
                }
            }
        }
    }
    Ok(())
}

fn open(root: HKEY, path: &str) -> Result<Option<Owned<HKEY>>> {
    let mut key = HKEY::default();
    // SAFETY: `key` is owned here if and only if the call works.
    match unsafe { RegOpenKeyExW(root, &HSTRING::from(path), None, KEY_READ, &mut key) } {
        ERROR_SUCCESS => Ok(Some(unsafe { Owned::new(key) })),
        ERROR_FILE_NOT_FOUND => Ok(None),
        e => Err(e.into()),
    }
}

/// Names of the keys right below `key`.
fn names(key: HKEY) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for i in 0..MAX_APPS {
        let mut buf = [0u16; 256]; // the longest name Windows allows
        let mut len = buf.len() as u32;
        let to = Some(PWSTR(buf.as_mut_ptr()));
        // SAFETY: the buffer has the length that is passed.
        match unsafe { RegEnumKeyExW(key, i, to, &mut len, None, None, None, None) } {
            ERROR_SUCCESS => out.push(String::from_utf16_lossy(&buf[..len as usize])),
            ERROR_NO_MORE_ITEMS => return Ok(out),
            e => return Err(e.into()),
        }
    }
    Err(Error::from(ERROR_MORE_DATA))
}

/// 0 if there is no such value or its key has just gone.
fn time(key: HKEY, sub: &HSTRING, value: &str) -> Result<u64> {
    let (mut t, mut size) = (0u64, 8u32);
    let to = Some((&raw mut t).cast());
    let value = HSTRING::from(value);
    // SAFETY: at most 8 bytes go to `t`.
    match unsafe {
        RegGetValueW(
            key,
            sub,
            &value,
            RRF_RT_REG_QWORD,
            None,
            to,
            Some(&mut size),
        )
    } {
        ERROR_SUCCESS => Ok(t),
        ERROR_FILE_NOT_FOUND => Ok(0),
        e => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::store::{page, Filter};
    use crate::events::watch::tests::{until, TestKey};
    use crate::events::{on_db, test_writer, watch};
    use crate::model::ProcKey;
    use crate::recorder::WriterMsg;

    /// 100 ns units of a time in Unix seconds.
    fn ft(t: i64) -> u64 {
        (t + 11_644_473_600) as u64 * 10_000_000
    }

    fn use_of(name: &str, package: bool, start: i64, stop: i64) -> Use {
        let time = |t| if t == 0 { 0 } else { ft(t) };
        Use {
            root: "user",
            device: 1,
            package,
            name: name.into(),
            start: time(start),
            stop: time(stop),
        }
    }

    #[test]
    fn times_become_events() {
        let was = |start: i64, stop: i64| {
            let u = use_of("a", false, start, stop);
            format!("{} {}", u.start, u.stop)
        };
        let now = 9000;
        // Start and stop, what was seen before, and (t, until, n) of the event.
        type Case = (i64, i64, Option<String>, Option<(i64, i64, u32)>);
        let table: [Case; 11] = [
            (1000, 0, None, Some((1000, 1000, 1))),
            (1000, 1500, None, Some((1000, 1500, 1))),
            (1000, 500, None, Some((1000, 1000, 1))), // the stop is of the use before
            (1000, 1500, Some(was(1000, 0)), Some((1000, 1500, 0))),
            (1000, 1500, Some(was(1000, 500)), Some((1000, 1500, 0))),
            (1000, 0, Some(was(1000, 1500)), None),
            (2000, 0, Some(was(1000, 1500)), Some((2000, 2000, 1))),
            (2000, 2100, Some(was(1000, 0)), Some((2000, 2100, 1))),
            (2000, 2100, Some("damaged".into()), Some((2000, 2100, 1))),
            (50_000, 60_000, None, Some((now, now, 1))), // the clock was ahead
            (-20_000_000_000, 0, None, None),
        ];
        for (start, stop, was, want) in table {
            let mut u = use_of(
                "C:#Some Apps#a.exe",
                false,
                start.max(-11_644_473_600),
                stop,
            );
            if start < 0 {
                u.start = 1;
            }
            let got = event(&u, was.as_deref(), None, now);
            assert_eq!(got.map(|e| (e.t, e.until, e.n)), want, "{start} {stop}");
        }
    }

    #[test]
    fn who_it_was() {
        let e = |name, package, app| event(&use_of(name, package, 5, 0), None, app, 9).unwrap();
        let path = e("C:#Some Apps#A.exe", false, None);
        assert_eq!(path.who, Who::Path(r"C:\Some Apps\A.exe".into()));
        assert_eq!((path.subject.as_str(), path.kind), ("A.exe", Kind::Mic));
        assert_eq!(e("C:#Some Apps#A.exe", false, Some(4)).who, Who::App(4));
        let package = e("Maker.Cam_8wekyb3d8bbwe", true, None);
        assert_eq!(package.who, Who::Nobody);
        assert_eq!(package.subject, "Maker.Cam_8wekyb3d8bbwe");
    }

    #[test]
    fn apps_are_found_and_only_believed_while_they_run() {
        let list = [
            (1, r"C:\Tools\C# Tools\App.exe"),
            (
                2,
                r"C:\Program Files\WindowsApps\Maker.Cam_1.0_x64__8wekyb\Cam.exe",
            ),
            (
                3,
                r"C:\Program Files\WindowsApps\Maker.Cam_1.1_x64__8wekyb\Cam.exe",
            ),
            (
                4,
                r"C:\Program Files\WindowsApps\Maker.Cam_1.1_x64__8wekyb\Helper.exe",
            ),
            (
                5,
                r"C:\Program Files\WindowsApps\Maker.Camera_9.0_x64__8wekyb\Cam.exe",
            ),
            (6, "System"),
        ];
        let apps = |since: &[(u32, i64)]| {
            let list = list.iter().map(|(id, p)| (*id, p.to_string())).collect();
            Apps::new(
                list,
                since.iter().map(|&(a, t)| (a, ft(t) as i64)).collect(),
            )
        };
        let find = |a: &Apps, name, package| a.find(&use_of(name, package, 5, 0));
        let none = apps(&[]);
        assert_eq!(find(&none, "c:#tools#C# tools#app.EXE", false), Some(1));
        assert_eq!(find(&none, "C:#Tools#other.exe", false), None);
        assert_eq!(find(&none, "maker.cam_8WEKYB", true), Some(4));
        assert_eq!(find(&apps(&[(3, 1)]), "Maker.Cam_8wekyb", true), Some(3));
        assert_eq!(find(&none, "Maker.Cam_other", true), None);
        assert_eq!(find(&none, "nohash", true), None);

        let open = use_of("x", false, 100, 0);
        assert!(!none.goes_on(&open, 1));
        assert!(apps(&[(1, 100)]).goes_on(&open, 1));
        // Left over from before a restart: the app runs again, but began after the use.
        assert!(!apps(&[(1, 101)]).goes_on(&open, 1));
        assert!(!apps(&[(1, 50)]).goes_on(&use_of("x", false, 100, 100), 1));
    }

    #[test]
    fn a_use_is_told_shown_and_stored() {
        let key = TestKey::new("consent");
        let (shared, dir, writer) = test_writer("consent");
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let now = now.as_secs() as i64 - 3600;
        let path = r"C:\Test\cam.exe";
        let id = lock(&shared.apps).intern(path);
        on_db(&shared, move |c| {
            c.execute(
                "INSERT INTO app(id,path,first_seen) VALUES(?1,?2,0)",
                (id, path),
            )
            .unwrap();
        });
        let proc = ProcKey {
            pid: 4,
            start: ft(now - 50) as i64,
        };
        lock(&shared.live).procs.insert(proc, id);
        let cam = r"webcam\NonPackaged\C:#Test#cam.exe";
        let old = r"microphone\Maker.Old_8wekyb";
        key.set(old, "LastUsedTimeStart", ft(now - 500));
        key.set(old, "LastUsedTimeStop", ft(now - 400));

        let path = key.path.clone();
        let watcher = watch::start_with(&shared, move |shared| {
            vec![Box::new(Consent::new(shared, &path))]
        });
        let events = || on_db(&shared, |c| page(c, &Filter::default(), None, 9).unwrap()).unwrap();
        let known = || {
            let sql = "SELECT count(*) FROM baseline";
            on_db(&shared, |c| {
                c.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap()
            })
            .unwrap()
        };
        // Silent about what was there before.
        until(|| known() == 2);
        assert!(events().is_empty());

        let camera = || {
            lock(&shared.activity)
                .get(&id)
                .map_or(0, |a| a[Activity::Camera as usize])
        };
        key.set(cam, "LastUsedTimeStart", ft(now));
        key.set(cam, "LastUsedTimeStop", 0);
        until(|| camera() == i64::MAX && events().len() == 1);
        let e = events().remove(0);
        assert_eq!((e.app, e.ev.t, e.ev.until, e.ev.n), (Some(id), now, now, 1));
        assert_eq!((e.ev.kind, e.read), (Kind::Camera, false));
        crate::events::store::mark_read(&shared, None);

        key.set(cam, "LastUsedTimeStop", ft(now + 90));
        until(|| camera() == now + 90 && events()[0].ev.until == now + 90);
        let e = events();
        assert_eq!((e.len(), e[0].ev.n, e[0].read), (1, 1, true));
        let sql = "SELECT last FROM activity WHERE kind=2";
        let stored = on_db(&shared, |c| {
            c.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap()
        });
        assert_eq!(stored, Some(now + 90));

        watcher.stop();
        shared.writer.get().unwrap().send(WriterMsg::Stop).unwrap();
        writer.join().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Says how long a scan of this PC takes, and nothing about what is in it.
    #[test]
    #[ignore]
    fn consent_speed() {
        let shared = Shared::new(None);
        let mut c = Consent::new(&shared, STORE);
        let mut ctx = Ctx::default();
        assert_eq!(c.arm().len(), 2);
        assert!(c.scan(&mut ctx).is_ok_and(|e| e.is_empty()));
        let begun = std::time::Instant::now();
        for _ in 0..100 {
            assert!(c.scan(&mut ctx).is_ok_and(|e| e.is_empty()));
        }
        println!("scan: {:.2} ms", begun.elapsed().as_secs_f64() * 10.0);
    }
}
