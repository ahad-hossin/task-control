//! Startup items, services, drivers and the hosts file. E3.

use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{ErrorKind, Read};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::core::{Result, HSTRING};
use windows::Win32::Foundation::{E_FAIL, HANDLE};
use windows::Win32::Storage::FileSystem::{
    FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
    FILE_NOTIFY_CHANGE, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
    FILE_NOTIFY_CHANGE_SIZE,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_NOTIFY_CHANGE_LAST_SET, REG_NOTIFY_CHANGE_NAME,
};
use windows::Win32::UI::Shell::{
    FOLDERID_CommonStartup, FOLDERID_Startup, SHGetKnownFolderPath, KF_FLAG_DEFAULT,
};

use super::watch::{few, signalled, Ctx, KeyWatch, Source, Sources};
use super::{consent, Event, Kind, Who};
use crate::apps::{clean, windows_dir};
use crate::recorder::Shared;
use crate::system::services::{self, Service};
use crate::system::startup::{self, Item};

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN32: &str = r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Run";
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved";
/// The hosts file up to this size is kept as text and compared line by line.
const TEXT: u64 = 256 * 1024;
/// And up to this size its hash is kept.
const HASHED: u64 = 8 * 1024 * 1024;
/// Lines of the hosts file that one event lists, each way.
pub(crate) const HOSTS_LINES: usize = 20;

/// One for each of the places that are watched.
pub fn sources(_shared: &Arc<Shared>) -> Sources {
    vec![
        Box::new(Startup::new()),
        Box::new(Services::new()),
        Box::new(Hosts::new()),
    ]
}

/// A folder to watch: Windows signals the handle at the next change.
struct Folder {
    path: PathBuf,
    tree: bool,
    what: FILE_NOTIFY_CHANGE,
    handle: Option<HANDLE>,
}

impl Folder {
    fn new(path: PathBuf, tree: bool) -> Folder {
        Folder {
            path,
            tree,
            what: FILE_NOTIFY_CHANGE_FILE_NAME
                | FILE_NOTIFY_CHANGE_LAST_WRITE
                | FILE_NOTIFY_CHANGE_SIZE,
            handle: None,
        }
    }

    fn arm(&mut self) -> Option<HANDLE> {
        if let Some(h) = self.handle {
            // SAFETY: an open change handle.
            if signalled(h) && unsafe { FindNextChangeNotification(h) }.is_err() {
                self.close();
            }
        }
        if self.handle.is_none() {
            let path = HSTRING::from(self.path.as_os_str());
            // SAFETY: the handle is closed by `close`, and nowhere else.
            self.handle = unsafe { FindFirstChangeNotificationW(&path, self.tree, self.what) }.ok();
        }
        self.handle
    }

    fn close(&mut self) {
        if let Some(h) = self.handle.take() {
            // SAFETY: from `FindFirstChangeNotificationW`, closed once.
            let _ = unsafe { FindCloseChangeNotification(h) };
        }
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        self.close();
    }
}

fn now() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |d| d.as_secs() as i64)
}

fn event(kind: Kind, key: &str, subject: &str, detail: String) -> Event {
    let t = now();
    Event {
        t,
        until: t,
        kind,
        who: Who::Nobody,
        key: key.to_owned(),
        subject: clean(subject, 128),
        detail,
        n: 1,
    }
}

/// `few` for each kind by itself, with a title such as "40 drivers".
fn grouped(evs: Vec<Event>, word: fn(Kind) -> &'static str) -> Vec<Event> {
    let mut kinds: Vec<Kind> = Vec::new();
    for e in &evs {
        if !kinds.contains(&e.kind) {
            kinds.push(e.kind);
        }
    }
    kinds
        .into_iter()
        .flat_map(|kind| {
            let of: Vec<_> = evs.iter().filter(|e| e.kind == kind).cloned().collect();
            let title = format!("{} {}", of.len(), word(kind));
            few(of, &title)
        })
        .collect()
}

// ---- Startup ----

struct Startup {
    keys: Vec<KeyWatch>,
    folders: Vec<Folder>,
    user: String,
}

impl Startup {
    fn new() -> Startup {
        let what = REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET;
        let mut keys = vec![KeyWatch::new(HKEY_LOCAL_MACHINE, RUN32, false, what)];
        for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            keys.push(KeyWatch::new(root, RUN, false, what));
            keys.push(KeyWatch::new(root, APPROVED, true, what));
        }
        let mut folders = vec![Folder::new(
            Path::new(windows_dir()).join(r"System32\Tasks"),
            true,
        )];
        for id in [FOLDERID_Startup, FOLDERID_CommonStartup] {
            // SAFETY: Windows allocates the text; it is freed once.
            let dir = unsafe {
                SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None).map(|text| {
                    let dir = OsString::from_wide(text.as_wide());
                    CoTaskMemFree(Some(text.0 as _));
                    dir
                })
            };
            folders.extend(dir.ok().map(|d| Folder::new(d.into(), false)));
        }
        Startup {
            keys,
            folders,
            user: consent::user(),
        }
    }
}

impl Source for Startup {
    const SETTLE: Duration = Duration::from_secs(5);

    fn arm(&mut self) -> Vec<HANDLE> {
        let keys = self.keys.iter_mut().filter_map(KeyWatch::arm);
        let folders = self.folders.iter_mut().filter_map(Folder::arm);
        keys.chain(folders).collect()
    }

    fn scan(&mut self, ctx: &mut Ctx) -> Result<Vec<Event>> {
        // An error if any place cannot be read, so nothing looks removed.
        let items = startup::list()?;
        Ok(startup_events(ctx, &self.user, &items))
    }
}

fn place(source: &startup::Source) -> &'static str {
    use startup::Source::*;
    // lang: no
    match source {
        RunUser => "Run key of this user",
        RunMachine | RunMachine32 => "Run key of the PC",
        FolderUser => "Startup folder of this user",
        FolderCommon => "Startup folder of all users",
        Task => "Task Scheduler",
        Store => "Store app",
    }
}

fn startup_events(ctx: &mut Ctx, user: &str, items: &[Item]) -> Vec<Event> {
    use startup::Source::{FolderUser, RunUser, Store};
    let mut evs = Vec::new();
    // Another account has items of its own, which are not new.
    let own = format!("startup {user}"); // lang: no
    for (mine, src) in [(false, "startup".into()), (true, own)] {
        let mut all = Vec::new();
        let of = |i: &&Item| matches!(i.source, RunUser | FolderUser | Store) == mine;
        for item in items.iter().filter(of) {
            let key = format!("{:?}\\{}", item.source, item.id);
            let unread = [Some(startup::BAD_ENTRY), Some(startup::BAD_RECORD)];
            // Unknown is not a change: an entry that cannot be read stays as it was.
            let value = match ctx.get(&src, &key) {
                Some(was) if unread.contains(&item.locked) => was.to_owned(),
                _ => format!("{}\n{}", u8::from(item.enabled), item.command),
            };
            all.push((key, value));
        }
        let diff = ctx.diff(&src, all);
        let added = diff.added.iter().map(|(k, _)| (k, Kind::StartupAdded));
        let changed = diff.changed.iter().filter(|(_, was, is)| {
            let (was_on, was) = was.split_at(was.len().min(2));
            let (is_on, is) = is.split_at(is.len().min(2));
            was != is || (was_on == "0\n" && is_on == "1\n")
        });
        let changed = changed.map(|(k, ..)| (k, Kind::StartupChanged));
        for (key, kind) in added.chain(changed) {
            let same = |i: &&Item| format!("{:?}\\{}", i.source, i.id) == *key;
            let Some(item) = items.iter().find(same) else {
                continue;
            };
            // lang: no
            let detail = format!(
                "Command: {}\nPlace: {}",
                clean(&item.command, 500),
                place(&item.source)
            );
            evs.push(event(kind, key, &item.name, detail));
        }
    }
    grouped(evs, |_| "startup items") // lang: no
}

// ---- Services and drivers ----

struct Services {
    key: KeyWatch,
}

impl Services {
    fn new() -> Services {
        let path = r"SYSTEM\CurrentControlSet\Services";
        Services {
            key: KeyWatch::new(HKEY_LOCAL_MACHINE, path, false, REG_NOTIFY_CHANGE_NAME),
        }
    }
}

impl Source for Services {
    const SETTLE: Duration = Duration::from_secs(5);

    fn arm(&mut self) -> Vec<HANDLE> {
        self.key.arm().into_iter().collect()
    }

    fn scan(&mut self, ctx: &mut Ctx) -> Result<Vec<Event>> {
        Ok(service_events(ctx, &services::list()?))
    }
}

/// Windows makes such copies of some services for each user at each sign-in.
fn is_copy(id: &str, all: &HashSet<String>) -> bool {
    id.rsplit_once('_').is_some_and(|(base, hex)| {
        !hex.is_empty()
            && hex.bytes().all(|b| b.is_ascii_hexdigit())
            && all.contains(&base.to_lowercase())
    })
}

fn service_events(ctx: &mut Ctx, list: &[Service]) -> Vec<Event> {
    let ids: HashSet<_> = list.iter().map(|s| s.id.to_lowercase()).collect();
    let all = list.iter().filter(|s| !is_copy(&s.id, &ids));
    let all = all.map(|s| {
        let kind = if s.driver { "d" } else { "s" };
        (s.id.clone(), format!("{kind}\n{}\n{}", s.name, s.path))
    });
    let diff = ctx.diff("services", all.collect());
    let added = diff.added.iter().map(|a| (a, true));
    let removed = diff.removed.iter().map(|r| (r, false));
    let evs = added.chain(removed).map(|((id, value), new)| {
        let mut parts = value.splitn(3, '\n');
        let driver = parts.next() == Some("d");
        let name = parts.next().unwrap_or(id);
        let path = parts.next().unwrap_or_default();
        let kind = match (driver, new) {
            (true, true) => Kind::DriverAdded,
            (true, false) => Kind::DriverRemoved,
            (false, true) => Kind::ServiceAdded,
            (false, false) => Kind::ServiceRemoved,
        };
        let detail = format!("Name: {}\nFile: {}", clean(id, 128), clean(path, 500)); // lang: no
        event(kind, id, name, detail)
    });
    grouped(evs.collect(), |kind| match kind {
        Kind::DriverAdded | Kind::DriverRemoved => "drivers",
        _ => "services",
    })
}

// ---- Hosts ----

struct Hosts {
    path: PathBuf,
    folder: Folder,
}

impl Hosts {
    fn new() -> Hosts {
        let dir = Path::new(windows_dir()).join(r"System32\drivers\etc");
        Hosts {
            path: dir.join("hosts"),
            folder: Folder::new(dir, false),
        }
    }
}

impl Source for Hosts {
    const SETTLE: Duration = Duration::from_secs(2);

    fn arm(&mut self) -> Vec<HANDLE> {
        self.folder.arm().into_iter().collect()
    }

    fn scan(&mut self, ctx: &mut Ctx) -> Result<Vec<Event>> {
        Ok(hosts_events(ctx, hosts_value(&self.path)?))
    }
}

/// What is kept of the file: `T` and its text, or `H` and what tells two contents apart. `None`:
/// there is no file. An error, such as a locked file, is tried again by the thread.
fn hosts_value(path: &Path) -> Result<Option<String>> {
    let meta = match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        meta => meta?,
    };
    // A link can lead to the network: only where it leads is looked at.
    if meta.is_symlink() {
        return Ok(Some(format!(
            "Hlink {}", // lang: no
            std::fs::read_link(path)?.display()
        )));
    }
    if meta.len() > HASHED {
        let at = meta
            .modified()?
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        return Ok(Some(format!("H{} {}", meta.len(), at.as_nanos())));
    }
    let mut file = std::fs::File::open(path)?;
    if meta.len() > TEXT {
        let hash = crate::facts::sha256(&mut file).ok_or(E_FAIL)?;
        let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
        return Ok(Some(format!("H{hex}")));
    }
    let mut bytes = Vec::new();
    file.take(TEXT).read_to_end(&mut bytes)?;
    Ok(Some(format!("T{}", String::from_utf8_lossy(&bytes))))
}

fn hosts_events(ctx: &mut Ctx, value: Option<String>) -> Vec<Event> {
    // A file that is gone counts after 10 seconds, as `diff` does it.
    let now = value.map(|v| ("file".to_owned(), v));
    let diff = ctx.diff("hosts", now.into_iter().collect());
    let (was, is) = match (&diff.added[..], &diff.changed[..], &diff.removed[..]) {
        ([(_, is)], ..) => ("T", is.as_str()),
        (_, [(_, was, is)], _) => (was.as_str(), is.as_str()),
        (.., [(_, was)]) => (was.as_str(), "T"),
        _ => return Vec::new(),
    };
    let detail = match (was.strip_prefix('T'), is.strip_prefix('T')) {
        (Some(was), Some(is)) => {
            fn lines(s: &str) -> Vec<&str> {
                s.lines().map(str::trim).filter(|l| !l.is_empty()).collect()
            }
            let (was, is) = (lines(was), lines(is));
            let mut out = Vec::new();
            let added = ("Added", &is, &was); // lang: no
            let removed = ("Removed", &was, &is); // lang: no
            for (label, from, other) in [added, removed] {
                let other: HashSet<_> = other.iter().collect();
                let new = from.iter().filter(|l| !other.contains(l)).take(HOSTS_LINES);
                out.extend(new.map(|l| format!("{label}: {}", clean(l, 500))));
            }
            if out.is_empty() {
                return Vec::new();
            }
            out.join("\n")
        }
        _ => "Changed, too large to compare".into(), // lang: no
    };
    vec![event(Kind::Hosts, "hosts", "hosts", detail)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::services::{Care, Run};

    fn service(id: &str, driver: bool) -> Service {
        Service {
            id: id.into(),
            name: id.into(),
            about: String::new(),
            path: format!(r"C:\x\{id}.sys"),
            pid: 0,
            run: Run::Stopped,
            start: 3,
            driver,
            can_stop: false,
            care: Care::Free,
        }
    }

    fn item(id: &str, command: &str, enabled: bool) -> Item {
        Item {
            source: startup::Source::RunUser,
            id: id.into(),
            name: id.into(),
            command: command.into(),
            file: None,
            publisher: String::new(),
            enabled,
            locked: None,
        }
    }

    #[test]
    fn forty_drivers_are_one_event_and_user_copies_are_left_out() {
        let mut ctx = Ctx::default();
        let mut list = vec![service("CDPUserSvc", false), service("gone", false)];
        assert!(service_events(&mut ctx, &list).is_empty(), "first scan");
        list.pop();
        list.push(service("CDPUserSvc_5f3a1", false));
        list.push(service("my_abc", false));
        list.extend((0..40).map(|i| service(&format!("drv{i}x"), true)));
        let evs = service_events(&mut ctx, &list);
        let drivers: Vec<_> = evs.iter().filter(|e| e.kind == Kind::DriverAdded).collect();
        assert_eq!((drivers.len(), drivers[0].n), (1, 40));
        assert_eq!(drivers[0].subject, "40 drivers");
        let added: Vec<_> = evs
            .iter()
            .filter(|e| e.kind == Kind::ServiceAdded)
            .collect();
        assert_eq!((added.len(), added[0].key.as_str()), (1, "my_abc"));
        ctx.now += Duration::from_secs(10);
        let evs = service_events(&mut ctx, &list);
        assert_eq!(evs.len(), 1);
        assert_eq!(
            (evs[0].kind, evs[0].key.as_str()),
            (Kind::ServiceRemoved, "gone")
        );
    }

    #[test]
    fn startup_changes() {
        let mut ctx = Ctx::default();
        let first = [item("a", "a.exe", true), item("b", "b.exe", false)];
        assert!(startup_events(&mut ctx, "u", &first).is_empty());
        assert!(
            startup_events(&mut ctx, "u", &first).is_empty(),
            "same text"
        );
        // Switched off, switched on, and new.
        let next = [
            item("a", "a.exe", false),
            item("b", "b.exe", true),
            item("c", "c.exe", true),
        ];
        let evs = startup_events(&mut ctx, "u", &next);
        let got: Vec<_> = evs.iter().map(|e| (e.kind, e.subject.as_str())).collect();
        assert_eq!(
            got,
            [(Kind::StartupAdded, "c"), (Kind::StartupChanged, "b")]
        );
        let mut unread = item("b", "", true);
        unread.locked = Some(startup::BAD_ENTRY);
        let next = [next[0].clone(), unread, next[2].clone()];
        assert!(startup_events(&mut ctx, "u", &next).is_empty(), "unknown");
        ctx.now += Duration::from_secs(10);
        assert!(startup_events(&mut ctx, "u", &[]).is_empty(), "removed");
        assert!(startup_events(&mut ctx, "other", &first).is_empty());
    }

    #[test]
    fn what_is_stored_is_the_same_in_every_language() {
        use startup::Source::*;
        let all = [
            RunUser,
            RunMachine,
            RunMachine32,
            FolderUser,
            FolderCommon,
            Task,
            Store,
        ];
        for source in all {
            let lines = || format!("Command: a.exe\nPlace: {}", place(&source));
            crate::events::stored_lines(lines);
        }
        crate::events::stored_lines(|| {
            let mut ctx = Ctx::default();
            hosts_events(&mut ctx, Some("T1 a".into()));
            let mut lines = hosts_events(&mut ctx, Some("T2 b".into())).remove(0).detail;
            lines += "\n";
            lines + &hosts_events(&mut ctx, Some("Habc".into())).remove(0).detail
        });
        crate::events::stored_lines(|| {
            let mut ctx = Ctx::default();
            startup_events(&mut ctx, "u", &[]);
            startup_events(&mut ctx, "u", &[item("c", "c.exe", true)])
                .remove(0)
                .detail
        });
    }

    #[test]
    fn hosts_lines() {
        let mut ctx = Ctx::default();
        let text = |s: &str| Some(format!("T{s}"));
        assert!(hosts_events(&mut ctx, text("# a\r\n1 x\r\n")).is_empty());
        assert!(
            hosts_events(&mut ctx, text("# a\n  1 x\n")).is_empty(),
            "CRLF"
        );
        let evs = hosts_events(&mut ctx, text("2 y\n3 z\n4 w\n1 x\n"));
        assert_eq!(evs.len(), 1);
        assert_eq!(
            evs[0].detail,
            "Added: 2 y\nAdded: 3 z\nAdded: 4 w\nRemoved: # a"
        );
        let evs = hosts_events(&mut ctx, Some("Habc".into()));
        assert_eq!(evs[0].detail, "Changed, too large to compare");
        assert!(hosts_events(&mut ctx, None).is_empty(), "perhaps replaced");
        ctx.now += Duration::from_secs(10);
        assert_eq!(hosts_events(&mut ctx, None).len(), 1);
    }

    #[test]
    fn hosts_file_is_read() {
        let dir = crate::recorder::test_dir("hosts");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("hosts");
        assert_eq!(hosts_value(&path).unwrap(), None);
        std::fs::write(&path, "1 x").unwrap();
        assert_eq!(hosts_value(&path).unwrap().unwrap(), "T1 x");
        std::fs::write(&path, vec![b'a'; TEXT as usize + 1]).unwrap();
        assert_eq!(hosts_value(&path).unwrap().unwrap().len(), 65);
        let _ = std::fs::remove_dir_all(dir);
    }
}
